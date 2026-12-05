//! `pve_crab_beacons` — CONCORD Rogue Analysis Beacon (CRAB) Deployment, Capital Ship Link,
//! Rogue Drone Waves, Deployer-Restricted Loot Window & Self-Destruct (`feat:pve.crab-link-activation`,
//! `feat:pve.crab-ceq-signal-interference`).

#![forbid(unsafe_code)]

#[path = "pve_crab_beacons_ops.rs"]
mod ops;

use crate::router::{NotificationTarget, ServerContext};
use crate::services::pve_special_sites::{
    advance_roaming_storms, read_pve_special_reg, sync_metaliminal_storm_effects_and_sites,
    with_pve_special_reg,
};
use eve_db::clock::WallFileTime;
use eve_db::{
    CharacterEnergyState, InventoryFlag, InventoryItemRecord, WorldRepository, WorldStateSnapshot,
};
use eve_destiny::{Ball, CombatState, MovementMode};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::{SdeRegistry, SolarSystemId, TypeId};
use glam::DVec3;
use std::collections::HashMap;
use std::sync::Arc;

pub use crate::router::binding::binding_helpers::{
    is_crab_beacon_type, GROUP_CRAB_BEACON, TYPE_CARRIER_CRAB_BEACON, TYPE_CRAB_BEACON,
};
pub(crate) use crate::router::binding::binding_helpers::check_crab_loot_access_in_snap;
#[cfg(test)]
const TYPE_ROGUE_DRONE_INFESTATION_DATA: TypeId = 60_459;
#[cfg(test)]
const TYPE_RADICAL_DRONE_DDA_MUTA: TypeId = 60_476;
#[cfg(test)]
const TYPE_RADICAL_FIGHTER_FSU_MUTA: TypeId = 60_477;
#[cfg(test)]
const WAVE_1_DRONES: [TypeId; 3] = [0; 3];
#[cfg(test)]
const WAVE_2_DRONES: [TypeId; 4] = [0; 4];

/// Capital ship link duration: 4 minutes (`240s`).
pub const CRAB_LINK_DURATION_SECS: u64 = 240;
/// Active scan duration after link completes: 10 minutes (`600s`).
pub const CRAB_SCAN_DURATION_SECS: u64 = 600;
/// Deployer-exclusive loot window after scan completes: 2 minutes (`120s`), followed by self-destruct.
pub const CRAB_LOOT_EXCLUSIVE_SECS: u64 = 120;
/// Idle unlinked beacon decay lifetime (`3,600s`).
pub const CRAB_BEACON_IDLE_LIFETIME_SECS: u64 = 3_600;
/// Maximum range to initiate a capital ship link (`15 km`).
pub const CRAB_LINK_RANGE_M: f64 = 15_000.0;
/// CEQ cost per CRAB activation (`30` out of `100` cap -> `3` activations).
pub const CRAB_CEQ_COST: i64 = 30;
/// Per-CRAB Signal Interference increase (`1/12` -> refused at 12 CRABs).
pub const CRAB_INTERFERENCE_DELTA: f64 = 1.0 / 12.0;

/// Maximum Complex Encryption Qubit (CEQ) pool cap (`100` CEQ, enough for 3 CRAB activations at 30 CEQ each).
pub const DEFAULT_MAX_ENERGY: i64 = 100;

/// Default CEQ regeneration rate: `100 / 1320` CEQ per minute (`~4.545` CEQ / hour, regenerating `0 -> 100` in 22 hours).
pub const DEFAULT_RECHARGE_RATE: f64 = 100.0 / 1_320.0;

pub(crate) fn default_energy_state(now_ft: i64) -> CharacterEnergyState {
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
pub(crate) fn migrate_legacy_energy_state(entry: &mut CharacterEnergyState) -> bool {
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
pub(crate) fn compute_regenerated_energy(entry: &mut CharacterEnergyState, now_ft: i64) -> (bool, bool) {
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
    let now_ft = WallFileTime::from_unix_secs_saturating(now_unix).as_ticks();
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
    let now_ft = WallFileTime::from_unix_secs_saturating(now_unix).as_ticks();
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

pub use eve_db::{CrabBeaconPhase, CrabBeaconRecord};

pub(crate) fn read_crab_beacons<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&HashMap<i64, CrabBeaconRecord>) -> R,
) -> R {
    ctx.db.with_snapshot(|snap| f(&snap.crab_beacons.beacons))
}

pub(crate) fn with_crab_beacons<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&mut HashMap<i64, CrabBeaconRecord>) -> R,
) -> R {
    ctx.db
        .with_mut_snapshot(|snap| f(&mut snap.crab_beacons.beacons))
}



pub fn is_crab_beacon_item(ctx: &ServerContext, item_id: i64) -> bool {
    let in_snap = ctx.db.with_snapshot(|snap| {
        snap.items
            .get(&item_id)
            .is_some_and(|it| is_crab_beacon_type(&ctx.sde, it.type_id))
    });
    if in_snap {
        return true;
    }
    read_crab_beacons(ctx, |beacons| beacons.contains_key(&item_id))
}

/// Validates that `sys_id` is a known-space Low-Sec (`0.0 < sec < 0.45`) or Null-Sec (`sec <= 0.0`) system.
pub fn validate_crab_deployment_system(
    sde: &SdeRegistry,
    sys_id: SolarSystemId,
) -> Result<(), BridgeRpcError> {
    let Some(sys) = sde.solar_systems.get(&sys_id) else {
        return Err(BridgeRpcError::user_error("CantDeployInSystem"));
    };
    if sys_id >= 30_100_000
        || !matches!(sys.wormhole_class_id, None | Some(7..=9))
        || matches!(sys.region_id, 10_000_004 | 10_000_017 | 10_000_019)
    {
        return Err(BridgeRpcError::user_error("CantDeployInWormhole"));
    }
    if sys.security_status >= 0.45 {
        return Err(BridgeRpcError::user_error("CantDeployInHighSec"));
    }
    Ok(())
}

/// Checks if `ship_type_id` is an eligible capital hull for `beacon_type_id` per SDE type lists `300` / `946`.
pub fn is_eligible_crab_ship(sde: &SdeRegistry, beacon_type_id: TypeId, ship_type_id: TypeId) -> bool {
    let Some(ship_t) = sde.types.get(&ship_type_id) else {
        return false;
    };
    if ship_t.category_id != 6 {
        return false;
    }
    if beacon_type_id == TYPE_CARRIER_CRAB_BEACON {
        if let Some(tl) = sde.type_lists.get(&946) {
            return tl.included_group_ids.contains(&ship_t.group_id);
        }
        return matches!(ship_t.group_id, 547 | 5120);
    }
    if let Some(tl) = sde.type_lists.get(&300) {
        if tl.included_group_ids.contains(&ship_t.group_id) || matches!(ship_t.group_id, 883 | 1538)
        {
            return true;
        }
        return false;
    }
    matches!(
        ship_t.group_id,
        30 | 485 | 547 | 659 | 883 | 4594 | 5120
    )
}

/// Registers a newly deployed CRAB beacon in `snap.crab_beacons`.
pub fn register_crab_beacon(
    ctx: &ServerContext,
    beacon_id: i64,
    type_id: TypeId,
    deployer_char_id: i64,
    solar_system_id: SolarSystemId,
    position: DVec3,
) {
    let now = ctx.now_unix();
    with_crab_beacons(ctx, |beacons| {
        beacons.insert(
            beacon_id,
            CrabBeaconRecord {
                beacon_id,
                type_id,
                deployer_char_id,
                solar_system_id,
                position: [position.x, position.y, position.z],
                deployed_at_sec: now,
                phase: CrabBeaconPhase::Idle,
                linked_char_id: None,
                linked_ship_id: None,
                link_started_at_sec: 0,
                link_completes_at_sec: 0,
                scan_completes_at_sec: 0,
                self_destruct_at_sec: 0,
                waves_spawned: 0,
                wave_npc_ball_ids: Vec::new(),
                open_container_id: None,
            },
        );
    });
}

/// Returns `true` while `ship_id` has an active 4-minute CRAB beacon link (disallowing warp, cloak, and tether).
pub fn is_ship_crab_linked(ctx: &ServerContext, ship_id: i64, now_unix: u64) -> bool {
    if !has_any_crab_beacons(ctx) {
        return false;
    }
    let effective_now = now_unix.max(ctx.now_unix());
    ctx.db.with_snapshot(|snap| {
        let now = effective_now.max(snap.pve_special_sites.sim_clock_sec).max(1_775_000_000);
        snap.crab_beacons.beacons.values().any(|b| {
            b.phase == CrabBeaconPhase::Linking
                && b.linked_ship_id == Some(ship_id)
                && now < b.link_completes_at_sec
        })
    })
}

/// Returns the latest Unix completion timestamp of any active CRAB beacon link tied to `ship_id`.
pub fn ship_crab_link_expiry_unix(ctx: &ServerContext, ship_id: i64) -> u64 {
    if !has_any_crab_beacons(ctx) {
        return 0;
    }
    read_crab_beacons(ctx, |beacons| {
        beacons
            .values()
            .filter(|b| b.phase == CrabBeaconPhase::Linking && b.linked_ship_id == Some(ship_id))
            .map(|b| b.link_completes_at_sec)
            .max()
            .unwrap_or(0)
    })
}



/// Checks whether `char_id` may view or take loot from `container_id` if it is a CRAB beacon.
/// Returns `Ok(None)` if `container_id` is not a CRAB beacon, `Ok(Some(true))` if allowed,
/// or `Err(...)` if the scan is still in progress or the 2-minute deployer restriction is active.
pub fn check_crab_loot_access(
    ctx: &ServerContext,
    container_id: i64,
    char_id: i64,
    is_gm: bool,
) -> Result<Option<bool>, BridgeRpcError> {
    if !is_crab_beacon_item(ctx, container_id) {
        return Ok(None);
    }
    tick_all_crab_beacons(ctx);
    let now = ctx.now_unix();
    ctx.db
        .with_snapshot(|snap| check_crab_loot_access_in_snap(snap, &ctx.sde, container_id, char_id, is_gm, now))
}

fn apply_crab_link_ship_effects(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    beacon_id: i64,
    char_id: i64,
    ship_id: i64,
    expires_at_unix: u64,
) {
    ctx.scanners_superweapons.with_ship_dbuffs_mut(|dbuffs| {
        let list = dbuffs.entry(ship_id).or_default();
        list.retain(|e| e.source_module_id != beacon_id);
        for &(dbuff_id, val) in &[(4u32, 1.0f64), (5, 1.0), (57, 1.0), (2141, -10.0)] {
            list.push(crate::services::inventory_fitting::fitting_scanners_superweapons::ActiveDbuffEntry {
                dbuff_id,
                value: val,
                expires_at_unix,
                source_module_id: beacon_id,
            });
        }
    });
    ctx.invalidate_ship_fitting(ship_id);
    if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
        sys_handle.try_recompute_combat_attributes(ship_id, |cs| {
            cs.crab_resonance_multiplier = Some(0.90);
            cs.is_tethered = false;
        });
    }
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnDbuffUpdated { ship_id },
    );
}

fn clear_crab_link_ship_effects(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    beacon_id: i64,
    char_id_opt: Option<i64>,
    ship_id_opt: Option<i64>,
) {
    let Some(ship_id) = ship_id_opt else { return };
    ctx.scanners_superweapons.with_ship_dbuffs_mut(|dbuffs| {
        if let Some(list) = dbuffs.get_mut(&ship_id) {
            list.retain(|e| e.source_module_id != beacon_id);
        }
    });
    ctx.invalidate_ship_fitting(ship_id);
    let base_cs = ctx
        .db
        .with_snapshot(|s| {
            s.items
                .get(&ship_id)
                .map(|item| (char_id_opt.unwrap_or(item.owner_id), item.type_id))
        })
        .map(|(cid, tid)| ctx.build_ship_combat_state(cid, ship_id, tid));
    if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
        sys_handle.try_recompute_combat_attributes(ship_id, move |cs| {
            if let Some(ref base) = base_cs {
                cs.base_shield_resonance = Some(base.shield_resonance);
                cs.base_armor_resonance = Some(base.armor_resonance);
                cs.base_structure_resonance = Some(base.structure_resonance);
            }
            cs.crab_resonance_multiplier = None;
        });
    }
    if let Some(cid) = char_id_opt {
        ctx.emit_typed(
            NotificationTarget::Character(cid),
            crate::router::notify_registry::OnDbuffUpdated { ship_id },
        );
    }
}

fn build_rogue_drone_combat(sde: &SdeRegistry, type_id: TypeId) -> CombatState {
    if let Some(t) = sde.types.get(&type_id) {
        let a = &t.default_attributes;
        let sh = a.get(&263).copied().unwrap_or(1_200.0).max(300.0);
        let ar = a.get(&265).copied().unwrap_or(1_200.0).max(300.0);
        let st = a.get(&9).copied().unwrap_or(1_000.0).max(300.0);
        let cap = a
            .get(&eve_sde::attr_ids::CAPACITOR_CAPACITY)
            .copied()
            .unwrap_or(0.0);
        let sig = a
            .get(&eve_sde::attr_ids::SIGNATURE_RADIUS)
            .copied()
            .unwrap_or_else(|| t.radius.max(35.0));
        let shield_rech = a
            .get(&eve_sde::attr_ids::SHIELD_RECHARGE_RATE)
            .copied()
            .unwrap_or_else(|| {
                sde.attributes
                    .get(&eve_sde::attr_ids::SHIELD_RECHARGE_RATE)
                    .map(|d| d.default_value)
                    .unwrap_or(0.0)
            });
        let cap_rech = a
            .get(&eve_sde::attr_ids::RECHARGE_RATE)
            .copied()
            .unwrap_or_else(|| {
                sde.attributes
                    .get(&eve_sde::attr_ids::RECHARGE_RATE)
                    .map(|d| d.default_value)
                    .unwrap_or(0.0)
            });
        return CombatState {
            shield_hp: sh,
            max_shield_hp: sh,
            armor_hp: ar,
            max_armor_hp: ar,
            structure_hp: st,
            max_structure_hp: st,
            capacitor: cap,
            max_capacitor: cap,
            signature_radius: sig,
            shield_recharge_time_ms: shield_rech,
            capacitor_recharge_time_ms: cap_rech,
            shield_resonance: [
                a.get(&271).copied().unwrap_or(1.0).max(0.25),
                a.get(&274).copied().unwrap_or(1.0).max(0.25),
                a.get(&273).copied().unwrap_or(1.0).max(0.25),
                a.get(&272).copied().unwrap_or(1.0).max(0.25),
            ],
            armor_resonance: [
                a.get(&267).copied().unwrap_or(1.0).max(0.25),
                a.get(&270).copied().unwrap_or(1.0).max(0.25),
                a.get(&269).copied().unwrap_or(1.0).max(0.25),
                a.get(&268).copied().unwrap_or(1.0).max(0.25),
            ],
            structure_resonance: [
                a.get(&109).copied().unwrap_or(1.0).max(0.25),
                a.get(&113).copied().unwrap_or(1.0).max(0.25),
                a.get(&111).copied().unwrap_or(1.0).max(0.25),
                a.get(&110).copied().unwrap_or(1.0).max(0.25),
            ],
            ..CombatState::default()
        };
    }
    CombatState {
        shield_hp: 1_500.0,
        max_shield_hp: 1_500.0,
        armor_hp: 1_500.0,
        max_armor_hp: 1_500.0,
        structure_hp: 1_200.0,
        max_structure_hp: 1_200.0,
        ..CombatState::default()
    }
}

fn spawn_crab_rogue_drone_wave(ctx: &ServerContext, beacon_id: i64, wave_num: u8) {
    let target_sys_id = ctx.db.with_snapshot(|snap| {
        snap.crab_beacons.beacons.get(&beacon_id).and_then(|rec| {
            (rec.phase == CrabBeaconPhase::Scanning && rec.waves_spawned < wave_num)
                .then_some(rec.solar_system_id)
        })
    });
    let Some(sys_id) = target_sys_id else {
        return;
    };
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return;
    };

    let spawned_info = ctx.db.with_mut_snapshot(|snap| {
        let beacon_tid = snap
            .crab_beacons
            .beacons
            .get(&beacon_id)
            .map(|r| r.type_id)
            .unwrap_or(TYPE_CRAB_BEACON);
        let drone_types = ops::resolve_crab_wave_drone_types(&ctx.sde, beacon_tid, wave_num);
        let mut allocated = Vec::with_capacity(drone_types.len());
        let Some(rec) = snap.crab_beacons.beacons.get_mut(&beacon_id) else {
            return None;
        };
        if rec.phase != CrabBeaconPhase::Scanning
            || rec.waves_spawned >= wave_num
            || rec.solar_system_id != sys_id
        {
            return None;
        }
        for tid in drone_types {
            snap.next_entity_id += 1;
            allocated.push((snap.next_entity_id, tid));
        }
        rec.waves_spawned = wave_num;
        for &(bid, _) in &allocated {
            rec.wave_npc_ball_ids.push(bid);
        }
        Some((DVec3::from_array(rec.position), allocated))
    });

    let Some((beacon_pos, allocated)) = spawned_info else {
        return;
    };
    for (idx, (bid, tid)) in allocated.into_iter().enumerate() {
        ctx.systems.claim_special_site_ball(sys_id, bid);
        let angle = (idx as f64) * 1.4 + f64::from(wave_num);
        let offset = DVec3::new(angle.cos() * 4_500.0, 250.0 * f64::from(wave_num), angle.sin() * 4_500.0);
        let radius = ctx.sde.types.get(&tid).map(|t| t.radius.max(35.0)).unwrap_or(45.0);
        let max_vel = ctx
            .sde
            .types
            .get(&tid)
            .and_then(|t| t.default_attributes.get(&37).copied())
            .unwrap_or(280.0)
            .max(120.0);
        let cs = build_rogue_drone_combat(&ctx.sde, tid);
        sys_handle.try_spawn_ball_with_combat(
            Ball {
                id: bid,
                type_id: tid,
                position: beacon_pos + offset,
                velocity: DVec3::ZERO,
                max_velocity: max_vel,
                inertia: 1.0,
                mass: 15_000.0,
                radius,
                speed_fraction: 0.0,
                mode: MovementMode::Orbit {
                    target_id: beacon_id,
                    range: 4_500.0,
                },
            },
            cs,
        );
    }
}

fn prune_dead_crab_wave_drones(ctx: &ServerContext, beacon_id: i64) -> (u8, usize) {
    let info = read_crab_beacons(ctx, |beacons| {
        let rec = beacons.get(&beacon_id)?;
        Some((rec.solar_system_id, rec.waves_spawned, rec.wave_npc_ball_ids.clone()))
    });
    let Some((sys_id, waves_spawned, ball_ids)) = info else {
        return (0, 0);
    };
    if ball_ids.is_empty() {
        return (waves_spawned, 0);
    }
    let orig_len = ball_ids.len();
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return (waves_spawned, orig_len);
    };
    let mut alive_ids = Vec::with_capacity(orig_len);
    for bid in ball_ids {
        if sys_handle
            .view()
            .combat_state(bid)
            .is_some_and(|cs| cs.structure_hp > 0.0)
        {
            alive_ids.push(bid);
        }
    }
    if alive_ids.len() == orig_len {
        return (waves_spawned, orig_len);
    }
    with_crab_beacons(ctx, |beacons| {
        if let Some(rec) = beacons.get_mut(&beacon_id) {
            rec.wave_npc_ball_ids = alive_ids;
            (rec.waves_spawned, rec.wave_npc_ball_ids.len())
        } else {
            (0, 0)
        }
    })
}

fn build_crab_beacon_slim_kv(
    ctx: &ServerContext,
    beacon_id: i64,
    extra: impl IntoIterator<Item = (&'static str, PyRep)>,
) -> crate::router::notify_registry::SlimItemKeyVal {
    let (type_id, owner_id, corp_id, alliance_id) = ctx.db.with_snapshot(|snap| {
        let beacon = snap.crab_beacons.beacons.get(&beacon_id);
        let tid = beacon
            .map(|b| b.type_id)
            .or_else(|| snap.items.get(&beacon_id).map(|it| it.type_id))
            .unwrap_or(TYPE_CRAB_BEACON);
        let deployer = beacon
            .map(|b| b.deployer_char_id)
            .or_else(|| snap.items.get(&beacon_id).map(|it| it.owner_id))
            .unwrap_or(0);
        let ch = snap.characters.get(&deployer);
        (
            tid,
            deployer,
            ch.map(|c| c.corporation_id).filter(|&id| id > 0),
            ch.and_then(|c| c.alliance_id).filter(|&id| id > 0),
        )
    });
    let (group_id, category_id) = ctx
        .sde
        .types
        .get(&type_id)
        .map(|t| (i64::from(t.group_id), i64::from(t.category_id)))
        .unwrap_or((i64::from(GROUP_CRAB_BEACON), 22));
    crate::router::notify_registry::SlimItemKeyVal::for_space_ship(
        crate::router::notify_registry::SpaceShipSlimFields {
            item_id: beacon_id,
            type_id: i64::from(type_id),
            group_id,
            category_id,
            owner_id,
            char_id: None,
            corp_id,
            alliance_id,
            name: "CONCORD Rogue Analysis Beacon".into(),
        },
    )
    .with_extra_pairs(extra)
}

fn finalize_crab_scan_success(ctx: &ServerContext, beacon_id: i64, now: u64) {
    let info = ctx.db.with_mut_snapshot(|snap| {
        let beacon_tid = snap
            .crab_beacons
            .beacons
            .get(&beacon_id)
            .map(|r| r.type_id)
            .unwrap_or(TYPE_CRAB_BEACON);
        let reward_specs = ops::resolve_crab_completion_rewards(&ctx.sde, beacon_tid);
        let mut loot_entries = Vec::with_capacity(reward_specs.len());
        for (tid, qty) in reward_specs {
            snap.next_entity_id += 1;
            loot_entries.push((snap.next_entity_id, tid, qty));
        }
        let rec = snap.crab_beacons.beacons.get_mut(&beacon_id)?;
        if rec.phase != CrabBeaconPhase::Scanning {
            return None;
        }
        rec.phase = CrabBeaconPhase::LootRestricted;
        rec.self_destruct_at_sec = now.saturating_add(CRAB_LOOT_EXCLUSIVE_SECS);
        let drones_to_clear = std::mem::take(&mut rec.wave_npc_ball_ids);
        Some((
            rec.solar_system_id,
            rec.deployer_char_id,
            rec.self_destruct_at_sec,
            drones_to_clear,
            loot_entries,
        ))
    });

    let Some((sys_id, deployer_char_id, self_destruct_at_sec, drones_to_clear, loot_entries)) =
        info
    else {
        return;
    };

    if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
        for drone_bid in drones_to_clear {
            sys_handle.try_remove_ball(drone_bid);
        }
    }

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(beacon_item) = snap.items.get_mut(&beacon_id) {
            beacon_item.flag = InventoryFlag::None;
            beacon_item.version += 1;
        }
        for (iid, tid, qty) in loot_entries {
            snap.items.insert(
                iid,
                InventoryItemRecord {
                    item_id: iid,
                    type_id: tid,
                    owner_id: deployer_char_id,
                    location_id: beacon_id,
                    flag: InventoryFlag::Cargo,
                    quantity: qty.clamp(1, i64::from(i32::MAX)) as i32,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });

    if let Some(scene) = crate::router::notify_registry::BallparkScene::try_solar_system(sys_id) {
        let old_slim = crate::router::notify_registry::ToNotifyArg::into_notify_arg(
            build_crab_beacon_slim_kv(
                ctx,
                beacon_id,
                [("crabPhase", PyRep::String("Scanning".into()))],
            ),
        );
        ctx.emit_typed(
            NotificationTarget::SolarSystem(sys_id),
            crate::router::notify_registry::OnSlimItemChange {
                scene,
                old_slim,
                new_slim: build_crab_beacon_slim_kv(
                    ctx,
                    beacon_id,
                    [
                        ("crabPhase", PyRep::String("LootRestricted".into())),
                        ("crabSelfDestructAt", PyRep::Integer(self_destruct_at_sec as i64)),
                    ],
                ),
            },
        );
    }
    let level = get_system_interference_level_decayed(ctx, sys_id, now);
    let band = if level >= 0.70 { 3 } else if level >= 0.35 { 2 } else { 1 };
    ops::emit_interference_changed_clusterwide(ctx, sys_id, level, band);
}

fn self_destruct_crab_beacon(ctx: &ServerContext, beacon_id: i64) {
    let now = ctx.now_unix();
    let info = with_crab_beacons(ctx, |beacons| {
        let rec = beacons.get_mut(&beacon_id)?;
        if rec.phase == CrabBeaconPhase::SelfDestructed {
            return None;
        }
        let prev_phase = rec.phase;
        let prev_link_completes = rec.link_completes_at_sec;
        let prev_self_destruct = rec.self_destruct_at_sec;
        rec.phase = CrabBeaconPhase::SelfDestructed;
        let drones_to_clear = std::mem::take(&mut rec.wave_npc_ball_ids);
        Some((
            prev_phase,
            rec.solar_system_id,
            rec.deployer_char_id,
            rec.linked_char_id,
            rec.linked_ship_id,
            prev_link_completes,
            prev_self_destruct,
            rec.position,
            drones_to_clear,
        ))
    });

    let Some((
        prev_phase,
        sys_id,
        _deployer_char_id,
        linked_char_id,
        linked_ship_id,
        prev_link_completes,
        prev_self_destruct,
        pos_arr,
        drones_to_clear,
    )) = info
    else {
        return;
    };

    if prev_phase == CrabBeaconPhase::Linking {
        clear_crab_link_ship_effects(
            ctx,
            sys_id,
            beacon_id,
            linked_char_id,
            linked_ship_id,
        );
    }

    let sys_handle_opt = ctx.systems.get_handle(sys_id);
    if let Some(ref sys_handle) = sys_handle_opt {
        for drone_bid in drones_to_clear {
            sys_handle.try_remove_ball(drone_bid);
        }
        sys_handle.try_remove_ball(beacon_id);
    }

    let spawned_can_id = ctx.db.with_mut_snapshot(|snap| {
        let remaining_loot: Vec<i64> = snap
            .items
            .values()
            .filter(|i| i.location_id == beacon_id && i.quantity > 0)
            .map(|i| i.item_id)
            .collect();
        let can_id_opt = if !remaining_loot.is_empty() {
            snap.next_entity_id += 1;
            let can_id = snap.next_entity_id;
            snap.items.insert(
                can_id,
                InventoryItemRecord {
                    item_id: can_id,
                    type_id: 23, // Open-to-all Cargo Container
                    owner_id: 0,
                    location_id: sys_id as i64,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            snap.item_positions.insert(can_id, pos_arr);
            crate::sp6_lifecycle::record_wreck_or_container_meta_in_snap(snap, can_id, now, true);
            for iid in remaining_loot {
                if let Some(it) = snap.items.get_mut(&iid) {
                    it.location_id = can_id;
                    it.flag = InventoryFlag::Cargo;
                    it.owner_id = 0;
                    it.version += 1;
                }
            }
            Some(can_id)
        } else {
            None
        };
        snap.items.remove(&beacon_id);
        snap.item_positions.remove(&beacon_id);
        snap.sp6_lifecycle.space_object_meta.remove(&beacon_id);
        crate::services::mobile_deployables::write_deployable_state_snap(snap, |st| {
            st.deployables.remove(&beacon_id);
        });
        can_id_opt
    });

    if let Some(can_id) = spawned_can_id {
        with_crab_beacons(ctx, |beacons| {
            if let Some(rec) = beacons.get_mut(&beacon_id) {
                rec.open_container_id = Some(can_id);
            }
        });
        let can_cs = CombatState {
            shield_hp: 0.0,
            max_shield_hp: 0.0,
            armor_hp: 0.0,
            max_armor_hp: 0.0,
            structure_hp: 500.0,
            max_structure_hp: 500.0,
            ..CombatState::default()
        };
        if let Some(ref sys_handle) = sys_handle_opt {
            sys_handle.try_spawn_ball_with_combat(
                Ball {
                    id: can_id,
                    type_id: 23,
                    position: DVec3::from_array(pos_arr),
                    velocity: DVec3::ZERO,
                    max_velocity: 0.0,
                    inertia: 1.0,
                    mass: 1_000.0,
                    radius: 25.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                },
                can_cs,
            );
        }
    }

    if let Some(scene) = crate::router::notify_registry::BallparkScene::try_solar_system(sys_id) {
        let old_extras: Vec<(&'static str, PyRep)> = match prev_phase {
            CrabBeaconPhase::Idle | CrabBeaconPhase::SelfDestructed => Vec::new(),
            CrabBeaconPhase::Linking => vec![
                ("crabPhase", PyRep::String("Linking".into())),
                ("crabLinkedShipID", PyRep::Integer(linked_ship_id.unwrap_or(0))),
                ("crabLinkCompletesAt", PyRep::Integer(prev_link_completes as i64)),
            ],
            CrabBeaconPhase::Scanning => vec![("crabPhase", PyRep::String("Scanning".into()))],
            CrabBeaconPhase::LootRestricted => vec![
                ("crabPhase", PyRep::String("LootRestricted".into())),
                ("crabSelfDestructAt", PyRep::Integer(prev_self_destruct as i64)),
            ],
        };
        let old_slim = crate::router::notify_registry::ToNotifyArg::into_notify_arg(
            build_crab_beacon_slim_kv(ctx, beacon_id, old_extras),
        );
        ctx.emit_typed(
            NotificationTarget::SolarSystem(sys_id),
            crate::router::notify_registry::OnSlimItemChange {
                scene,
                old_slim,
                new_slim: build_crab_beacon_slim_kv(
                    ctx,
                    beacon_id,
                    [
                        ("crabPhase", PyRep::String("SelfDestructed".into())),
                        ("openContainerID", PyRep::Integer(spawned_can_id.unwrap_or(0))),
                    ],
                ),
            },
        );
    }
}

fn is_crab_linked_ship_valid(ctx: &ServerContext, rec: &CrabBeaconRecord, require_range: bool) -> bool {
    let Some(sid) = rec.linked_ship_id.filter(|&id| id > 0) else { return false };
    if let Some(cid) = rec.linked_char_id {
        let docked = ctx.db.with_snapshot(|snap| {
            snap.characters.get(&cid).is_none_or(|c| c.station_id.is_some() || c.structure_id.is_some())
        });
        if docked { return false; }
    }
    let Some(sys_handle) = ctx.systems.active_system_handles().into_iter().find(|(id, _)| *id == rec.solar_system_id).map(|(_, h)| h) else { return false };
    let view = sys_handle.view();
    let Some(sb) = view.balls.get(&sid) else { return false };
    if matches!(sb.mode, MovementMode::Warp { .. }) || view.combat_states.get(&sid).is_some_and(|cs| cs.structure_hp <= 0.0) {
        return false;
    }
    if require_range {
        let bpos = view.balls.get(&rec.beacon_id).map(|b| b.position).unwrap_or_else(|| DVec3::from_array(rec.position));
        if (sb.position.distance(bpos) - sb.radius - 400.0).max(0.0) > CRAB_LINK_RANGE_M {
            return false;
        }
    }
    true
}

fn advance_single_crab_beacon(ctx: &ServerContext, beacon_id: i64, now: u64) {
    let Some(mut cur) = read_crab_beacons(ctx, |beacons| beacons.get(&beacon_id).cloned()) else { return };
    if cur.phase == CrabBeaconPhase::SelfDestructed {
        return;
    }
    if cur.phase == CrabBeaconPhase::Idle
        && cur.deployed_at_sec > 0
        && now >= cur.deployed_at_sec.saturating_add(CRAB_BEACON_IDLE_LIFETIME_SECS)
    {
        self_destruct_crab_beacon(ctx, beacon_id);
        return;
    }
    if cur.phase == CrabBeaconPhase::Linking && !is_crab_linked_ship_valid(ctx, &cur, true) {
        clear_crab_link_ship_effects(ctx, cur.solar_system_id, beacon_id, cur.linked_char_id, cur.linked_ship_id);
        with_crab_beacons(ctx, |beacons| {
            if let Some(b) = beacons.get_mut(&beacon_id) {
                b.phase = CrabBeaconPhase::Idle;
                b.linked_char_id = None;
                b.linked_ship_id = None;
            }
        });
        return;
    }

    if cur.phase == CrabBeaconPhase::Linking && now >= cur.link_completes_at_sec {
        clear_crab_link_ship_effects(
            ctx,
            cur.solar_system_id,
            beacon_id,
            cur.linked_char_id,
            cur.linked_ship_id,
        );
        with_crab_beacons(ctx, |beacons| {
            if let Some(b) = beacons.get_mut(&beacon_id) {
                b.phase = CrabBeaconPhase::Scanning;
            }
        });
        spawn_crab_rogue_drone_wave(ctx, beacon_id, 1);
        let Some(updated) = read_crab_beacons(ctx, |beacons| beacons.get(&beacon_id).cloned()) else {
            return;
        };
        cur = updated;
    }

    if cur.phase == CrabBeaconPhase::Scanning {
        let wave2_at = cur.link_completes_at_sec.saturating_add(200);
        let wave3_at = cur.link_completes_at_sec.saturating_add(400);
        if cur.waves_spawned < 2 && now >= wave2_at {
            spawn_crab_rogue_drone_wave(ctx, beacon_id, 2);
        }
        if cur.waves_spawned < 3 && now >= wave3_at {
            spawn_crab_rogue_drone_wave(ctx, beacon_id, 3);
        }
        let (waves_spawned, alive_drones) = prune_dead_crab_wave_drones(ctx, beacon_id);
        let (waves_after, alive_after) = if alive_drones == 0 && waves_spawned > 0 && waves_spawned < 3 {
            spawn_crab_rogue_drone_wave(ctx, beacon_id, waves_spawned + 1);
            prune_dead_crab_wave_drones(ctx, beacon_id)
        } else {
            (waves_spawned, alive_drones)
        };
        let scan_ship_ok = is_crab_linked_ship_valid(ctx, &cur, false);
        if scan_ship_ok && now >= cur.scan_completes_at_sec && waves_after >= 3 && alive_after == 0 {
            finalize_crab_scan_success(ctx, beacon_id, now);
            if let Some(updated) = read_crab_beacons(ctx, |beacons| beacons.get(&beacon_id).cloned()) {
                cur = updated;
            }
        }
    }

    if cur.phase == CrabBeaconPhase::LootRestricted && now >= cur.self_destruct_at_sec {
        self_destruct_crab_beacon(ctx, beacon_id);
    }
}

fn has_any_crab_beacons(ctx: &ServerContext) -> bool {
    ctx.db.with_snapshot(|snap| !snap.crab_beacons.beacons.is_empty())
}

fn has_special_sites_state(ctx: &ServerContext) -> bool {
    ctx.db.with_snapshot(|snap| {
        snap.pve_special_sites != eve_db::PveSpecialSitesState::default()
    })
}

/// Advances all active CRAB beacons across the cluster up to `ctx.now_unix()`.
pub fn tick_all_crab_beacons(ctx: &ServerContext) {
    if !has_any_crab_beacons(ctx) {
        return;
    }
    let now = ctx.now_unix();
    let ids: Vec<i64> = read_crab_beacons(ctx, |beacons| {
        beacons
            .values()
            .filter(|b| b.phase != CrabBeaconPhase::SelfDestructed)
            .map(|b| b.beacon_id)
            .collect()
    });
    for bid in ids {
        advance_single_crab_beacon(ctx, bid, now);
    }
}

/// Advances active CRAB beacons in `sys_id` on the 1 Hz solar system actor tick.
pub async fn tick_crab_beacons_in_system(ctx: &ServerContext, sys_id: SolarSystemId) {
    if !has_any_crab_beacons(ctx) {
        return;
    }
    let now = ctx.now_unix();
    let ids: Vec<i64> = read_crab_beacons(ctx, |beacons| {
        beacons
            .values()
            .filter(|b| {
                b.solar_system_id == sys_id && b.phase != CrabBeaconPhase::SelfDestructed
            })
            .map(|b| b.beacon_id)
            .collect()
    });
    for bid in ids {
        advance_single_crab_beacon(ctx, bid, now);
    }
}

/// Called when an NPC ball is destroyed in `solar_system_id`; advances CRAB Rogue Drone waves if cleared early.
pub async fn on_crab_wave_npc_destroyed(
    systems: &Arc<crate::system_actor::SystemRegistry>,
    db: &Arc<WorldRepository>,
    sde: &Arc<eve_sde::SdeRegistry>,
    solar_system_id: SolarSystemId,
    npc_ball_id: i64,
) {
    let sys_handle_opt = systems.get_handle(solar_system_id);
    let next_wave_info = db.with_mut_snapshot(|snap| {
        let mut to_spawn = None;
        let mut next_id = snap.next_entity_id;
        for b in snap.crab_beacons.beacons.values_mut() {
            if b.solar_system_id == solar_system_id && b.wave_npc_ball_ids.contains(&npc_ball_id) {
                b.wave_npc_ball_ids.retain(|&id| id != npc_ball_id);
                if sys_handle_opt.is_some()
                    && b.phase == CrabBeaconPhase::Scanning
                    && b.wave_npc_ball_ids.is_empty()
                    && b.waves_spawned < 3
                {
                    let next_w = b.waves_spawned + 1;
                    b.waves_spawned = next_w;
                    let drone_types = ops::resolve_crab_wave_drone_types(sde, b.type_id, next_w);
                    let mut allocated = Vec::with_capacity(drone_types.len());
                    for tid in drone_types {
                        next_id += 1;
                        let bid = next_id;
                        b.wave_npc_ball_ids.push(bid);
                        allocated.push((bid, tid));
                    }
                    to_spawn = Some((b.beacon_id, next_w, DVec3::from_array(b.position), allocated));
                }
                break;
            }
        }
        snap.next_entity_id = next_id;
        to_spawn
    });

    if let (Some(sys_handle), Some((beacon_id, next_w, beacon_pos, allocated))) =
        (sys_handle_opt, next_wave_info)
    {
        for (idx, (bid, tid)) in allocated.into_iter().enumerate() {
            systems.claim_special_site_ball(solar_system_id, bid);
            let angle = (idx as f64) * 1.4 + f64::from(next_w);
            let offset = DVec3::new(angle.cos() * 4_500.0, 250.0 * f64::from(next_w), angle.sin() * 4_500.0);
            let cs = build_rogue_drone_combat(sde, tid);
            let _ = sys_handle
                .spawn_ball_with_combat(
                    Ball {
                        id: bid,
                        type_id: tid,
                        position: beacon_pos + offset,
                        velocity: DVec3::ZERO,
                        max_velocity: 280.0,
                        inertia: 1.0,
                        mass: 15_000.0,
                        radius: 45.0,
                        speed_fraction: 0.0,
                        mode: MovementMode::Orbit {
                            target_id: beacon_id,
                            range: 4_500.0,
                        },
                    },
                    cs,
                )
                .await;
        }
    }
}

fn ensure_beacon_registered_from_item(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    beacon_id: i64,
) -> Option<CrabBeaconRecord> {
    if let Some(rec) = read_crab_beacons(ctx, |beacons| beacons.get(&beacon_id).cloned()) {
        return Some(rec);
    }
    let item_info = ctx.db.with_snapshot(|snap| {
        let it = snap.items.get(&beacon_id)?;
        if !is_crab_beacon_type(&ctx.sde, it.type_id) {
            return None;
        }
        if it.location_id != sys_id as i64 {
            return None;
        }
        let pos = snap.item_positions.get(&beacon_id).copied().unwrap_or([0.0; 3]);
        Some((it.type_id, it.owner_id, DVec3::from_array(pos)))
    });
    let (type_id, owner_id, pos) = item_info?;
    register_crab_beacon(ctx, beacon_id, type_id, owner_id, sys_id, pos);
    read_crab_beacons(ctx, |beacons| beacons.get(&beacon_id).cloned())
}

fn beacon_state_keyval(rec: &CrabBeaconRecord, now: u64) -> PyRep {
    let remaining_link = if rec.phase == CrabBeaconPhase::Linking {
        rec.link_completes_at_sec.saturating_sub(now) as i64
    } else {
        0
    };
    let remaining_scan = if rec.phase == CrabBeaconPhase::Scanning {
        rec.scan_completes_at_sec.saturating_sub(now) as i64
    } else {
        0
    };
    let remaining_loot_lock = if rec.phase == CrabBeaconPhase::LootRestricted {
        rec.self_destruct_at_sec.saturating_sub(now) as i64
    } else {
        0
    };
    PyRep::keyval([
        ("beaconID", PyRep::Integer(rec.beacon_id)),
        ("typeID", PyRep::Integer(rec.type_id as i64)),
        ("solarSystemID", PyRep::Integer(rec.solar_system_id as i64)),
        ("deployerCharID", PyRep::Integer(rec.deployer_char_id)),
        ("phase", PyRep::String(rec.phase.as_str().into())),
        ("linked", PyRep::Bool(rec.phase == CrabBeaconPhase::Linking)),
        ("linkedCharID", rec.linked_char_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
        ("linkedShipID", rec.linked_ship_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
        ("linkDurationSeconds", PyRep::Integer(CRAB_LINK_DURATION_SECS as i64)),
        ("linkCompletesAtUnix", PyRep::Integer(rec.link_completes_at_sec as i64)),
        ("linkRemainingSeconds", PyRep::Integer(remaining_link)),
        ("scanDurationSeconds", PyRep::Integer(CRAB_SCAN_DURATION_SECS as i64)),
        ("scanCompletesAtUnix", PyRep::Integer(rec.scan_completes_at_sec as i64)),
        ("scanRemainingSeconds", PyRep::Integer(remaining_scan)),
        ("selfDestructAtUnix", PyRep::Integer(rec.self_destruct_at_sec as i64)),
        ("lootRestrictedRemainingSeconds", PyRep::Integer(remaining_loot_lock)),
        ("wavesSpawned", PyRep::Integer(rec.waves_spawned as i64)),
        ("activeWaveDrones", PyRep::Integer(rec.wave_npc_ball_ids.len() as i64)),
        ("openContainerID", rec.open_container_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
    ])
}

/// Handles V24 `beyonce.CallComponentFromClient` calls targeting a CRAB beacon (`linkWithShip` & `crabBeacon`).
#[allow(clippy::too_many_arguments)]
pub async fn handle_crab_component_call(
    ctx: &ServerContext,
    _session: &SessionState,
    sys_id: SolarSystemId,
    char_id: i64,
    ship_id: i64,
    beacon_id: i64,
    comp_name: &str,
    comp_method: &str,
    _args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let Some(initial_rec) = ensure_beacon_registered_from_item(ctx, sys_id, beacon_id) else {
        return Err(BridgeRpcError::user_error("CrabBeaconNotFound"));
    };
    if initial_rec.solar_system_id != sys_id {
        return Err(BridgeRpcError::user_error("TargetNotInSameSystem"));
    }

    advance_single_crab_beacon(ctx, beacon_id, ctx.now_unix());
    let now = ctx.now_unix();

    match (comp_name, comp_method) {
        ("linkWithShip" | "crabBeacon", "GetLinkState" | "GetState") => {
            let rec = read_crab_beacons(ctx, |beacons| beacons.get(&beacon_id).cloned())
                .unwrap_or(initial_rec);
            Ok(beacon_state_keyval(&rec, now))
        }
        ("linkWithShip", "InitiateLink" | "InitiateLinkQuick") => {
            validate_crab_deployment_system(&ctx.sde, sys_id)?;
            if crate::services::inventory_fitting::fitting_cyno_portal::active_cyno_jammer(ctx, sys_id).is_some() {
                return Err(BridgeRpcError::user_error("CynoJammed"));
            }

            let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
                return Err(BridgeRpcError::ship_not_in_space(
                    ship_id,
                    Some(char_id),
                    Some(sys_id),
                    "CrabBeaconLink",
                    "Active ship is not spawned in space",
                ));
            };
            let (_, ship_ball) = sys_handle
                .get_ball_snapshot(ship_id)
                .await
                .ok()
                .flatten()
                .ok_or_else(|| {
                    BridgeRpcError::ship_not_in_space(
                        ship_id,
                        Some(char_id),
                        Some(sys_id),
                        "CrabBeaconLink",
                        "Active ship is not spawned in space",
                    )
                })?;
            let cs = sys_handle
                .get_combat_state(ship_id)
                .await
                .ok()
                .flatten()
                .unwrap_or_default();
            if cs.is_cloaked {
                return Err(BridgeRpcError::user_error("CannotLinkWhileCloaked"));
            }

            let beacon_pos = if let Some((_, b)) = sys_handle.get_ball_snapshot(beacon_id).await.ok().flatten() {
                b.position
            } else {
                DVec3::from_array(initial_rec.position)
            };
            let dist = (ship_ball.position.distance(beacon_pos) - ship_ball.radius - 400.0).max(0.0);
            if dist > CRAB_LINK_RANGE_M {
                return Err(BridgeRpcError::user_error("OutOfCrabLinkRange"));
            }

            if !is_eligible_crab_ship(&ctx.sde, initial_rec.type_id, ship_ball.type_id) {
                return Err(BridgeRpcError::user_error("IneligibleShipForCrabLink"));
            }

            let link_completes = now + CRAB_LINK_DURATION_SECS;
            let scan_completes = link_completes + CRAB_SCAN_DURATION_SECS;
            let self_destruct_at = scan_completes + CRAB_LOOT_EXCLUSIVE_SECS;

            // Validate ship link, interference capacity, beacon state, CEQ debit, and beacon
            // transition inside one atomic snapshot transaction so failures never lose CEQ (`ECO-84`).
            let (
                effective_ceq_cost,
                interference_cost_mod,
                updated_energy,
                interference_change,
                new_interference,
                old_slim_extras,
            ) = ctx.db.try_with_mut_snapshot(|snap| {
                if snap.pve_special_sites.sim_clock_sec < now {
                    snap.pve_special_sites.sim_clock_sec = now;
                }
                let effective_now = now.max(snap.pve_special_sites.sim_clock_sec).max(1_775_000_000);
                if snap.crab_beacons.beacons.values().any(|b| {
                    b.phase == CrabBeaconPhase::Linking
                        && b.linked_ship_id == Some(ship_id)
                        && effective_now < b.link_completes_at_sec
                }) {
                    return Err(BridgeRpcError::user_error("ShipAlreadyLinkedToCrab"));
                }

                let current_level = ops::decayed_interference_level_in_reg(
                    &mut snap.pve_special_sites,
                    sys_id,
                    now,
                    INTERFERENCE_DECAY_WINDOW_SECS,
                );
                if current_level + CRAB_INTERFERENCE_DELTA > 1.0 + 1e-6 {
                    return Err(BridgeRpcError::user_error("ExcessInterference"));
                }

                let already_active = snap
                    .crab_beacons
                    .beacons
                    .get(&beacon_id)
                    .is_none_or(|b| b.phase != CrabBeaconPhase::Idle);
                if already_active {
                    return Err(BridgeRpcError::user_error("CrabBeaconAlreadyActive"));
                }

                let (effective_ceq_cost, interference_cost_mod) =
                    ops::effective_crab_ceq_cost(CRAB_CEQ_COST, current_level);
                let updated_energy = consume_character_energy_in_snap(
                    snap,
                    char_id,
                    effective_ceq_cost,
                    now,
                )?;

                let interference_change = ops::apply_interference_activity_in_reg(
                    &mut snap.pve_special_sites,
                    sys_id,
                    CRAB_INTERFERENCE_DELTA,
                    INTERFERENCE_DECAY_WINDOW_SECS,
                    now,
                );
                let new_interference = ops::decayed_interference_level_in_reg(
                    &mut snap.pve_special_sites,
                    sys_id,
                    now,
                    INTERFERENCE_DECAY_WINDOW_SECS,
                );

                let b = snap
                    .crab_beacons
                    .beacons
                    .get_mut(&beacon_id)
                    .ok_or_else(|| {
                        BridgeRpcError::new(
                            "CrabBeaconAlreadyActive",
                            "CrabBeaconAlreadyActive",
                        )
                    })?;
                let prev_extras = match b.phase {
                    CrabBeaconPhase::Idle => Vec::new(),
                    CrabBeaconPhase::Linking => vec![
                        ("crabPhase", PyRep::String("Linking".into())),
                        ("crabLinkedShipID", PyRep::Integer(b.linked_ship_id.unwrap_or(0))),
                        ("crabLinkCompletesAt", PyRep::Integer(b.link_completes_at_sec as i64)),
                    ],
                    CrabBeaconPhase::Scanning => {
                        vec![("crabPhase", PyRep::String("Scanning".into()))]
                    }
                    CrabBeaconPhase::LootRestricted => vec![
                        ("crabPhase", PyRep::String("LootRestricted".into())),
                        ("crabSelfDestructAt", PyRep::Integer(b.self_destruct_at_sec as i64)),
                    ],
                    CrabBeaconPhase::SelfDestructed => Vec::new(),
                };
                b.phase = CrabBeaconPhase::Linking;
                b.linked_char_id = Some(char_id);
                b.linked_ship_id = Some(ship_id);
                b.link_started_at_sec = now;
                b.link_completes_at_sec = link_completes;
                b.scan_completes_at_sec = scan_completes;
                b.self_destruct_at_sec = self_destruct_at;

                Ok((
                    effective_ceq_cost,
                    interference_cost_mod,
                    updated_energy,
                    interference_change,
                    new_interference,
                    prev_extras,
                ))
            })?;

            emit_character_energy_changed(ctx, char_id, &updated_energy);
            if let Some((level, new_band)) = interference_change {
                ops::emit_interference_changed_clusterwide(ctx, sys_id, level, new_band);
            }

            apply_crab_link_ship_effects(
                ctx,
                sys_id,
                beacon_id,
                char_id,
                ship_id,
                link_completes,
            );

            if let Some(scene) =
                crate::router::notify_registry::BallparkScene::try_solar_system(sys_id)
            {
                let old_slim = crate::router::notify_registry::ToNotifyArg::into_notify_arg(
                    build_crab_beacon_slim_kv(ctx, beacon_id, old_slim_extras),
                );
                ctx.emit_typed(
                    NotificationTarget::SolarSystem(sys_id),
                    crate::router::notify_registry::OnSlimItemChange {
                        scene,
                        old_slim,
                        new_slim: build_crab_beacon_slim_kv(
                            ctx,
                            beacon_id,
                            [
                                ("crabPhase", PyRep::String("Linking".into())),
                                ("crabLinkedShipID", PyRep::Integer(ship_id)),
                                ("crabLinkCompletesAt", PyRep::Integer(link_completes as i64)),
                            ],
                        ),
                    },
                );
            }

            Ok(PyRep::keyval([
                ("beaconID", PyRep::Integer(beacon_id)),
                ("shipID", PyRep::Integer(ship_id)),
                ("linked", PyRep::Bool(true)),
                ("phase", PyRep::String("linking".into())),
                ("linkDurationSeconds", PyRep::Integer(CRAB_LINK_DURATION_SECS as i64)),
                ("linkCompletesAtUnix", PyRep::Integer(link_completes as i64)),
                ("scanDurationSeconds", PyRep::Integer(CRAB_SCAN_DURATION_SECS as i64)),
                ("scanCompletesAtUnix", PyRep::Integer(scan_completes as i64)),
                ("selfDestructAtUnix", PyRep::Integer(self_destruct_at as i64)),
                ("resistanceBonusPct", PyRep::Real(10.0)),
                ("ceqCost", PyRep::Integer(effective_ceq_cost)),
                ("interferenceCostModifier", PyRep::Real(interference_cost_mod)),
                ("ceqRemaining", PyRep::Integer(updated_energy.current_energy)),
                ("systemInterference", PyRep::Real(new_interference)),
            ]))
        }
        _ => Err(BridgeRpcError {
            code: "UnsupportedComponentCall".into(),
            message: format!("Unsupported CRAB component call {comp_name}.{comp_method}"),
            client_error: None,
        }),
    }
}

pub const INTERFERENCE_DECAY_WINDOW_SECS: f64 = 25.0 * 3_600.0; // 25 hours = 90,000s

pub fn on_server_clock_advanced(ctx: &ServerContext, delta_sec: u64) {
    if !has_special_sites_state(ctx) {
        return;
    }
    let now_u = ctx.now_unix();
    let any_due = read_pve_special_reg(ctx, |reg| {
        reg.roaming_storms
            .iter()
            .any(|s| s.next_move_at_sec > 0 && now_u >= s.next_move_at_sec)
    });
    let should_move_storms = if any_due {
        with_pve_special_reg(ctx, |reg| {
            let still_due = reg
                .roaming_storms
                .iter()
                .any(|s| s.next_move_at_sec > 0 && now_u >= s.next_move_at_sec);
            if still_due {
                if reg.sim_clock_sec < now_u {
                    reg.sim_clock_sec = now_u;
                }
                advance_roaming_storms(ctx, reg, delta_sec);
            }
            still_due
        })
    } else {
        false
    };
    tick_all_crab_beacons(ctx);
    let inc_due = delta_sec > 0 && read_pve_special_reg(ctx, |reg| {
        !reg.incursions.is_empty() && (reg.incursion_lifecycle.len() < reg.incursions.len()
            || reg.incursions.iter().any(|(cid, inc)| {
                let m = reg.incursion_lifecycle.get(cid);
                m.is_none_or(|x| x.spawned_at_sec == 0)
                    || (inc.state == "Withdrawing" && m.is_some_and(|x| now_u >= x.withdraw_until_sec.unwrap_or(x.last_site_completed_sec + crate::services::pve_incursion_lifecycle::INCURSION_WITHDRAWAL_DURATION_SEC)))
                    || (inc.state != "Ended" && inc.state != "Withdrawing" && inc.influence < 1.0
                        && now_u > m.map_or(0, |x| x.last_regen_sec.max(x.last_site_completed_sec)))
            })
            || reg.incursions.values().filter(|i| i.state != "Ended").count() < crate::services::pve_incursion_lifecycle::TARGET_ACTIVE_INCURSIONS)
    });
    if inc_due {
        crate::services::pve_incursion_lifecycle::advance_incursion_lifecycles(ctx);
    }
    if should_move_storms {
        sync_metaliminal_storm_effects_and_sites(ctx);
    }
}

pub fn get_system_interference_level_decayed(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
    now_sec: u64,
) -> f64 {
    with_pve_special_reg(ctx, |reg| {
        let Some(entry) = reg.interference_by_system.get_mut(&solar_system_id) else {
            return 0.0;
        };
        if entry.last_updated_sec > 0 && now_sec > entry.last_updated_sec {
            let elapsed = now_sec - entry.last_updated_sec;
            let decay = (elapsed as f64) / INTERFERENCE_DECAY_WINDOW_SECS;
            entry.interference_level = (entry.interference_level - decay).max(0.0);
            entry.band = if entry.interference_level >= 0.70 {
                3
            } else if entry.interference_level >= 0.35 {
                2
            } else {
                1
            };
            entry.last_updated_sec = now_sec;
        }
        entry.interference_level
    })
}

pub fn record_system_interference_activity_with_char(
    ctx: &ServerContext,
    _char_id: i64,
    solar_system_id: SolarSystemId,
    activity_delta: f64,
) {
    if let Some((level, new_band)) = ops::apply_interference_activity(
        ctx,
        solar_system_id,
        activity_delta,
        INTERFERENCE_DECAY_WINDOW_SECS,
    ) {
        ops::emit_interference_changed_clusterwide(ctx, solar_system_id, level, new_band);
    }
}

pub fn record_system_interference_activity(
    ctx: &ServerContext,
    session: &mut SessionState,
    solar_system_id: SolarSystemId,
    activity_delta: f64,
) {
    if let Some((level, new_band)) = ops::apply_interference_activity(
        ctx,
        solar_system_id,
        activity_delta,
        INTERFERENCE_DECAY_WINDOW_SECS,
    ) {
        let local_state = crate::services::pve_special_sites::build_interference_state_keyval_at(
            solar_system_id,
            level,
            new_band,
            ctx.now_unix(),
        );
        crate::router::notify_registry::push_typed_session_notification(
            session,
            crate::router::notify_registry::OnSolarsystemInterferenceChanged {
                solar_system_id: solar_system_id as i64,
                new_interference_state: local_state.clone(),
            },
        );
        ctx.emit_typed(
            NotificationTarget::SolarSystem(solar_system_id),
            crate::router::notify_registry::OnSolarsystemInterferenceChanged {
                solar_system_id: solar_system_id as i64,
                new_interference_state: local_state,
            },
        );
    }
}

#[cfg(test)]
#[path = "pve_crab_beacons_tests.rs"]
mod pve_crab_beacons_tests;
