//! Character Energy Manager Service (`characterEnergyMgr`)
//!
//! Provides character Complex Encryption Qubit (`CEQ`) energy tracking and regeneration
//! used by V24 live-server features including CRAB beacons and Mobile Phase Anchors.
//!
//! # Parity & Client Protocol
//! - `characterEnergyMgr.GetMyEnergyState` (`rpc:characterEnergyMgr.GetMyEnergyState`):
//!   returns `PyRep::KeyVal` containing `currentEnergy`, `maxEnergy`, `lastUpdateTime`, `rechargeRate`.
//! - `OnCharacterEnergyChanged` (`notify:OnCharacterEnergyChanged`):
//!   emits `(characterID, newEnergyState)` to the character on energy state transitions.

#![forbid(unsafe_code)]

pub use eve_db::CharacterEnergyState;
use crate::router::{cache_notifications::NotificationTarget, ServerContext};
use eve_db::WorldStateSnapshot;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};

/// Maximum Complex Encryption Qubit (CEQ) pool cap (`100` CEQ, enough for 3 CRAB activations at 30 CEQ each).
pub const DEFAULT_MAX_ENERGY: i64 = 100;

/// Default CEQ regeneration rate: `100 / 1320` CEQ per minute (`~4.545` CEQ / hour, regenerating `0 -> 100` in 22 hours).
pub const DEFAULT_RECHARGE_RATE: f64 = 100.0 / 1_320.0;

fn default_energy_state(now_ft: i64) -> CharacterEnergyState {
    CharacterEnergyState {
        current_energy: DEFAULT_MAX_ENERGY,
        max_energy: DEFAULT_MAX_ENERGY,
        last_update_time: now_ft,
        recharge_rate: DEFAULT_RECHARGE_RATE,
        energy_rem: 0.0,
    }
}

/// Normalizes legacy pre-nerf energy entries (`max_energy > DEFAULT_MAX_ENERGY`, e.g. 5,000 CEQ
/// even when partially depleted) onto the canonical `100` CEQ pool.
fn migrate_legacy_energy_state(entry: &mut CharacterEnergyState) -> bool {
    if entry.max_energy > DEFAULT_MAX_ENERGY {
        entry.max_energy = DEFAULT_MAX_ENERGY;
        entry.current_energy = entry.current_energy.clamp(0, DEFAULT_MAX_ENERGY);
        entry.recharge_rate = DEFAULT_RECHARGE_RATE;
        entry.energy_rem = 0.0;
        true
    } else {
        false
    }
}

/// Accesses or initializes `PersistedClusterMiscState::char_energy` inside `snap`.
fn char_energy_entry<'a>(
    snap: &'a mut WorldStateSnapshot,
    char_id: i64,
    now_ft: i64,
) -> (bool, &'a mut CharacterEnergyState) {
    let misc = snap
        .cluster_and_runtime
        .cluster_misc_state
        .get_or_insert_with(Default::default);
    let had_entry = misc.char_energy.contains_key(&char_id);
    let entry = misc
        .char_energy
        .entry(char_id)
        .or_insert_with(|| default_energy_state(now_ft));
    (had_entry, entry)
}

/// Converts a Unix timestamp in seconds to Windows FILETIME ticks.
fn unix_to_filetime(u: u64) -> i64 {
    (u as i64 + 11_644_473_600).saturating_mul(10_000_000)
}

/// Converts a `CharacterEnergyState` into a client-compatible `PyRep::KeyVal`.
pub fn energy_to_keyval(state: &CharacterEnergyState) -> PyRep {
    let hourly_gain = state.recharge_rate * 60.0;
    let energy_range = state.max_energy.max(0);
    let normalised = if energy_range > 0 {
        ((state.current_energy as f64) / (energy_range as f64)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    PyRep::keyval([
        ("currentEnergy", PyRep::Integer(state.current_energy)),
        ("maxEnergy", PyRep::Integer(state.max_energy)),
        ("lastUpdateTime", PyRep::Integer(state.last_update_time)),
        ("rechargeRate", PyRep::Real(state.recharge_rate)),
        ("energyLevel", PyRep::Integer(state.current_energy)),
        ("lastRechargeTickTimestamp", PyRep::Integer(state.last_update_time)),
        ("energyIncreasePerRechargeTick", PyRep::Real(hourly_gain)),
        ("rechargeTickPeriod", PyRep::Integer(3_600)),
        ("minEnergyLevel", PyRep::Integer(0)),
        ("quiescentEnergyLevel", PyRep::Integer(state.max_energy)),
        ("isAtQuiescentLevel", PyRep::Bool(state.current_energy >= state.max_energy)),
        ("energyRange", PyRep::Integer(energy_range)),
        ("normalisedEnergyLevel", PyRep::Real(normalised)),
    ])
}

/// Applies legacy max-energy migration and elapsed regeneration onto `entry` in place,
/// returning `(changed, regenerated)`.
fn compute_regenerated_energy(entry: &mut CharacterEnergyState, now_ft: i64) -> (bool, bool) {
    let mut changed = migrate_legacy_energy_state(entry);
    let mut regenerated = false;
    if entry.current_energy >= entry.max_energy {
        entry.last_update_time = now_ft;
        entry.energy_rem = 0.0;
    } else if entry.last_update_time > 0
        && now_ft > entry.last_update_time
        && entry.recharge_rate > 0.0
    {
        let elapsed_minutes = ((now_ft - entry.last_update_time) as f64) / 600_000_000.0;
        let total_gain = entry.energy_rem + elapsed_minutes * entry.recharge_rate;
        let gained = total_gain.floor() as i64;
        if gained > 0 || elapsed_minutes >= 1.0 {
            let prev = entry.current_energy;
            entry.current_energy = (entry.current_energy + gained).min(entry.max_energy);
            entry.energy_rem = if entry.current_energy >= entry.max_energy {
                0.0
            } else {
                (total_gain - (gained as f64)).max(0.0)
            };
            entry.last_update_time = now_ft;
            changed = true;
            regenerated = entry.current_energy != prev;
        }
    } else if entry.last_update_time <= 0 {
        entry.last_update_time = now_ft;
    }
    (changed, regenerated)
}

/// Reads and computes the character's current energy state from `snap` without mutating state.
pub fn read_character_energy_in_snap(
    snap: &WorldStateSnapshot,
    char_id: i64,
    now_unix: u64,
) -> CharacterEnergyState {
    let now_ft = unix_to_filetime(now_unix);
    let mut entry = snap
        .cluster_and_runtime
        .cluster_misc_state
        .as_ref()
        .and_then(|misc| misc.char_energy.get(&char_id))
        .cloned()
        .unwrap_or_else(|| default_energy_state(now_ft));
    let _ = compute_regenerated_energy(&mut entry, now_ft);
    entry
}

/// Reads and computes the character's current energy state without mutating state,
/// persisting to DB, or emitting notifications.
pub fn read_character_energy(ctx: &ServerContext, char_id: i64) -> CharacterEnergyState {
    let now_unix = ctx.now_unix();
    ctx.db
        .with_snapshot(|snap| read_character_energy_in_snap(snap, char_id, now_unix))
}

/// Emits `OnCharacterEnergyChanged` after durable transaction commit.
pub fn emit_character_energy_changed(
    ctx: &ServerContext,
    char_id: i64,
    updated_state: &CharacterEnergyState,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnCharacterEnergyChanged {
            character_id: char_id,
            new_energy_state: energy_to_keyval(updated_state),
        },
    );
}

/// Retrieves or initializes the character's energy state in `WorldStateSnapshot`, applying
/// real-time regeneration and persisting changes inside the snapshot transaction.
pub fn get_character_energy(ctx: &ServerContext, char_id: i64) -> CharacterEnergyState {
    let now_ft = unix_to_filetime(ctx.now_unix());
    let (entry_clone, regenerated) = ctx.db.with_mut_snapshot(|snap| {
        let (had_entry, entry) = char_energy_entry(snap, char_id, now_ft);
        let (comp_changed, regenerated) = compute_regenerated_energy(entry, now_ft);
        let _dirty = !had_entry || comp_changed;
        (entry.clone(), regenerated)
    });

    if regenerated {
        emit_character_energy_changed(ctx, char_id, &entry_clone);
    }
    entry_clone
}

/// Sets or mutates the character's energy pool inside `snap`.
pub fn set_character_energy_in_snap(
    snap: &mut WorldStateSnapshot,
    char_id: i64,
    new_energy: i64,
    now_unix: u64,
) -> CharacterEnergyState {
    let now_ft = unix_to_filetime(now_unix);
    let (_, entry) = char_energy_entry(snap, char_id, now_ft);
    migrate_legacy_energy_state(entry);
    entry.current_energy = new_energy.clamp(0, entry.max_energy);
    entry.energy_rem = 0.0;
    entry.last_update_time = now_ft;
    entry.clone()
}

/// Sets or mutates the character's energy pool in `WorldStateSnapshot`, emitting `OnCharacterEnergyChanged`.
pub fn set_character_energy(
    ctx: &ServerContext,
    char_id: i64,
    new_energy: i64,
) -> CharacterEnergyState {
    let now_unix = ctx.now_unix();
    let updated_state = ctx
        .db
        .with_mut_snapshot(|snap| set_character_energy_in_snap(snap, char_id, new_energy, now_unix));

    emit_character_energy_changed(ctx, char_id, &updated_state);
    updated_state
}

/// Regenerates CEQ up to `now_unix` and deducts `amount` CEQ inside the caller's snapshot
/// transaction, returning `InsufficientEnergy` without modifying `snap` when insufficient.
/// Preserves carried fractional regeneration `energy_rem` across debits (`ECO-85`).
pub fn consume_character_energy_in_snap(
    snap: &mut WorldStateSnapshot,
    char_id: i64,
    amount: i64,
    now_unix: u64,
) -> Result<CharacterEnergyState, BridgeRpcError> {
    if amount <= 0 {
        return Ok(read_character_energy_in_snap(snap, char_id, now_unix));
    }
    let now_ft = unix_to_filetime(now_unix);
    let mut candidate = snap
        .cluster_and_runtime
        .cluster_misc_state
        .as_ref()
        .and_then(|misc| misc.char_energy.get(&char_id))
        .cloned()
        .unwrap_or_else(|| default_energy_state(now_ft));
    let _ = compute_regenerated_energy(&mut candidate, now_ft);
    if candidate.current_energy < amount {
        return Err(BridgeRpcError::user_error("InsufficientEnergy"));
    }
    candidate.current_energy = (candidate.current_energy - amount).clamp(0, candidate.max_energy);
    candidate.last_update_time = now_ft;
    snap.cluster_and_runtime
        .cluster_misc_state
        .get_or_insert_with(Default::default)
        .char_energy
        .insert(char_id, candidate.clone());
    Ok(candidate)
}

/// Regenerates CEQ up to `now` and atomically deducts `amount` CEQ in `WorldStateSnapshot`,
/// returning `InsufficientEnergy` without mutating state or emitting notifications when insufficient.
pub fn consume_character_energy(
    ctx: &ServerContext,
    char_id: i64,
    amount: i64,
) -> Result<CharacterEnergyState, BridgeRpcError> {
    if amount <= 0 {
        return Ok(read_character_energy(ctx, char_id));
    }
    let now_unix = ctx.now_unix();
    let updated_state = ctx
        .db
        .try_with_mut_snapshot(|snap| consume_character_energy_in_snap(snap, char_id, amount, now_unix))?;

    emit_character_energy_changed(ctx, char_id, &updated_state);
    Ok(updated_state)
}

/// Dispatches RPC calls for `characterEnergyMgr`.
use crate::router::rpc_registry::{rpc_entry, RpcDispatchHandler, RpcEntry};

pub const RPCS: &[RpcEntry] = &[rpc_entry(
    "characterEnergyMgr",
    "GetMyEnergyState",
    RpcDispatchHandler::SyncNoKwargs(handle),
)];

pub fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    _args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    if service != "characterEnergyMgr" {
        return None;
    }

    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };

    match method {
        // parity: rpc:characterEnergyMgr.GetMyEnergyState
        "GetMyEnergyState" => {
            let state = read_character_energy(ctx, char_id);
            Some(Ok(energy_to_keyval(&state)))
        }
        _ => None,
    }
}

#[cfg(test)] #[path = "character_energy_tests.rs"] mod character_energy_tests;

#[cfg(test)]
#[path = "character_energy_edges_tests.rs"]
mod character_energy_edges_tests;

