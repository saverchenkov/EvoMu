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

pub use crate::services::pve_crab_beacons::{
    consume_character_energy_in_snap, emit_character_energy_changed, energy_to_keyval,
    read_character_energy_in_snap, DEFAULT_MAX_ENERGY, DEFAULT_RECHARGE_RATE,
};
use crate::services::pve_crab_beacons::{
    compute_regenerated_energy, default_energy_state, migrate_legacy_energy_state,
};
use crate::router::ServerContext;
pub use eve_db::CharacterEnergyState;
use eve_db::WorldStateSnapshot;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};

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

/// Reads and computes the character's current energy state without mutating state,
/// persisting to DB, or emitting notifications.
pub fn read_character_energy(ctx: &ServerContext, char_id: i64) -> CharacterEnergyState {
    let now_unix = ctx.now_unix();
    ctx.db
        .with_snapshot(|snap| read_character_energy_in_snap(snap, char_id, now_unix))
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

