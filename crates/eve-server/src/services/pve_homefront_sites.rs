//! `pve_homefront_sites` — Persisted V24 Homefront Operations runtime (`DungeonRuntimeStore`),
//! outer beacon + acceleration gate separation, multi-role archetype state machines,
//! live space/combat/mining/hacking/salvage/scanner/clock progression, and atomic whole-cent payouts.
//!
//! ## `R1` Alignment Path (`DungeonRuntimeInstance` / `#1495`)
//! Homefront runtime state currently lives in `DungeonRuntimeStore::homefront_runtimes`
//! (`eve_db::service_domains::pve_sites::HomefrontRuntimeRecord`) and resolves archetype
//! definitions through `pve_special_sites_ops::resolve_homefront_archetype_blueprint`.
//! To unify Homefront with `DungeonRuntimeInstance` (`#1495`) and remove the remaining `RT-19`
//! test-only public helpers (`spawn_homefront_site_for_dungeon`, `raid_tackle_and_destroy_hauler`,
//! etc. still imported by `tests/it/`):
//! 1. Migrate the remaining `tests/it/` callers onto `handle_get_homefront_site_instances`,
//!    `beyonce.ActivateAccelerationGate`, and live combat/mining/hacking/invbroker flows (`#1485` Track 2).
//! 2. Remove or `#[cfg(test)]`-gate those `RT-19` helpers once `tests/it/` no longer imports them.
//! 3. Map `HomefrontRuntimeRecord` outer/pocket rooms, `entered_pilots`, and objective state onto
//!    `DungeonRuntimeInstance` rooms (`gated = true`) and `DungeonRuntimeStore::instances` so deadspace
//!    warp-in blocking, restart reconciliation, and blueprint loading share one unified dungeon path.
//!
// parity: feat:pve.homefront-ops
// parity: rpc:dungeonInstanceCacheMgr.GetHomefrontSiteInstances

#![forbid(unsafe_code)]

use crate::router::notify_registry::{typed_args_checked, OnLPChange, TypedNotification};
use crate::router::ServerContext;
use crate::services::combat_crimewatch::{
    insert_extended_npc, insert_extended_npcs_with_locks, mutate_extended_npc,
    remove_extended_npcs_with_locks, ExtendedNpcEntity,
};
use crate::services::pve_exploration_seeding::build_type_combat_state_from_sde;
use crate::services::pve_hacking_board::resolve_fitted_analyzer_virus_stats;
use crate::services::pve_special_sites::PveSpecialSitesRegistry;
use crate::services::pve_special_sites_ops::{
    compute_homefront_fleet_payouts, is_homefront_exordium_system,
    resolve_homefront_archetype_blueprint, resolve_sde_homefront_templates_for_system,
    validate_homefront_ship_eligibility, HomefrontArchetype, HomefrontFleetPayoutSummary,
    HomefrontOperationBlueprint, HomefrontParticipantContribution, HomefrontPilotPayout,
    HomefrontRole, HomefrontShipEligibility, HOMEFRONT_RAID_CARGO_VOLUME_M3,
};
use crate::services::space_nav_movement_guard::{AccelerationGateKind, MovementIntent};
use crate::system_actor::{AsteroidState, SystemHandle, SystemRegistry, SystemView};
use eve_db::{
    AsteroidRecord, Effects, HomefrontArchetypeKind, HomefrontBlueprintRecord,
    HomefrontContributionRecord, HomefrontProgressRecord, HomefrontRoleKind,
    HomefrontRuntimeRecord, HomefrontShipEligibilityRecord, HomefrontSiteRecord, InventoryFlag,
    InventoryItemRecord, IskCents, WorldRepository, WorldStateSnapshot,
};
use eve_destiny::{Ball, CombatState, DamageVector, MovementMode};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::{SdeRegistry, SolarSystemId, TypeId};
use glam::DVec3;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

// DERIVED: V24 SDE object typeIDs & gate geometry for Homefront Operations.
pub(crate) const HOMEFRONT_BEACON_TYPE_ID: TypeId = 77_149; // SDE: Homefront Operations Beacon (group 310)
pub(crate) const HOMEFRONT_ACCEL_GATE_TYPE_ID: TypeId = 17_831; // SDE: Acceleration Gate (group 366)
const HOMEFRONT_CARGO_CONTAINER_TYPE_ID: TypeId = 23; // SDE: Cargo Container (group 12)
// DERIVED (RT-40): Named SDE-verified fallback type IDs used ONLY when a blueprint omits an
// optional archetype type ID; every substitution emits `tracing::warn!`.
pub(super) const HOMEFRONT_FALLBACK_RAID_HAULER_TYPE_ID: TypeId = 77_192; // SDE: Vila Allopoiesis Nexus Spawner 2 (group 227)
const HOMEFRONT_FALLBACK_MUTANITE_TYPE_ID: TypeId = 77_118; // SDE: Amperum Mutanite (group 4568)
const HOMEFRONT_FALLBACK_DREAD_BASE_TYPE_ID: TypeId = 77_195; // SDE: Quantum-Override Broadcaster (group 4576)
const HOMEFRONT_FALLBACK_PROTECTEE_TYPE_ID: TypeId = 77_196; // SDE: Remote Jamming Array (group 306)
const HOMEFRONT_FALLBACK_DREADNOUGHT_TYPE_ID: TypeId = 77_197; // SDE: Remote Shield Array (group 306)
const HOMEFRONT_FALLBACK_SIGNAL_ARRAY_TYPE_ID: TypeId = 77_198; // SDE: Remote Cloaking Array (group 306)
const HOMEFRONT_FALLBACK_SIGNAL_RELAY_TYPE_ID: TypeId = 77_199; // SDE: Sacred Exploiter (group 4576)
const HOMEFRONT_FALLBACK_TRAFFIC_STATION_TYPE_ID: TypeId = 77_304; // SDE: Charon Requisition (group 952)
const HOMEFRONT_FALLBACK_RIFT_ARRAY_TYPE_ID: TypeId = 81_402; // SDE: Destabilizing Array (group 4576)
pub(super) const HOMEFRONT_TRAFFIC_HAULER_TYPE_ID: TypeId = 649; // SDE: Tayra (group 28)
const HOMEFRONT_GATE_ACTIVATION_RANGE_M: f64 = 2_500.0;
const HOMEFRONT_POCKET_Z_OFFSET_M: f64 = 1_000_000.0;
const HOMEFRONT_POCKET_LANDING_Y_M: f64 = -1_500.0;
// DERIVED (RT-41): Synthetic outer-site warp-in coordinates spaced per active system slot index
// (`(slot_idx + 1) * 12_000_000 km`, `z = 4_000_000 km`), because V24 SDE does not ship
// per-system Homefront warp-in coordinates.
const HOMEFRONT_OUTER_SLOT_X_STEP_M: f64 = 1.2e10;
const HOMEFRONT_OUTER_SITE_Z_M: f64 = 4.0e9;
// DERIVED (RT-41): Pocket entry landing ring step (`300 m` per ring, 8 angular slots/ring) derived
// from pilot entry order so entrants never collide on `char_id % 7`.
const HOMEFRONT_POCKET_LANDING_STEP_M: f64 = 300.0;
const HOMEFRONT_POCKET_LANDING_RING_SLOTS: u64 = 8;
// DERIVED (RT-41): Effectively infinite recharge time (`1.0e12 ms` ~= 31.7 years) to freeze passive
// Dreadnought capacitor regeneration so pilots must supply cap via Remote Capacitor Transmitters.
const HOMEFRONT_DREAD_FROZEN_CAP_RECHARGE_MS: f64 = 1.0e12;
const HOMEFRONT_WARP_ARRIVAL_RADIUS_M: f64 = 50_000.0;
const HOMEFRONT_AAR_ROCKS_PER_WAVE: usize = 12;
const HOMEFRONT_AAR_UNITS_PER_ROCK: u32 = 27;
const HOMEFRONT_AAR_MUTANITE_TYPE_ID: TypeId = 77_524; // SDE: Admixti Mutanite (group 4568)
pub(super) const HOMEFRONT_AAR_BASILEUS_TYPE_ID: TypeId = 77_702; // SDE: Tyrannos Basileus (group 4574)
pub(super) const HOMEFRONT_AAR_CACHE_TYPE_ID: TypeId = 77_727; // SDE: Faulty Triglavian Cache (group 4576)
const HOMEFRONT_AAR_CACHE_WRECK_TYPE_ID: TypeId = 84_467; // SDE: Faulty Triglavian Cache Wreck (group 186)
const HOMEFRONT_AAR_ESCORT_DPS: f64 = 100.0;
const HOMEFRONT_AAR_ESCORT_ORBIT_M: f64 = 3_500.0;
const HOMEFRONT_AAR_ESCORT_OPTIMAL_M: f64 = 20_000.0;
const HOMEFRONT_SALVAGE_WRECK_TYPE_ID: TypeId = 81_438; // SDE: Wreckage (group 186)
const HOMEFRONT_SALVAGE_NPC_OWNER_ID: i64 = 1_000_125;
pub const HOMEFRONT_SALVAGE_DATA_TYPE_ID: TypeId = 81_352; // SDE: Encrypted 'Istina' Data (group 4575)
const HOMEFRONT_SALVAGE_WERPOST_TYPE_ID: TypeId = 83_590; // SDE: Malfunctioning Werpost (group 4576)
const HOMEFRONT_MIN_SALVAGE_BONUS_PCT: f64 = 20.0;
pub(super) const HOMEFRONT_TRAFFIC_CONTRABAND_TYPE_ID: TypeId = 81_383; // SDE: Contraband Data (group 4575)
const HOMEFRONT_MUTANITE_UNIT_VOLUME_M3: f64 = 4.0;
pub(super) const HOMEFRONT_RAID_CRATE_TYPE_ID: TypeId = 77_473; // SDE: Warclone Blanks Vat (group 4575)
const HOMEFRONT_SIGNAL_VULN_WINDOW_SECS: u64 = 90;
pub(super) const HOMEFRONT_TRAFFIC_TIMER_SECS: u64 = 540;
pub(crate) const HOMEFRONT_RESEED_GRACE_SECS: u64 = 300;
const HOMEFRONT_MIN_SKILL_CONTRIBUTION: f64 = 1_000.0;
const HOMEFRONT_RIFT_ARRAY_MAX_CAP_GJ: f64 = 4_000.0;

pub const HOMEFRONT_SYSTEMS: &[SolarSystemId] =
    &[30_000_142_u32, 30_002_187, 30_002_659, 30_002_510];

/// DERIVED (`RT-41`): Computes outer-site warp-in coordinates for active slot `slot_idx`.
fn homefront_outer_site_position(slot_idx: usize) -> [f64; 3] {
    [
        ((slot_idx as f64) + 1.0) * HOMEFRONT_OUTER_SLOT_X_STEP_M,
        0.0,
        HOMEFRONT_OUTER_SITE_Z_M,
    ]
}

/// DERIVED (`RT-41`): Computes deterministic non-overlapping pocket landing coordinates from
/// 0-based pilot entry order (`entry_index`) instead of `char_id % 7`.
fn homefront_pocket_landing_position(pocket_pos: DVec3, entry_index: u64) -> DVec3 {
    let ring = entry_index / HOMEFRONT_POCKET_LANDING_RING_SLOTS;
    let slot = entry_index % HOMEFRONT_POCKET_LANDING_RING_SLOTS;
    let radius = HOMEFRONT_POCKET_LANDING_STEP_M * ((ring + 1) as f64);
    let angle = (slot as f64) * std::f64::consts::TAU / (HOMEFRONT_POCKET_LANDING_RING_SLOTS as f64);
    pocket_pos
        + DVec3::new(
            angle.cos() * radius,
            HOMEFRONT_POCKET_LANDING_Y_M,
            angle.sin() * radius,
        )
}

/// Centralized Abyssal Artifact Recovery warp bubble ID helper (`RT-39`/`R15`).
///
/// Track 2 schema follow-up: persist a counter-allocated `warp_bubble_ball_id: i64` field on
/// `HomefrontProgressRecord::AbyssalArtifactRecovery` in `crates/eve-db/src/service_domains/pve_sites.rs`.
pub(super) fn aar_warp_bubble_id(instance_id: i64) -> i64 {
    1_897_800_000 + instance_id.saturating_mul(100) + 9
}

/// Resolves an optional blueprint type ID, logging a warning whenever a derived fallback constant
/// must be substituted (`RT-40`).
pub(super) fn resolve_homefront_type_id_or_fallback(
    configured: Option<TypeId>,
    fallback: TypeId,
    role: &'static str,
    instance_id: i64,
    dungeon_id: u32,
) -> TypeId {
    match configured {
        Some(tid) if tid > 0 => tid,
        _ => {
            tracing::warn!(
                instance_id,
                dungeon_id,
                role,
                fallback_type_id = fallback,
                "Homefront blueprint omitted type ID; substituting derived fallback constant"
            );
            fallback
        }
    }
}

/// Sanitizes an `f64` to a finite value, replacing `NaN`/`Inf` with `fallback` (`PVE-092`).
pub(super) fn sanitize_finite_f64(val: f64, fallback: f64) -> f64 {
    if val.is_finite() {
        val
    } else if fallback.is_finite() {
        fallback
    } else {
        0.0
    }
}

/// Sanitizes an `f64` to a finite non-negative value (`PVE-092`).
pub(super) fn sanitize_non_negative_f64(val: f64, fallback: f64) -> f64 {
    sanitize_finite_f64(val, fallback).max(0.0)
}

/// Sanitizes an `f64` to a finite value clamped to `[min, max]` (`PVE-092`).
pub(super) fn sanitize_clamped_f64(val: f64, min: f64, max: f64, fallback: f64) -> f64 {
    let lo = sanitize_finite_f64(min, 0.0);
    let hi = sanitize_finite_f64(max, lo).max(lo);
    let fb = sanitize_finite_f64(fallback, lo).clamp(lo, hi);
    if val.is_finite() {
        val.clamp(lo, hi)
    } else {
        fb
    }
}

/// Sanitizes every persisted `f64` field in `HomefrontRuntimeRecord` before snapshot commit so
/// non-finite combat or physics arithmetic can never poison `WorldRepository` (`PVE-092`).
pub(super) fn sanitize_homefront_runtime_record_floats(rec: &mut HomefrontRuntimeRecord) {
    for coord in &mut rec.site_position {
        *coord = sanitize_finite_f64(*coord, 0.0);
    }
    for coord in &mut rec.pocket_position {
        *coord = sanitize_finite_f64(*coord, 0.0);
    }
    rec.elapsed_sim_secs = sanitize_non_negative_f64(rec.elapsed_sim_secs, 0.0);
    if let Some(prev) = rec.last_sim_elapsed_secs {
        if !prev.is_finite() || prev < 0.0 {
            rec.last_sim_elapsed_secs = None;
        }
    }
    for dmg in &mut rec.blueprint.damage_profile {
        *dmg = sanitize_clamped_f64(*dmg, 0.0, 1.0, 0.25);
    }
    for contrib in rec.contributions.values_mut() {
        contrib.damage_dealt = sanitize_non_negative_f64(contrib.damage_dealt, 0.0);
        contrib.repair_hp = sanitize_non_negative_f64(contrib.repair_hp, 0.0);
        contrib.cap_transferred = sanitize_non_negative_f64(contrib.cap_transferred, 0.0);
    }
    match &mut rec.progress {
        HomefrontProgressRecord::EmergencyAid {
            protectee_hp,
            protectee_max_hp,
            ..
        } => {
            *protectee_max_hp = sanitize_non_negative_f64(*protectee_max_hp, 120_000.0).max(1.0);
            *protectee_hp = sanitize_clamped_f64(*protectee_hp, 0.0, *protectee_max_hp, 0.0);
        }
        HomefrontProgressRecord::DreadAssault {
            capacitor_gj,
            capacitor_target_gj,
            enemy_base_hp,
            enemy_base_max_hp,
            ..
        } => {
            *capacitor_target_gj =
                sanitize_non_negative_f64(*capacitor_target_gj, 30_000.0).max(1.0);
            *capacitor_gj = sanitize_clamped_f64(*capacitor_gj, 0.0, *capacitor_target_gj, 0.0);
            *enemy_base_max_hp =
                sanitize_non_negative_f64(*enemy_base_max_hp, 600_000.0).max(1.0);
            *enemy_base_hp = sanitize_clamped_f64(*enemy_base_hp, 0.0, *enemy_base_max_hp, 0.0);
        }
        HomefrontProgressRecord::SuspiciousSignal {
            relay_hp,
            relay_max_hp,
            ..
        } => {
            *relay_max_hp = sanitize_non_negative_f64(*relay_max_hp, 350_000.0).max(1.0);
            *relay_hp = sanitize_clamped_f64(*relay_hp, 0.0, *relay_max_hp, 0.0);
        }
        HomefrontProgressRecord::StabilizeRift { arrays_cap_pct, .. } => {
            for pct in arrays_cap_pct.iter_mut() {
                *pct = sanitize_clamped_f64(*pct, 0.0, 1.0, 1.0);
            }
        }
        _ => {}
    }
}

/// Returns `true` when `ball_id` is currently warp-scrambled/tackled in `view`, checking the
/// scrambled ball set, live `CombatState`, warp disruption bubbles, and active scram/disruptor
/// module cycles (`RT-23`).
pub(super) fn is_ball_tackled_in_view(view: &SystemView, ball_id: i64) -> bool {
    view.is_ball_scrambled(ball_id)
        || view
            .combat_states
            .get(&ball_id)
            .is_some_and(CombatState::is_warp_scrambled)
        || view.warp_disrupted_balls.contains(&ball_id)
        || view
            .active_module_cycles
            .iter()
            .any(|c| c.target_id == Some(ball_id) && c.warp_scramble_points > 0)
}

/// Live sanitized ballpark readings for Homefront entities (`RT-38`, `PVE-092`).
#[derive(Debug, Default, Clone)]
pub(super) struct LiveHomefrontBallparkSample {
    pub protectee_hp: Option<f64>,
    pub dread_cap: Option<f64>,
    pub rift_caps: Option<[f64; 5]>,
}

/// Reads finite, clamped HP/capacitor state directly from `view.combat_states` so ticks, live
/// events, and status reads share one authoritative live ballpark projection (`RT-38`, `PVE-092`).
pub(super) fn sample_live_homefront_ballpark_state(
    view: &SystemView,
    rec: &HomefrontRuntimeRecord,
) -> LiveHomefrontBallparkSample {
    let mut sample = LiveHomefrontBallparkSample::default();
    match &rec.progress {
        HomefrontProgressRecord::EmergencyAid {
            protectee_ball_id,
            protectee_hp,
            protectee_max_hp,
            ..
        } => {
            if let Some(cs) = view.combat_states.get(protectee_ball_id) {
                let max_hp = sanitize_non_negative_f64(*protectee_max_hp, 120_000.0).max(1.0);
                let total = cs.shield_hp + cs.armor_hp + cs.structure_hp;
                sample.protectee_hp = Some(sanitize_clamped_f64(total, 0.0, max_hp, *protectee_hp));
            }
        }
        HomefrontProgressRecord::DreadAssault {
            dread_ball_id,
            capacitor_gj,
            capacitor_target_gj,
            ..
        } => {
            if let Some(cs) = view.combat_states.get(dread_ball_id) {
                let target = sanitize_non_negative_f64(*capacitor_target_gj, 30_000.0).max(1.0);
                sample.dread_cap =
                    Some(sanitize_clamped_f64(cs.capacitor, 0.0, target, *capacitor_gj));
            }
        }
        HomefrontProgressRecord::StabilizeRift {
            array_ball_ids,
            arrays_cap_pct,
            ..
        } => {
            let mut caps = *arrays_cap_pct;
            for pct in &mut caps {
                *pct = sanitize_clamped_f64(*pct, 0.0, 1.0, 1.0);
            }
            let mut any_ball = false;
            for (i, aid) in array_ball_ids.iter().enumerate().take(5) {
                if let Some(cs) = view.combat_states.get(aid) {
                    caps[i] = if cs.max_capacitor.is_finite() && cs.max_capacitor > 0.0 {
                        sanitize_clamped_f64(cs.capacitor / cs.max_capacitor, 0.0, 1.0, caps[i])
                    } else {
                        1.0
                    };
                    any_ball = true;
                }
            }
            if any_ball {
                sample.rift_caps = Some(caps);
            }
        }
        _ => {}
    }
    sample
}

/// DERIVED (`RT-29`): Homefront payout eligibility rule enforced consistently across final
/// settlement (`settle_homefront_completion_atomic_db`) and per-wave AAR payouts
/// (`pay_aar_wave_in_tx`):
/// 1. The pilot must exist in `snap.characters` (unknown character IDs are never treated as
///    present or eligible).
/// 2. The pilot must have entered this site through its acceleration gate
///    (`rec.entered_pilots.contains_key(&char_id)`).
/// 3. The pilot must currently be in space in the site's solar system (`solar_system_id ==
///    rec.solar_system_id && station_id.is_none() && structure_id.is_none()`): pilots who dock
///    or leave the system before payout settlement forfeit their share.
fn is_contributor_eligible_for_payout_in_snap(
    snap: &WorldStateSnapshot,
    rec: &HomefrontRuntimeRecord,
    char_id: i64,
) -> bool {
    rec.entered_pilots.contains_key(&char_id)
        && snap.characters.get(&char_id).is_some_and(|ch| {
            ch.solar_system_id == rec.solar_system_id
                && ch.station_id.is_none()
                && ch.structure_id.is_none()
        })
}

/// Collects every non-escort ball ID explicitly stored on `rec` and `rec.progress` (`R15`/`RT-39`).
fn known_non_escort_ball_ids_of(rec: &HomefrontRuntimeRecord) -> HashSet<i64> {
    let mut ids = HashSet::new();
    ids.insert(rec.outer_beacon_ball_id);
    ids.insert(rec.outer_gate_ball_id);
    ids.insert(rec.dispatch_boss_ball_id);
    match &rec.progress {
        HomefrontProgressRecord::Raid {
            active_hauler_ball_id,
            freighter_ball_id,
            delivery_depot_ball_id,
            dropped_crate_ball_ids,
            ..
        } => {
            if let Some(hid) = *active_hauler_ball_id {
                ids.insert(hid);
            }
            ids.insert(*freighter_ball_id);
            ids.insert(*delivery_depot_ball_id);
            ids.extend(dropped_crate_ball_ids.iter().copied());
        }
        HomefrontProgressRecord::EmergencyAid {
            protectee_ball_id, ..
        } => {
            ids.insert(*protectee_ball_id);
        }
        HomefrontProgressRecord::MetaliminalMeteoroid {
            meteoroid_ball_id, ..
        } => {
            ids.insert(*meteoroid_ball_id);
        }
        HomefrontProgressRecord::DreadAssault {
            dread_ball_id,
            base_ball_id,
            ..
        } => {
            ids.insert(*dread_ball_id);
            ids.insert(*base_ball_id);
        }
        HomefrontProgressRecord::AbyssalArtifactRecovery {
            rock_ball_ids,
            wave_hostile_ball_ids,
            basileus_ball_id,
            cache_ball_id,
            ..
        } => {
            ids.extend(rock_ball_ids.iter().copied());
            ids.extend(wave_hostile_ball_ids.iter().copied());
            if let Some(bid) = *basileus_ball_id {
                ids.insert(bid);
            }
            if let Some(cid) = *cache_ball_id {
                ids.insert(cid);
            }
        }
        HomefrontProgressRecord::SuspiciousSignal {
            relay_ball_id,
            array_ball_ids,
            ..
        } => {
            ids.insert(*relay_ball_id);
            ids.extend(array_ball_ids.iter().copied());
        }
        HomefrontProgressRecord::SalvageResearch {
            werpost_ball_id,
            wreck_ball_ids,
            ..
        } => {
            ids.insert(*werpost_ball_id);
            ids.extend(wreck_ball_ids.iter().copied());
        }
        HomefrontProgressRecord::StabilizeRift { array_ball_ids, .. } => {
            ids.extend(array_ball_ids.iter().copied());
        }
        HomefrontProgressRecord::TrafficStop {
            station_ball_id,
            active_hauler_ball_ids,
            smuggler_ball_ids,
            civilian_ball_ids,
            ..
        } => {
            ids.insert(*station_ball_id);
            ids.extend(active_hauler_ball_ids.iter().copied());
            ids.extend(smuggler_ball_ids.iter().copied());
            ids.extend(civilian_ball_ids.iter().copied());
        }
    }
    ids
}

/// Returns the surviving counter-allocated pocket escort ball IDs recorded in `rec.spawned_ball_ids`
/// without relying on `base_obj + 20 + idx` formulas (`R15`/`RT-39`).
pub(super) fn pocket_escort_ball_ids_of(
    rec: &HomefrontRuntimeRecord,
    snap_opt: Option<&WorldStateSnapshot>,
    view_opt: Option<&SystemView>,
) -> Vec<i64> {
    if matches!(
        rec.progress,
        HomefrontProgressRecord::AbyssalArtifactRecovery { .. }
    ) {
        // Wave 1+ AAR escorts are tracked explicitly in `wave_hostile_ball_ids`, whereas dropped
        // cache wrecks in `spawned_ball_ids` are not escorts and must never respawn as NPCs.
        return Vec::new();
    }
    let max_escorts = rec.blueprint.escort_wave_type_ids.len();
    if max_escorts == 0 {
        return Vec::new();
    }
    let known = known_non_escort_ball_ids_of(rec);
    rec.spawned_ball_ids
        .iter()
        .copied()
        .filter(|id| {
            !known.contains(id)
                && snap_opt.is_none_or(|snap| {
                    !snap.items.contains_key(id) && !snap.asteroids.contains_key(id)
                })
                && view_opt.is_none_or(|view| {
                    view.balls.get(id).is_none_or(|b| {
                        b.type_id != HOMEFRONT_AAR_CACHE_WRECK_TYPE_ID
                            && b.type_id != HOMEFRONT_SALVAGE_WRECK_TYPE_ID
                            && b.type_id != HOMEFRONT_AAR_MUTANITE_TYPE_ID
                            && b.type_id != HOMEFRONT_CARGO_CONTAINER_TYPE_ID
                    })
                })
        })
        .take(max_escorts)
        .collect()
}

/// Archetype-specific multi-role progression state for an active Homefront site instance.
#[derive(Debug, Clone, PartialEq)]
pub enum HomefrontArchetypeProgress {
    Raid {
        haulers_spawned: u8,
        haulers_destroyed: u8,
        haulers_escaped: u8,
        active_hauler_ball_id: Option<i64>,
        active_hauler_tackled: bool,
        cargo_dropped: u8,
        cargo_delivered: u8,
        required_deliveries: u8,
    },
    EmergencyAid {
        protectee_ball_id: i64,
        protectee_hp: f64,
        protectee_max_hp: f64,
        survival_elapsed_secs: u64,
        required_survival_secs: u64,
        waves_repelled: u8,
    },
    MetaliminalMeteoroid {
        meteoroid_ball_id: i64,
        mutanite_type_id: TypeId,
        remaining_units: u32,
        total_units: u32,
        total_residue_units: u32,
        ore_mined_by_fleet: u32,
    },
    DreadAssault {
        dread_ball_id: i64,
        base_ball_id: i64,
        capacitor_gj: f64,
        capacitor_target_gj: f64,
        siege_cycles_completed: u8,
        target_siege_cycles: u8,
        in_siege_mode: bool,
        siege_remaining_secs: u64,
        enemy_base_hp: f64,
        enemy_base_max_hp: f64,
    },
    AbyssalArtifactRecovery {
        current_wave: u8,
        total_waves: u8,
        mutanite_units_remaining: u32,
        wave_hostiles_remaining: u8,
        warp_bubble_active: bool,
        caches_recovered: u32,
        waves_paid: u8,
        extraction_window_secs: u64,
    },
    SuspiciousSignal {
        relay_ball_id: i64,
        array_ball_ids: Vec<i64>,
        arrays_hacked: [bool; 3],
        vulnerability_window_secs: u64,
        relay_hp: f64,
        relay_max_hp: f64,
    },
    SalvageResearch {
        wrecks_salvaged: u8,
        total_wrecks: u8,
        werpost_activated: bool,
    },
    StabilizeRift {
        arrays_cap_pct: [f64; 5],
        held_low_secs: u64,
        required_hold_secs: u64,
    },
    TrafficStop {
        survival_elapsed_secs: u64,
        required_survival_secs: u64,
        smugglers_destroyed: u8,
        required_smugglers: u8,
        smugglers_escaped: u8,
        civilians_harmed: u8,
    },
}

/// Live runtime state projection for an active Homefront Operation instance.
#[derive(Debug, Clone)]
pub struct HomefrontRuntimeState {
    pub blueprint: HomefrontOperationBlueprint,
    pub solar_system_id: SolarSystemId,
    pub instance_id: i64,
    pub site_position: DVec3,
    pub pocket_position: DVec3,
    pub beacon_ball_id: i64,
    pub outer_gate_ball_id: i64,
    pub dispatch_boss_ball_id: i64,
    pub started: bool,
    pub pocket_spawned: bool,
    pub started_at_sec: u64,
    pub expires_at_sec: u64,
    pub completed: bool,
    pub failed: bool,
    pub failure_reason: Option<String>,
    pub spawned_ball_ids: Vec<i64>,
    pub entered_pilots: HashMap<i64, HomefrontShipEligibility>,
    pub contributions: BTreeMap<i64, HomefrontParticipantContribution>,
    pub progress: HomefrontArchetypeProgress,
}

impl HomefrontRuntimeState {
    pub fn is_objective_complete(&self) -> bool {
        if self.failed {
            return false;
        }
        match &self.progress {
            HomefrontArchetypeProgress::Raid {
                cargo_delivered,
                required_deliveries,
                ..
            } => *cargo_delivered >= *required_deliveries,
            HomefrontArchetypeProgress::EmergencyAid {
                protectee_hp,
                survival_elapsed_secs,
                required_survival_secs,
                ..
            } => *protectee_hp > 0.0 && *survival_elapsed_secs >= *required_survival_secs,
            HomefrontArchetypeProgress::MetaliminalMeteoroid {
                remaining_units, ..
            } => *remaining_units == 0,
            HomefrontArchetypeProgress::DreadAssault {
                siege_cycles_completed,
                target_siege_cycles,
                enemy_base_hp,
                ..
            } => *siege_cycles_completed >= *target_siege_cycles && *enemy_base_hp <= 0.0,
            HomefrontArchetypeProgress::AbyssalArtifactRecovery {
                current_wave,
                total_waves,
                mutanite_units_remaining,
                warp_bubble_active,
                ..
            } => {
                *current_wave >= *total_waves
                    && *mutanite_units_remaining == 0
                    && !*warp_bubble_active
            }
            HomefrontArchetypeProgress::SuspiciousSignal { relay_hp, .. } => *relay_hp <= 0.0,
            HomefrontArchetypeProgress::SalvageResearch {
                wrecks_salvaged,
                total_wrecks,
                ..
            } => *wrecks_salvaged >= *total_wrecks,
            HomefrontArchetypeProgress::StabilizeRift {
                held_low_secs,
                required_hold_secs,
                ..
            } => *held_low_secs >= *required_hold_secs,
            HomefrontArchetypeProgress::TrafficStop {
                survival_elapsed_secs,
                required_survival_secs,
                smugglers_destroyed,
                required_smugglers,
                smugglers_escaped,
                civilians_harmed,
            } => {
                let req_secs = (*required_survival_secs).max(HOMEFRONT_TRAFFIC_TIMER_SECS);
                *survival_elapsed_secs >= req_secs
                    && *smugglers_destroyed >= *required_smugglers
                    && *smugglers_escaped < 5
                    && *civilians_harmed <= 2
            }
        }
    }
}

fn hf_err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError {
        code: code.into(),
        message: message.into(),
        client_error: None,
    }
}

/// Updates `is_tethered` on a Suspicious Signal relay via the `SystemHandle` actor API.
pub(super) fn set_homefront_relay_tethered(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    relay_id: i64,
    tethered: bool,
) {
    if let Some(sys_h) = ctx.systems.get_handle(sys_id) {
        let _ = sys_h.try_update_combat_state(relay_id, move |cs| {
            cs.is_tethered = tethered;
        });
    }
}

pub(super) fn spawn_aar_basileus_in_space(
    ctx: &ServerContext,
    sys_h: &SystemHandle,
    sys_id: SolarSystemId,
    bid: i64,
    pocket_pos: DVec3,
) {
    spawn_ball_sync_with_claim(
        ctx,
        sys_h,
        sys_id,
        Ball {
            id: bid,
            type_id: HOMEFRONT_AAR_BASILEUS_TYPE_ID,
            position: pocket_pos + DVec3::new(0.0, 2_000.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 380.0,
            inertia: 0.4,
            mass: 20_000_000.0,
            radius: 260.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
        ctx.build_type_combat_state(HOMEFRONT_AAR_BASILEUS_TYPE_ID),
    );
    register_homefront_npc_entity(
        ctx,
        sys_id,
        bid,
        HOMEFRONT_AAR_BASILEUS_TYPE_ID,
        500_026,
        "HomefrontHostile",
        pocket_pos,
        [0.25, 0.25, 0.25, 0.25],
        650.0,
        12_000.0,
        40_000.0,
    );
}

pub(super) fn spawn_aar_cache_in_space(
    ctx: &ServerContext,
    sys_h: &SystemHandle,
    sys_id: SolarSystemId,
    cid: i64,
    pocket_pos: DVec3,
) {
    spawn_ball_sync_with_claim(
        ctx,
        sys_h,
        sys_id,
        Ball {
            id: cid,
            type_id: HOMEFRONT_AAR_CACHE_TYPE_ID,
            position: pocket_pos + DVec3::new(2_500.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 500_000.0,
            radius: 150.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
        CombatState {
            shield_hp: 15_000.0,
            max_shield_hp: 15_000.0,
            armor_hp: 15_000.0,
            max_armor_hp: 15_000.0,
            structure_hp: 15_000.0,
            max_structure_hp: 15_000.0,
            ..CombatState::default()
        },
    );
}

/// Applies direct shield/armor/structure damage to a Homefront space entity via `SystemHandle`
/// and removes its ball if structure HP reaches zero.
pub(super) fn apply_homefront_direct_damage_in_space(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    target_id: i64,
    dmg: f64,
) -> bool {
    let Some(sys_h) = ctx.systems.get_handle(sys_id) else {
        return false;
    };
    let Some(dead) = sys_h.try_apply_direct_combat_damage(target_id, dmg) else {
        return false;
    };
    if dead {
        sys_h.try_remove_destroyed_ball(target_id);
    }
    dead
}

fn validate_finite_non_negative(name: &str, val: f64) -> Result<(), BridgeRpcError> {
    if !val.is_finite() || val < 0.0 {
        return Err(hf_err(
            "InvalidArgument",
            format!("{name} must be a finite non-negative number"),
        ));
    }
    Ok(())
}

fn validate_finite_unit_fraction(name: &str, val: f64) -> Result<(), BridgeRpcError> {
    if !val.is_finite() || val < 0.0 || val > 1.0 {
        return Err(hf_err(
            "InvalidArgument",
            format!("{name} must be a finite fraction in [0.0, 1.0]"),
        ));
    }
    Ok(())
}

fn arch_to_kind(arch: HomefrontArchetype) -> HomefrontArchetypeKind {
    match arch {
        HomefrontArchetype::Raid => HomefrontArchetypeKind::Raid,
        HomefrontArchetype::EmergencyAid => HomefrontArchetypeKind::EmergencyAid,
        HomefrontArchetype::MetaliminalMeteoroid => HomefrontArchetypeKind::MetaliminalMeteoroid,
        HomefrontArchetype::DreadAssault => HomefrontArchetypeKind::DreadAssault,
        HomefrontArchetype::AbyssalArtifactRecovery => {
            HomefrontArchetypeKind::AbyssalArtifactRecovery
        }
        HomefrontArchetype::SuspiciousSignal => HomefrontArchetypeKind::SuspiciousSignal,
        HomefrontArchetype::SalvageResearch => HomefrontArchetypeKind::SalvageResearch,
        HomefrontArchetype::StabilizeRift => HomefrontArchetypeKind::StabilizeRift,
        HomefrontArchetype::TrafficStop => HomefrontArchetypeKind::TrafficStop,
    }
}

fn kind_to_arch(kind: HomefrontArchetypeKind) -> HomefrontArchetype {
    match kind {
        HomefrontArchetypeKind::Raid => HomefrontArchetype::Raid,
        HomefrontArchetypeKind::EmergencyAid => HomefrontArchetype::EmergencyAid,
        HomefrontArchetypeKind::MetaliminalMeteoroid => HomefrontArchetype::MetaliminalMeteoroid,
        HomefrontArchetypeKind::DreadAssault => HomefrontArchetype::DreadAssault,
        HomefrontArchetypeKind::AbyssalArtifactRecovery => {
            HomefrontArchetype::AbyssalArtifactRecovery
        }
        HomefrontArchetypeKind::SuspiciousSignal => HomefrontArchetype::SuspiciousSignal,
        HomefrontArchetypeKind::SalvageResearch => HomefrontArchetype::SalvageResearch,
        HomefrontArchetypeKind::StabilizeRift => HomefrontArchetype::StabilizeRift,
        HomefrontArchetypeKind::TrafficStop => HomefrontArchetype::TrafficStop,
    }
}

fn role_to_kind(role: HomefrontRole) -> HomefrontRoleKind {
    match role {
        HomefrontRole::Dps => HomefrontRoleKind::Dps,
        HomefrontRole::Logistics => HomefrontRoleKind::Logistics,
        HomefrontRole::Hauler => HomefrontRoleKind::Hauler,
        HomefrontRole::Miner => HomefrontRoleKind::Miner,
        HomefrontRole::Hacker => HomefrontRoleKind::Hacker,
        HomefrontRole::CapBattery => HomefrontRoleKind::CapBattery,
        HomefrontRole::Tackler => HomefrontRoleKind::Tackler,
        HomefrontRole::Neutralizer => HomefrontRoleKind::Neutralizer,
        HomefrontRole::Salvager => HomefrontRoleKind::Salvager,
        HomefrontRole::CargoScanner => HomefrontRoleKind::CargoScanner,
    }
}

fn kind_to_role(kind: HomefrontRoleKind) -> HomefrontRole {
    match kind {
        HomefrontRoleKind::Dps => HomefrontRole::Dps,
        HomefrontRoleKind::Logistics => HomefrontRole::Logistics,
        HomefrontRoleKind::Hauler => HomefrontRole::Hauler,
        HomefrontRoleKind::Miner => HomefrontRole::Miner,
        HomefrontRoleKind::Hacker => HomefrontRole::Hacker,
        HomefrontRoleKind::CapBattery => HomefrontRole::CapBattery,
        HomefrontRoleKind::Tackler => HomefrontRole::Tackler,
        HomefrontRoleKind::Neutralizer => HomefrontRole::Neutralizer,
        HomefrontRoleKind::Salvager => HomefrontRole::Salvager,
        HomefrontRoleKind::CargoScanner => HomefrontRole::CargoScanner,
    }
}

fn bp_to_record(bp: &HomefrontOperationBlueprint) -> HomefrontBlueprintRecord {
    HomefrontBlueprintRecord {
        dungeon_id: bp.dungeon_id,
        dungeon_name: bp.dungeon_name.clone(),
        archetype: arch_to_kind(bp.archetype),
        difficulty: bp.difficulty,
        sovereign_faction_id: bp.sovereign_faction_id,
        hostile_faction_id: bp.hostile_faction_id,
        grants_combat_standing: bp.grants_combat_standing,
        standings_faction_id: bp.standings_faction_id,
        optimal_fleet_size: bp.optimal_fleet_size,
        max_payout_pilots: bp.max_payout_pilots,
        is_exordium_system: bp.is_exordium_system,
        base_pilot_isk: bp.base_pilot_isk,
        base_pilot_lp: bp.base_pilot_lp,
        abyssal_wave_payouts_isk: bp.abyssal_wave_payouts_isk.clone(),
        time_limit_secs: bp.time_limit_secs,
        total_stages: bp.total_stages,
        required_roles: bp.required_roles.iter().copied().map(role_to_kind).collect(),
        dispatch_commander_type_id: bp.dispatch_commander_type_id,
        objective_structure_type_id: bp.objective_structure_type_id,
        support_entity_type_id: bp.support_entity_type_id,
        loot_commodity_type_id: bp.loot_commodity_type_id,
        escort_wave_type_ids: bp.escort_wave_type_ids.clone(),
        damage_profile: bp.damage_profile,
        ewar_profile: bp.ewar_profile.to_string(),
    }
}

fn static_ewar_profile(label: &str) -> &'static str {
    match label {
        "Energy Neutralizer / Weapon Disruption" => "Energy Neutralizer / Weapon Disruption",
        "ECM" => "ECM",
        "Remote Sensor Dampening" => "Remote Sensor Dampening",
        "Target Painter / ECM" => "Target Painter / ECM",
        "Stasis Webifier / Sensor Dampening" => "Stasis Webifier / Sensor Dampening",
        "Stasis Webifier" => "Stasis Webifier",
        "Target Painter" => "Target Painter",
        "Dreadnought Energy Neutralizer / ECM / Weapon Disruption" => {
            "Dreadnought Energy Neutralizer / ECM / Weapon Disruption"
        }
        "Dreadnought Energy Neutralizer / ECM" => "Dreadnought Energy Neutralizer / ECM",
        "Dreadnought Energy Neutralizer / ECM / Target Painter" => {
            "Dreadnought Energy Neutralizer / ECM / Target Painter"
        }
        "Abyssal Warp Disruption Field / Remote Armor Logistics" => {
            "Abyssal Warp Disruption Field / Remote Armor Logistics"
        }
        "Energy Neutralizer / Cap Transfer" => "Energy Neutralizer / Cap Transfer",
        "Stasis Webifier / Combat Drones" => "Stasis Webifier / Combat Drones",
        _ => "Homefront EWAR",
    }
}

fn record_to_bp(rec: &HomefrontBlueprintRecord) -> HomefrontOperationBlueprint {
    HomefrontOperationBlueprint {
        dungeon_id: rec.dungeon_id,
        dungeon_name: rec.dungeon_name.clone(),
        archetype: kind_to_arch(rec.archetype),
        difficulty: rec.difficulty,
        sovereign_faction_id: rec.sovereign_faction_id,
        hostile_faction_id: rec.hostile_faction_id,
        grants_combat_standing: rec.grants_combat_standing,
        standings_faction_id: rec.standings_faction_id,
        optimal_fleet_size: rec.optimal_fleet_size,
        max_payout_pilots: rec.max_payout_pilots,
        is_exordium_system: rec.is_exordium_system,
        base_pilot_isk: rec.base_pilot_isk,
        base_pilot_lp: rec.base_pilot_lp,
        abyssal_wave_payouts_isk: rec.abyssal_wave_payouts_isk.clone(),
        time_limit_secs: rec.time_limit_secs,
        total_stages: rec.total_stages,
        required_roles: rec.required_roles.iter().copied().map(kind_to_role).collect(),
        dispatch_commander_type_id: rec.dispatch_commander_type_id,
        objective_structure_type_id: rec.objective_structure_type_id,
        support_entity_type_id: rec.support_entity_type_id,
        loot_commodity_type_id: rec.loot_commodity_type_id,
        escort_wave_type_ids: rec.escort_wave_type_ids.clone(),
        damage_profile: rec.damage_profile,
        ewar_profile: static_ewar_profile(&rec.ewar_profile),
    }
}

fn elig_to_record(e: &HomefrontShipEligibility) -> HomefrontShipEligibilityRecord {
    HomefrontShipEligibilityRecord {
        ship_type_id: e.ship_type_id,
        ship_group_id: e.ship_group_id,
        hull_class: e.hull_class.to_string(),
        role_hints: e.role_hints.iter().copied().map(role_to_kind).collect(),
    }
}

fn static_hull_class(label: &str) -> &'static str {
    match label {
        "Frigate" => "Frigate",
        "Mining Frigate" => "Mining Frigate",
        "Destroyer" => "Destroyer",
        "Mining Destroyer" => "Mining Destroyer",
        "Basic T1 Cruiser" => "Basic T1 Cruiser",
        "Tech 1 Cruiser" => "Tech 1 Cruiser",
        "Hauler" => "Hauler",
        "Salvage Hauler" => "Salvage Hauler",
        "Tech 1 Hauler" => "Tech 1 Hauler",
        _ => "AllowedHull",
    }
}

fn record_to_elig(rec: &HomefrontShipEligibilityRecord) -> HomefrontShipEligibility {
    HomefrontShipEligibility {
        ship_type_id: rec.ship_type_id,
        ship_group_id: rec.ship_group_id,
        hull_class: static_hull_class(&rec.hull_class),
        role_hints: rec.role_hints.iter().copied().map(kind_to_role).collect(),
    }
}

fn contrib_to_public(c: &HomefrontContributionRecord) -> HomefrontParticipantContribution {
    HomefrontParticipantContribution {
        character_id: c.character_id,
        entry_sequence: c.entry_sequence,
        damage_dealt: c.damage_dealt,
        repair_hp: c.repair_hp,
        cap_transferred: c.cap_transferred,
        ore_mined_units: c.ore_mined_units,
        cargo_delivered: c.cargo_delivered,
        arrays_hacked: c.arrays_hacked,
        objective_actions: c.objective_actions,
    }
}

fn progress_record_to_public(p: &HomefrontProgressRecord) -> HomefrontArchetypeProgress {
    match p {
        HomefrontProgressRecord::Raid {
            haulers_spawned,
            haulers_destroyed,
            haulers_escaped,
            active_hauler_ball_id,
            active_hauler_tackled,
            cargo_dropped,
            cargo_delivered,
            required_deliveries,
            ..
        } => HomefrontArchetypeProgress::Raid {
            haulers_spawned: *haulers_spawned,
            haulers_destroyed: *haulers_destroyed,
            haulers_escaped: *haulers_escaped,
            active_hauler_ball_id: *active_hauler_ball_id,
            active_hauler_tackled: *active_hauler_tackled,
            cargo_dropped: *cargo_dropped,
            cargo_delivered: *cargo_delivered,
            required_deliveries: *required_deliveries,
        },
        HomefrontProgressRecord::EmergencyAid {
            protectee_ball_id,
            protectee_hp,
            protectee_max_hp,
            survival_elapsed_secs,
            required_survival_secs,
            waves_repelled,
        } => HomefrontArchetypeProgress::EmergencyAid {
            protectee_ball_id: *protectee_ball_id,
            protectee_hp: *protectee_hp,
            protectee_max_hp: *protectee_max_hp,
            survival_elapsed_secs: *survival_elapsed_secs,
            required_survival_secs: *required_survival_secs,
            waves_repelled: *waves_repelled,
        },
        HomefrontProgressRecord::MetaliminalMeteoroid {
            meteoroid_ball_id,
            mutanite_type_id,
            remaining_units,
            total_units,
            total_residue_units,
            ore_mined_by_fleet,
        } => HomefrontArchetypeProgress::MetaliminalMeteoroid {
            meteoroid_ball_id: *meteoroid_ball_id,
            mutanite_type_id: *mutanite_type_id,
            remaining_units: *remaining_units,
            total_units: *total_units,
            total_residue_units: *total_residue_units,
            ore_mined_by_fleet: *ore_mined_by_fleet,
        },
        HomefrontProgressRecord::DreadAssault {
            dread_ball_id,
            base_ball_id,
            capacitor_gj,
            capacitor_target_gj,
            siege_cycles_completed,
            target_siege_cycles,
            in_siege_mode,
            siege_remaining_secs,
            enemy_base_hp,
            enemy_base_max_hp,
        } => HomefrontArchetypeProgress::DreadAssault {
            dread_ball_id: *dread_ball_id,
            base_ball_id: *base_ball_id,
            capacitor_gj: *capacitor_gj,
            capacitor_target_gj: *capacitor_target_gj,
            siege_cycles_completed: *siege_cycles_completed,
            target_siege_cycles: *target_siege_cycles,
            in_siege_mode: *in_siege_mode,
            siege_remaining_secs: *siege_remaining_secs,
            enemy_base_hp: *enemy_base_hp,
            enemy_base_max_hp: *enemy_base_max_hp,
        },
        HomefrontProgressRecord::AbyssalArtifactRecovery {
            current_wave,
            total_waves,
            mutanite_units_remaining,
            wave_hostiles_remaining,
            warp_bubble_active,
            caches_recovered,
            waves_paid,
            extraction_window_secs,
            ..
        } => HomefrontArchetypeProgress::AbyssalArtifactRecovery {
            current_wave: *current_wave,
            total_waves: *total_waves,
            mutanite_units_remaining: *mutanite_units_remaining,
            wave_hostiles_remaining: *wave_hostiles_remaining,
            warp_bubble_active: *warp_bubble_active,
            caches_recovered: *caches_recovered,
            waves_paid: *waves_paid,
            extraction_window_secs: *extraction_window_secs,
        },
        HomefrontProgressRecord::SuspiciousSignal {
            relay_ball_id,
            array_ball_ids,
            arrays_hacked,
            vulnerability_window_secs,
            relay_hp,
            relay_max_hp,
        } => HomefrontArchetypeProgress::SuspiciousSignal {
            relay_ball_id: *relay_ball_id,
            array_ball_ids: array_ball_ids.clone(),
            arrays_hacked: *arrays_hacked,
            vulnerability_window_secs: *vulnerability_window_secs,
            relay_hp: *relay_hp,
            relay_max_hp: *relay_max_hp,
        },
        HomefrontProgressRecord::SalvageResearch {
            wrecks_salvaged,
            total_wrecks,
            werpost_activated,
            ..
        } => HomefrontArchetypeProgress::SalvageResearch {
            wrecks_salvaged: *wrecks_salvaged,
            total_wrecks: *total_wrecks,
            werpost_activated: *werpost_activated,
        },
        HomefrontProgressRecord::StabilizeRift {
            arrays_cap_pct,
            held_low_secs,
            required_hold_secs,
            ..
        } => HomefrontArchetypeProgress::StabilizeRift {
            arrays_cap_pct: *arrays_cap_pct,
            held_low_secs: *held_low_secs,
            required_hold_secs: *required_hold_secs,
        },
        HomefrontProgressRecord::TrafficStop {
            survival_elapsed_secs,
            required_survival_secs,
            smugglers_destroyed,
            required_smugglers,
            smugglers_escaped,
            civilians_harmed,
            ..
        } => HomefrontArchetypeProgress::TrafficStop {
            survival_elapsed_secs: *survival_elapsed_secs,
            required_survival_secs: *required_survival_secs,
            smugglers_destroyed: *smugglers_destroyed,
            required_smugglers: *required_smugglers,
            smugglers_escaped: *smugglers_escaped,
            civilians_harmed: *civilians_harmed,
        },
    }
}

fn record_to_runtime_state(rec: &HomefrontRuntimeRecord) -> HomefrontRuntimeState {
    HomefrontRuntimeState {
        blueprint: record_to_bp(&rec.blueprint),
        solar_system_id: rec.solar_system_id,
        instance_id: rec.instance_id,
        site_position: DVec3::from_array(rec.site_position),
        pocket_position: DVec3::from_array(rec.pocket_position),
        beacon_ball_id: rec.outer_beacon_ball_id,
        outer_gate_ball_id: rec.outer_gate_ball_id,
        dispatch_boss_ball_id: rec.dispatch_boss_ball_id,
        started: rec.started,
        pocket_spawned: rec.pocket_spawned,
        started_at_sec: rec.started_at_sec,
        expires_at_sec: rec.expires_at_sec,
        completed: rec.completed,
        failed: rec.failed,
        failure_reason: rec.failure_reason.clone(),
        spawned_ball_ids: rec.spawned_ball_ids.clone(),
        entered_pilots: rec
            .entered_pilots
            .iter()
            .map(|(&cid, e)| (cid, record_to_elig(e)))
            .collect(),
        contributions: rec
            .contributions
            .iter()
            .map(|(&cid, c)| (cid, contrib_to_public(c)))
            .collect(),
        progress: progress_record_to_public(&rec.progress),
    }
}

pub(super) fn runtime_record_objective_complete(rec: &HomefrontRuntimeRecord) -> bool {
    record_to_runtime_state(rec).is_objective_complete()
}

fn initial_progress_record(
    bp: &HomefrontOperationBlueprint,
    instance_id: i64,
    alloc_id: &mut impl FnMut() -> i64,
) -> HomefrontProgressRecord {
    match bp.archetype {
        HomefrontArchetype::Raid => HomefrontProgressRecord::Raid {
            haulers_spawned: 1,
            haulers_destroyed: 0,
            haulers_escaped: 0,
            // Allocate every Homefront entity ball ID monotonically from `snap.next_entity_id`
            // so site entities never collide with sibling site strides (`R15`/`RT-39`).
            active_hauler_ball_id: Some(alloc_id()),
            active_hauler_tackled: false,
            active_hauler_escape_at_sec: 0,
            freighter_ball_id: alloc_id(),
            delivery_depot_ball_id: alloc_id(),
            dropped_crate_ball_ids: Vec::new(),
            dropped_crate_item_ids: Vec::new(),
            cargo_dropped: 0,
            cargo_delivered: 0,
            required_deliveries: 4,
        },
        HomefrontArchetype::EmergencyAid => HomefrontProgressRecord::EmergencyAid {
            protectee_ball_id: alloc_id(),
            protectee_hp: 120_000.0,
            protectee_max_hp: 120_000.0,
            survival_elapsed_secs: 0,
            required_survival_secs: 600,
            waves_repelled: 0,
        },
        HomefrontArchetype::MetaliminalMeteoroid => {
            HomefrontProgressRecord::MetaliminalMeteoroid {
                meteoroid_ball_id: alloc_id(),
                mutanite_type_id: resolve_homefront_type_id_or_fallback(
                    bp.loot_commodity_type_id,
                    HOMEFRONT_FALLBACK_MUTANITE_TYPE_ID,
                    "metaliminal_mutanite",
                    instance_id,
                    bp.dungeon_id,
                ),
                remaining_units: 5_000,
                total_units: 5_000,
                total_residue_units: 0,
                ore_mined_by_fleet: 0,
            }
        }
        HomefrontArchetype::DreadAssault => HomefrontProgressRecord::DreadAssault {
            dread_ball_id: alloc_id(),
            base_ball_id: alloc_id(),
            capacitor_gj: 0.0,
            capacitor_target_gj: 30_000.0,
            siege_cycles_completed: 0,
            target_siege_cycles: 3,
            in_siege_mode: false,
            siege_remaining_secs: 0,
            enemy_base_hp: 600_000.0,
            enemy_base_max_hp: 600_000.0,
        },
        HomefrontArchetype::AbyssalArtifactRecovery => {
            let rock_ball_ids: Vec<i64> =
                (0..HOMEFRONT_AAR_ROCKS_PER_WAVE).map(|_| alloc_id()).collect();
            HomefrontProgressRecord::AbyssalArtifactRecovery {
                current_wave: 1,
                total_waves: 9,
                rock_ball_ids,
                wave_hostile_ball_ids: Vec::new(),
                weather_kind: ((instance_id.unsigned_abs() % 5) as u8),
                setup_remaining_secs: 90,
                wave_time_remaining_secs: 180,
                evacuation_active: false,
                basileus_spawned: false,
                basileus_ball_id: None,
                cache_ball_id: None,
                mutanite_units_remaining: (HOMEFRONT_AAR_ROCKS_PER_WAVE as u32)
                    * HOMEFRONT_AAR_UNITS_PER_ROCK,
                wave_hostiles_remaining: 4,
                warp_bubble_active: true,
                caches_recovered: 0,
                waves_paid: 0,
                waves_paid_mask: 0,
                extraction_window_secs: 0,
            }
        }
        HomefrontArchetype::SuspiciousSignal => HomefrontProgressRecord::SuspiciousSignal {
            relay_ball_id: alloc_id(),
            array_ball_ids: (0..3).map(|_| alloc_id()).collect(),
            arrays_hacked: [false; 3],
            vulnerability_window_secs: 0,
            relay_hp: 350_000.0,
            relay_max_hp: 350_000.0,
        },
        HomefrontArchetype::SalvageResearch => HomefrontProgressRecord::SalvageResearch {
            werpost_ball_id: alloc_id(),
            wreck_ball_ids: (0..30).map(|_| alloc_id()).collect(),
            wrecks_salvaged: 0,
            total_wrecks: 30,
            werpost_activated: false,
        },
        HomefrontArchetype::StabilizeRift => HomefrontProgressRecord::StabilizeRift {
            array_ball_ids: (0..5).map(|_| alloc_id()).collect(),
            arrays_cap_pct: [1.0; 5],
            held_low_secs: 0,
            required_hold_secs: 60,
        },
        HomefrontArchetype::TrafficStop => HomefrontProgressRecord::TrafficStop {
            station_ball_id: alloc_id(),
            active_hauler_ball_ids: Vec::new(),
            smuggler_ball_ids: Vec::new(),
            civilian_ball_ids: Vec::new(),
            scanned_hauler_ball_ids: Vec::new(),
            survival_elapsed_secs: 0,
            required_survival_secs: HOMEFRONT_TRAFFIC_TIMER_SECS,
            smugglers_destroyed: 0,
            required_smugglers: 6,
            smugglers_escaped: 0,
            civilians_harmed: 0,
        },
    }
}

pub(crate) fn build_runtime_record_in_snap(
    snap: &mut WorldStateSnapshot,
    sde: &SdeRegistry,
    site: &HomefrontSiteRecord,
    slot_idx: usize,
) -> HomefrontRuntimeRecord {
    let difficulty = sde
        .dungeons
        .get(&site.dungeon_id)
        .and_then(|d| d.difficulty)
        .unwrap_or(2);
    let bp = resolve_homefront_archetype_blueprint(
        sde,
        site.dungeon_id,
        &site.dungeon_name,
        site.solar_system_id,
        difficulty,
    );
    let site_pos = homefront_outer_site_position(slot_idx);
    let pocket_pos = [site_pos[0], site_pos[1], site_pos[2] + HOMEFRONT_POCKET_Z_OFFSET_M];
    let mut alloc_id = || {
        snap.next_entity_id += 1;
        snap.next_entity_id
    };
    let outer_beacon_ball_id = alloc_id();
    let outer_gate_ball_id = alloc_id();
    let dispatch_boss_ball_id = alloc_id();
    // Keep any already-inserted HomefrontSiteRecord synchronized across all callers (including
    // `reseed_homefront_sites_for_system_in_snap`), preserving `site_rec.boss_npc_ball_id == rt_rec.dispatch_boss_ball_id`.
    if let Some(list) = snap
        .pve_special_sites
        .homefront_sites
        .get_mut(&site.solar_system_id)
    {
        if let Some(srec) = list.iter_mut().find(|s| s.instance_id == site.instance_id) {
            srec.boss_npc_ball_id = dispatch_boss_ball_id;
        }
    }
    let progress = initial_progress_record(&bp, site.instance_id, &mut alloc_id);
    let mut rec = HomefrontRuntimeRecord {
        blueprint: bp_to_record(&bp),
        solar_system_id: site.solar_system_id,
        instance_id: site.instance_id,
        site_position: site_pos,
        pocket_position: pocket_pos,
        outer_beacon_ball_id,
        outer_gate_ball_id,
        dispatch_boss_ball_id,
        started: false,
        pocket_spawned: false,
        started_at_sec: 0,
        expires_at_sec: 0,
        last_tick_sec: 0,
        completed: site.completed,
        failed: false,
        failure_reason: None,
        next_entry_sequence: 0,
        spawned_ball_ids: Vec::new(),
        entered_pilots: BTreeMap::new(),
        contributions: BTreeMap::new(),
        progress,
        elapsed_sim_secs: 0.0,
        last_sim_elapsed_secs: None,
        sim_clock_initialized: true,
        despawn_at_sec: 0,
        pocket_spawn_in_flight: false,
    };
    sanitize_homefront_runtime_record_floats(&mut rec);
    rec
}

/// Allocates a collision-free monotonic Homefront `instance_id` from `snap.dungeon_runtime.next_instance_id`.
pub(crate) fn allocate_next_homefront_instance_id_in_snap(
    snap: &mut WorldStateSnapshot,
) -> i64 {
    if snap.dungeon_runtime.next_instance_id < 950_001 {
        snap.dungeon_runtime.next_instance_id = 950_001;
    }
    loop {
        let cand = snap.dungeon_runtime.next_instance_id;
        snap.dungeon_runtime.next_instance_id = cand.saturating_add(1);
        let used_rt = snap.dungeon_runtime.homefront_runtimes.contains_key(&cand);
        let used_site = snap
            .pve_special_sites
            .homefront_sites
            .values()
            .flatten()
            .any(|s| s.instance_id == cand);
        if !used_rt && !used_site {
            return cand;
        }
    }
}

/// Returns the lowest non-overlapping Homefront outer-site slot index in `sys_id`.
pub(crate) fn next_available_homefront_slot_idx_in_snap(
    snap: &WorldStateSnapshot,
    sys_id: SolarSystemId,
) -> usize {
    let cold_unmaterialized_count = snap
        .pve_special_sites
        .homefront_sites
        .get(&sys_id)
        .map_or(0, |list| {
            list.iter()
                .filter(|s| {
                    !s.completed && !snap.dungeon_runtime.homefront_runtimes.contains_key(&s.instance_id)
                })
                .count()
        });
    let mut slot_idx = 0_usize;
    loop {
        let candidate_x = homefront_outer_site_position(slot_idx)[0];
        let occupied_by_runtime = snap
            .dungeon_runtime
            .homefront_runtimes
            .values()
            .any(|r| {
                r.solar_system_id == sys_id
                    && !r.completed
                    && !r.failed
                    && (r.site_position[0] - candidate_x).abs() < 1.0e6
            });
        let occupied_by_cold = snap
            .pve_special_sites
            .homefront_sites
            .get(&sys_id)
            .and_then(|list| list.get(slot_idx))
            .is_some_and(|s| {
                !s.completed && !snap.dungeon_runtime.homefront_runtimes.contains_key(&s.instance_id)
            });
        if !occupied_by_runtime && !occupied_by_cold && slot_idx >= cold_unmaterialized_count {
            return slot_idx;
        }
        if !occupied_by_runtime && !occupied_by_cold && cold_unmaterialized_count == 0 {
            return slot_idx;
        }
        slot_idx += 1;
    }
}

pub(super) fn mark_homefront_finished_grace_in_snap(rec: &mut HomefrontRuntimeRecord, now: u64) {
    if rec.despawn_at_sec == 0 {
        rec.despawn_at_sec = now.saturating_add(HOMEFRONT_RESEED_GRACE_SECS);
    }
}

pub(super) fn effective_homefront_despawn_at_sec(rec: &HomefrontRuntimeRecord) -> u64 {
    if rec.despawn_at_sec > 0 {
        rec.despawn_at_sec
    } else {
        rec.last_tick_sec
            .max(rec.expires_at_sec)
            .saturating_add(HOMEFRONT_RESEED_GRACE_SECS)
    }
}

pub(super) fn collect_homefront_all_balls_for_despawn(rec: &HomefrontRuntimeRecord) -> Vec<i64> {
    let mut balls = rec.spawned_ball_ids.clone();
    let mut push_unique = |id: i64| {
        if id > 0 && !balls.contains(&id) {
            balls.push(id);
        }
    };
    let mut non_escorts: Vec<i64> = known_non_escort_ball_ids_of(rec).into_iter().collect();
    non_escorts.sort_unstable();
    for id in non_escorts {
        push_unique(id);
    }
    balls
}

pub(super) fn cleanup_homefront_raid_crates_in_snap(
    snap: &mut WorldStateSnapshot,
    instance_id: i64,
) -> Vec<i64> {
    let mut removed_balls = Vec::new();
    let (depot_id, crate_balls, crate_items) = {
        let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&instance_id) else {
            return removed_balls;
        };
        let HomefrontProgressRecord::Raid {
            delivery_depot_ball_id,
            dropped_crate_ball_ids,
            dropped_crate_item_ids,
            ..
        } = &mut rec.progress
        else {
            return removed_balls;
        };
        let c_balls = std::mem::take(dropped_crate_ball_ids);
        let c_items = std::mem::take(dropped_crate_item_ids);
        rec.spawned_ball_ids.retain(|id| !c_balls.contains(id));
        (*delivery_depot_ball_id, c_balls, c_items)
    };

    let mut seen_ids = std::collections::BTreeSet::new();
    let mut item_ids_to_remove = Vec::new();
    for &ball_id in &crate_balls {
        for iid in snap.items.ids_in_location(ball_id) {
            if seen_ids.insert(iid) {
                item_ids_to_remove.push(iid);
            }
        }
    }
    for &cid in &crate_items {
        if let Some(it) = snap.items.get(&cid) {
            if (crate_balls.contains(&it.location_id) || it.location_id == depot_id)
                && seen_ids.insert(cid)
            {
                item_ids_to_remove.push(cid);
            }
        }
    }
    for iid in item_ids_to_remove {
        snap.remove_system_cleanup_item(iid);
    }

    for cid in &crate_balls {
        snap.remove_system_cleanup_item(*cid);
        snap.sp6_lifecycle.space_object_meta.remove(cid);
        if !removed_balls.contains(cid) {
            removed_balls.push(*cid);
        }
    }
    if depot_id > 0 {
        let depot_has_other_items = snap.items.ids_in_location(depot_id).next().is_some();
        if !depot_has_other_items {
            snap.remove_system_cleanup_item(depot_id);
            snap.sp6_lifecycle.space_object_meta.remove(&depot_id);
            if !removed_balls.contains(&depot_id) {
                removed_balls.push(depot_id);
            }
        }
    }
    removed_balls
}

pub(super) fn remove_children_in_location_in_snap(
    snap: &mut WorldStateSnapshot,
    location_id: i64,
) {
    // Use the O(log N + k) location index so entity despawn never triggers a full-table item walk.
    let child_ids: Vec<i64> = snap.items.ids_in_location(location_id).collect();
    for iid in child_ids {
        snap.remove_system_cleanup_item(iid);
    }
}

pub(super) fn collect_and_cleanup_homefront_balls_in_snap(
    snap: &mut WorldStateSnapshot,
    instance_id: i64,
) -> Vec<i64> {
    let mut balls = snap
        .dungeon_runtime
        .homefront_runtimes
        .get(&instance_id)
        .map(collect_homefront_all_balls_for_despawn)
        .unwrap_or_default();
    for bid in cleanup_homefront_raid_crates_in_snap(snap, instance_id) {
        if !balls.contains(&bid) {
            balls.push(bid);
        }
    }

    // Clean up non-Raid site artifacts (asteroids, leftover salvage wrecks, AAR cache wrecks,
    // and Traffic Stop contraband cargo) using indexed snapshot lookups before ball despawn.
    enum NonRaidSnapCleanup {
        None,
        Asteroids(Vec<i64>),
        Aar {
            rock_ids: Vec<i64>,
            cache_wreck_ids: Vec<i64>,
        },
        Salvage {
            wreck_ids: Vec<i64>,
        },
        TrafficStop {
            hauler_ids: Vec<i64>,
        },
    }
    let cleanup_plan = snap
        .dungeon_runtime
        .homefront_runtimes
        .get(&instance_id)
        .map(|rec| match &rec.progress {
            HomefrontProgressRecord::MetaliminalMeteoroid {
                meteoroid_ball_id, ..
            } => NonRaidSnapCleanup::Asteroids(vec![*meteoroid_ball_id]),
            HomefrontProgressRecord::AbyssalArtifactRecovery { rock_ball_ids, .. } => {
                let mut rock_ids = rock_ball_ids.clone();
                let mut cache_wreck_ids = Vec::new();
                for &bid in &rec.spawned_ball_ids {
                    // Union active `rock_ball_ids` with any prior-wave or depleted AAR rocks
                    // still tracked in `spawned_ball_ids` and present in `snap.asteroids`.
                    if !rock_ids.contains(&bid) && snap.asteroids.contains_key(&bid) {
                        rock_ids.push(bid);
                    }
                    if snap
                        .items
                        .get(&bid)
                        .is_some_and(|it| it.type_id == HOMEFRONT_AAR_CACHE_WRECK_TYPE_ID)
                    {
                        cache_wreck_ids.push(bid);
                    }
                }
                NonRaidSnapCleanup::Aar {
                    rock_ids,
                    cache_wreck_ids,
                }
            }
            HomefrontProgressRecord::SalvageResearch { wreck_ball_ids, .. } => {
                let mut ids = wreck_ball_ids.clone();
                for &bid in &rec.spawned_ball_ids {
                    if !ids.contains(&bid)
                        && snap
                            .items
                            .get(&bid)
                            .is_some_and(|it| it.type_id == HOMEFRONT_SALVAGE_WRECK_TYPE_ID)
                    {
                        ids.push(bid);
                    }
                }
                NonRaidSnapCleanup::Salvage { wreck_ids: ids }
            }
            HomefrontProgressRecord::TrafficStop {
                active_hauler_ball_ids,
                smuggler_ball_ids,
                ..
            } => {
                let mut hauler_ids = active_hauler_ball_ids.clone();
                for &sid in smuggler_ball_ids {
                    if !hauler_ids.contains(&sid) {
                        hauler_ids.push(sid);
                    }
                }
                NonRaidSnapCleanup::TrafficStop { hauler_ids }
            }
            _ => NonRaidSnapCleanup::None,
        })
        .unwrap_or(NonRaidSnapCleanup::None);

    match cleanup_plan {
        NonRaidSnapCleanup::None => {}
        NonRaidSnapCleanup::Asteroids(rock_ids) => {
            for rid in rock_ids {
                snap.asteroids.remove(&rid);
            }
        }
        NonRaidSnapCleanup::Aar {
            rock_ids,
            cache_wreck_ids,
        } => {
            for rid in rock_ids {
                snap.asteroids.remove(&rid);
            }
            for wid in cache_wreck_ids {
                snap.remove_system_cleanup_item(wid);
            }
        }
        NonRaidSnapCleanup::Salvage { wreck_ids } => {
            for wid in wreck_ids {
                snap.remove_system_cleanup_item(wid);
                snap.sp6_lifecycle.space_object_meta.remove(&wid);
            }
        }
        NonRaidSnapCleanup::TrafficStop { hauler_ids } => {
            for hid in hauler_ids {
                remove_children_in_location_in_snap(snap, hid);
            }
        }
    }

    // Keep the Raid depot ball in SystemActor if non-site items retained it in snap.items.
    if let Some(depot_id) = snap
        .dungeon_runtime
        .homefront_runtimes
        .get(&instance_id)
        .and_then(|rec| match &rec.progress {
            HomefrontProgressRecord::Raid {
                delivery_depot_ball_id,
                ..
            } if *delivery_depot_ball_id > 0
                && snap.items.contains_key(delivery_depot_ball_id) =>
            {
                Some(*delivery_depot_ball_id)
            }
            _ => None,
        })
    {
        balls.retain(|&id| id != depot_id);
    }
    balls
}

pub(super) fn mark_homefront_failed_and_cleanup_in_snap(
    snap: &mut WorldStateSnapshot,
    instance_id: i64,
    now: u64,
    reason: impl Into<String>,
) -> Vec<i64> {
    if let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&instance_id) {
        rec.failed = true;
        rec.failure_reason = Some(reason.into());
        mark_homefront_finished_grace_in_snap(rec, now);
    }
    collect_and_cleanup_homefront_balls_in_snap(snap, instance_id)
}

/// Counts only site-originated Raid crate items inside `delivery_depot_ball_id` (`dropped_crate_item_ids`),
/// capping total deliveries by `dropped_crate_item_ids.len()` and `cargo_dropped`.
/// `per_owner` records only entered pilots for payout attribution.
pub(super) fn count_valid_raid_depot_crates_in_snap(
    snap: &WorldStateSnapshot,
    rec: &HomefrontRuntimeRecord,
) -> Option<(u8, BTreeMap<i64, u32>)> {
    let HomefrontProgressRecord::Raid {
        delivery_depot_ball_id,
        dropped_crate_item_ids,
        cargo_dropped,
        ..
    } = &rec.progress
    else {
        return None;
    };
    let loot_tid = rec
        .blueprint
        .loot_commodity_type_id
        .unwrap_or(HOMEFRONT_RAID_CRATE_TYPE_ID);
    let mut total: usize = 0;
    let mut per_owner: BTreeMap<i64, u32> = BTreeMap::new();
    for it in snap.items.items_in_location(*delivery_depot_ball_id) {
        if it.type_id == loot_tid
            && it.singleton
            && it.quantity == 1
            && dropped_crate_item_ids.contains(&it.item_id)
        {
            total += 1;
            if rec.entered_pilots.contains_key(&it.owner_id) {
                let entry = per_owner.entry(it.owner_id).or_insert(0);
                *entry = entry.saturating_add(1);
            }
        }
    }
    let capped = total
        .min(dropped_crate_item_ids.len())
        .min(usize::from(*cargo_dropped));
    Some((u8::try_from(capped).unwrap_or(u8::MAX), per_owner))
}

pub(crate) fn resolve_runtime_record_in_snap<'a>(
    snap: &'a mut WorldStateSnapshot,
    sde: &SdeRegistry,
    instance_id: i64,
) -> Option<&'a mut HomefrontRuntimeRecord> {
    if !snap.dungeon_runtime.homefront_runtimes.contains_key(&instance_id) {
        let found = snap
            .pve_special_sites
            .homefront_sites
            .values()
            .find_map(|list| {
                list.iter()
                    .enumerate()
                    .find(|(_, r)| r.instance_id == instance_id)
                    .map(|(slot_idx, r)| (slot_idx, r.clone()))
            });
        if let Some((slot_idx, site_rec)) = found {
            let built = build_runtime_record_in_snap(snap, sde, &site_rec, slot_idx);
            snap.dungeon_runtime
                .homefront_runtimes
                .insert(instance_id, built);
        }
    }
    snap.dungeon_runtime.homefront_runtimes.get_mut(&instance_id)
}

fn resolve_site_record_completed_in_snap(snap: &WorldStateSnapshot, instance_id: i64) -> bool {
    snap.pve_special_sites
        .homefront_sites
        .values()
        .flatten()
        .find(|s| s.instance_id == instance_id)
        .is_some_and(|s| s.completed)
}

pub(crate) fn is_highsec_empire_system(sde: &SdeRegistry, sys_id: SolarSystemId) -> bool {
    let sec = sde
        .solar_systems
        .get(&sys_id)
        .map(|s| s.security_status)
        .unwrap_or(0.0);
    sec >= 0.45 && sys_id < 31_000_000
}

/// Pure deterministic Homefront site selection from SDE data for `sys_id`.
/// Shared by write-time seeding and read-only `GetHomefrontSiteInstances` so cold reads
/// stay consistent with materialized `PveSpecialSitesRegistry.homefront_sites`.
pub(crate) fn select_homefront_site_records(
    sde: &SdeRegistry,
    sys_id: SolarSystemId,
) -> Vec<HomefrontSiteRecord> {
    if !is_highsec_empire_system(sde, sys_id) {
        return Vec::new();
    }

    let templates = resolve_sde_homefront_templates_for_system(sde, sys_id);
    if templates.is_empty() {
        return Vec::new();
    }

    let rng = crate::rng::MechanicRng::seeded(
        (sys_id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15),
    );
    let idx1 = (rng.try_next_u64().unwrap_or(sys_id as u64) as usize) % templates.len();
    let idx2 = if templates.len() > 1 {
        let mut step = 1 + ((rng.try_next_u64().unwrap_or(1) as usize) % (templates.len() - 1));
        let arch1 = HomefrontArchetype::from_dungeon(
            templates[idx1].dungeon_id,
            &templates[idx1].dungeon_name,
        );
        for offset in 0..(templates.len() - 1) {
            let cand = (idx1 + ((step + offset) % (templates.len() - 1)).max(1)) % templates.len();
            if HomefrontArchetype::from_dungeon(
                templates[cand].dungeon_id,
                &templates[cand].dungeon_name,
            ) != arch1
            {
                step = (cand + templates.len() - idx1) % templates.len();
                break;
            }
        }
        (idx1 + step) % templates.len()
    } else {
        idx1
    };

    let base_inst = (sys_id as i64) * 1000;
    let t1 = &templates[idx1];
    let t2 = &templates[idx2];
    let bp1 = resolve_homefront_archetype_blueprint(
        sde,
        t1.dungeon_id,
        &t1.dungeon_name,
        sys_id,
        t1.difficulty,
    );
    let bp2 = resolve_homefront_archetype_blueprint(
        sde,
        t2.dungeon_id,
        &t2.dungeon_name,
        sys_id,
        t2.difficulty,
    );

    vec![
        HomefrontSiteRecord {
            instance_id: base_inst + 1,
            dungeon_id: t1.dungeon_id,
            dungeon_name: t1.dungeon_name.clone(),
            solar_system_id: sys_id,
            optimal_fleet_size: bp1.optimal_fleet_size,
            base_pilot_isk: bp1.base_pilot_isk,
            completed: false,
            reward_paid_isk: 0,
            boss_npc_ball_id: 1_897_700_000 + (base_inst + 1),
            boss_type_id: bp1.dispatch_commander_type_id,
        },
        HomefrontSiteRecord {
            instance_id: base_inst + 2,
            dungeon_id: t2.dungeon_id,
            dungeon_name: t2.dungeon_name.clone(),
            solar_system_id: sys_id,
            optimal_fleet_size: bp2.optimal_fleet_size,
            base_pilot_isk: bp2.base_pilot_isk,
            completed: false,
            reward_paid_isk: 0,
            boss_npc_ball_id: 1_897_700_000 + (base_inst + 2),
            boss_type_id: bp2.dispatch_commander_type_id,
        },
    ]
}

/// Legacy system-scoped bridge kept until Track 2c (`#1542`) removes the `pve_special_sites` caller.
pub fn ensure_homefront_sites_for_system_locked(
    ctx: &ServerContext,
    reg: &mut PveSpecialSitesRegistry,
    sys_id: SolarSystemId,
) {
    crate::services::pve_homefront_lifecycle::seed_homefront_records_for_system_in_reg(
        &ctx.sde,
        reg,
        sys_id,
    );
}

pub fn init_homefront_sites(ctx: &ServerContext, reg: &mut PveSpecialSitesRegistry) {
    for &sys_id in HOMEFRONT_SYSTEMS {
        crate::services::pve_homefront_lifecycle::seed_homefront_records_for_system_in_reg(
            &ctx.sde,
            reg,
            sys_id,
        );
    }
    let mut exordium_sys_ids: Vec<SolarSystemId> = ctx
        .sde
        .schools
        .values()
        .filter(|sc| is_homefront_exordium_system(&ctx.sde, sc.solar_system_id))
        .map(|sc| sc.solar_system_id)
        .collect();
    exordium_sys_ids.sort_unstable();
    exordium_sys_ids.dedup();
    for sys_id in exordium_sys_ids {
        crate::services::pve_homefront_lifecycle::seed_homefront_records_for_system_in_reg(
            &ctx.sde,
            reg,
            sys_id,
        );
    }
}

/// Spawns ONLY the outer Homefront beacon (`77149`) and acceleration gate (`17831`) on the warp-in grid.
pub fn spawn_homefront_outer_entry_sync(ctx: &ServerContext, rec: &HomefrontRuntimeRecord) {
    let Some(sys_h) = ctx.systems.get_handle(rec.solar_system_id) else {
        return;
    };
    crate::services::pve_homefront_lifecycle::spawn_homefront_outer_entry_into_handle(
        &ctx.systems,
        &sys_h,
        &ctx.sde,
        rec,
    );
}

/// Ensures outer beacon + acceleration gate exist in space for already-live Homefront systems,
/// without waking cold systems or spawning pocket NPCs directly in space (`#1542`), while
/// non-destructively reconciling already-started pockets (`#1196` RT-36).
pub fn ensure_homefront_outer_entries_sync(
    ctx: &ServerContext,
    target_sys: Option<SolarSystemId>,
    target_inst: Option<i64>,
) {
    if target_sys.is_some_and(|sys_id| ctx.systems.get_handle(sys_id).is_none()) {
        return;
    }
    let (mut recs, need_materialize): (Vec<HomefrontRuntimeRecord>, Vec<i64>) =
        ctx.db.with_snapshot(|snap| {
            let mut ready = Vec::new();
            let mut unresolved = Vec::new();
            let mut seen = std::collections::BTreeSet::new();
            for (&sid, list) in &snap.pve_special_sites.homefront_sites {
                if target_sys.is_some_and(|t| t != sid) || ctx.systems.get_handle(sid).is_none() {
                    continue;
                }
                for s in list {
                    if s.completed || target_inst.is_some_and(|t| t != s.instance_id) {
                        continue;
                    }
                    if !seen.insert(s.instance_id) {
                        continue;
                    }
                    if let Some(rt) = snap.dungeon_runtime.homefront_runtimes.get(&s.instance_id) {
                        if !rt.completed && !rt.failed {
                            ready.push(rt.clone());
                        }
                    } else {
                        unresolved.push(s.instance_id);
                    }
                }
            }
            for r in snap.dungeon_runtime.homefront_runtimes.values() {
                if !r.completed
                    && !r.failed
                    && target_sys.is_none_or(|t| t == r.solar_system_id)
                    && target_inst.is_none_or(|t| t == r.instance_id)
                    && ctx.systems.get_handle(r.solar_system_id).is_some()
                    && seen.insert(r.instance_id)
                {
                    ready.push(r.clone());
                }
            }
            (ready, unresolved)
        });
    if recs.is_empty() && need_materialize.is_empty() {
        return;
    }
    if !need_materialize.is_empty() {
        if let Ok(resolved) = ctx.db.try_with_mut_snapshot(
            |snap| -> Result<Vec<HomefrontRuntimeRecord>, BridgeRpcError> {
                let mut newly_resolved = Vec::new();
                for inst_id in need_materialize {
                    if let Some(rec) = resolve_runtime_record_in_snap(snap, &ctx.sde, inst_id) {
                        if !rec.completed && !rec.failed {
                            newly_resolved.push(rec.clone());
                        }
                    }
                }
                Ok(newly_resolved)
            },
        ) {
            recs.extend(resolved);
        }
    }
    for rec in recs {
        if let Some(sys_h) = ctx.systems.get_handle(rec.solar_system_id) {
            if rec.started && rec.pocket_spawned && !rec.completed && !rec.failed {
                spawn_or_reconcile_pocket_entities_with_handle(
                    ctx,
                    &sys_h,
                    rec.instance_id,
                    true,
                );
            } else {
                crate::services::pve_homefront_lifecycle::spawn_homefront_outer_entry_into_handle(
                    &ctx.systems,
                    &sys_h,
                    &ctx.sde,
                    &rec,
                );
            }
        }
    }
}

/// Spawns or activates a specific V24 SDE Homefront `dungeon_id` (`archetype_id == 70`) in `sys_id`
/// for live space operations, spawning ONLY the outer beacon + acceleration gate.
pub fn spawn_homefront_site_for_dungeon(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    dungeon_id: u32,
) -> Result<HomefrontRuntimeState, BridgeRpcError> {
    if !is_highsec_empire_system(&ctx.sde, sys_id) {
        return Err(hf_err(
            "InvalidHomefrontSecurity",
            format!("Homefront operations require High-Security empire space (sys {sys_id})"),
        ));
    }
    let dungeon = ctx.sde.dungeons.get(&dungeon_id).ok_or_else(|| {
        hf_err(
            "UnknownDungeon",
            format!("Unknown Homefront dungeon ID {dungeon_id}"),
        )
    })?;
    if dungeon.archetype_id != Some(70) {
        return Err(hf_err(
            "InvalidDungeonArchetype",
            format!("Dungeon {dungeon_id} is not an archetype 70 Homefront Operation"),
        ));
    }

    let name = ctx
        .sde
        .operations()
        .ok()
        .and_then(|m| m.get(&dungeon_id.to_string()).cloned())
        .and_then(|v| v.get("operationNameID").and_then(|id| id.as_u64()))
        .and_then(|msg_id| ctx.sde.localized_message_en_us(msg_id as u32))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| dungeon.name.clone());

    let bp = resolve_homefront_archetype_blueprint(
        &ctx.sde,
        dungeon_id,
        &name,
        sys_id,
        dungeon.difficulty.unwrap_or(2),
    );
    let rec = ctx.db.try_with_mut_snapshot(|snap| -> Result<HomefrontRuntimeRecord, BridgeRpcError> {
        crate::services::pve_homefront_lifecycle::seed_homefront_records_for_system_in_reg(
            &ctx.sde,
            &mut snap.pve_special_sites,
            sys_id,
        );
        let slot_idx = next_available_homefront_slot_idx_in_snap(snap, sys_id);
        let instance_id = allocate_next_homefront_instance_id_in_snap(snap);
        let mut site_rec = HomefrontSiteRecord {
            instance_id,
            dungeon_id,
            dungeon_name: bp.dungeon_name.clone(),
            solar_system_id: sys_id,
            optimal_fleet_size: bp.optimal_fleet_size,
            base_pilot_isk: bp.base_pilot_isk,
            completed: false,
            reward_paid_isk: 0,
            boss_npc_ball_id: 0,
            boss_type_id: bp.dispatch_commander_type_id,
        };
        let rt_rec = build_runtime_record_in_snap(snap, &ctx.sde, &site_rec, slot_idx);
        site_rec.boss_npc_ball_id = rt_rec.dispatch_boss_ball_id;
        snap.pve_special_sites
            .homefront_sites
            .entry(sys_id)
            .or_default()
            .push(site_rec);
        snap.dungeon_runtime
            .homefront_runtimes
            .insert(instance_id, rt_rec.clone());
        Ok(rt_rec)
    })?;

    spawn_homefront_outer_entry_sync(ctx, &rec);
    Ok(record_to_runtime_state(&rec))
}

fn build_homefront_npc_entity(
    sys_id: SolarSystemId,
    ball_id: i64,
    type_id: TypeId,
    faction_id: u32,
    archetype_tag: &str,
    spawn_pos: DVec3,
    dmg: [f64; 4],
    total_dps: f64,
    orbit_range: f64,
    optimal_range: f64,
) -> ExtendedNpcEntity {
    let damage_vector = DamageVector::new(
        dmg[0] * total_dps,
        dmg[1] * total_dps,
        dmg[2] * total_dps,
        dmg[3] * total_dps,
    );
    ExtendedNpcEntity {
        ball_id,
        type_id,
        faction_id,
        archetype: archetype_tag.to_string(),
        solar_system_id: sys_id,
        spawn_group_id: 0,
        target_id: None,
        aggression_threat: HashMap::new(),
        threat_table: HashMap::new(),
        bounty_isk: 0.0,
        optimal_range,
        orbit_range,
        damage_vector,
        entropic_cycles: 0,
        drifter_overshield_hp: 0.0,
        drifter_doomsday_fired: false,
        web_speed_factor: 1.0,
        web_range: 0.0,
        scram_strength: 0.0,
        scram_range: 0.0,
        neut_amount: 0.0,
        ecm_jammed: false,
        remote_shield_rep: 0.0,
        remote_armor_rep: 0.0,
        remote_rep_range: 0.0,
        tag_drop_type_id: None,
        spawn_position: spawn_pos,
        sleeper_wh_class: 0,
        custom_cargo_loot: None,
    }
}

fn register_homefront_npc_entity(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    ball_id: i64,
    type_id: TypeId,
    faction_id: u32,
    archetype_tag: &str,
    spawn_pos: DVec3,
    dmg: [f64; 4],
    total_dps: f64,
    orbit_range: f64,
    optimal_range: f64,
) {
    let ent = build_homefront_npc_entity(
        sys_id,
        ball_id,
        type_id,
        faction_id,
        archetype_tag,
        spawn_pos,
        dmg,
        total_dps,
        orbit_range,
        optimal_range,
    );
    insert_extended_npc(ctx, sys_id, ent);
}

fn spawn_ball_db_with_claim(
    systems: &SystemRegistry,
    sys_h: &SystemHandle,
    sys_id: SolarSystemId,
    ball: Ball,
    cs: CombatState,
) {
    let id = ball.id;
    systems.claim_special_site_ball(sys_id, id);
    sys_h.try_spawn_ball_with_combat(ball, cs);
}

pub(super) fn spawn_ball_sync_with_claim(
    ctx: &ServerContext,
    sys_h: &SystemHandle,
    sys_id: SolarSystemId,
    ball: Ball,
    cs: CombatState,
) {
    spawn_ball_db_with_claim(&ctx.systems, sys_h, sys_id, ball, cs);
}

fn spawn_asteroid_ball_only(
    systems: &SystemRegistry,
    sys_h: &SystemHandle,
    sys_id: SolarSystemId,
    asteroid_id: i64,
    type_id: TypeId,
    initial_units: u32,
    remaining_units: u32,
    pos: DVec3,
    radius: f64,
) {
    systems.claim_special_site_ball(sys_id, asteroid_id);
    sys_h.try_spawn_asteroid(
        AsteroidState {
            asteroid_id,
            belt_id: 0,
            type_id,
            initial_units: u64::from(initial_units),
            remaining_units: u64::from(remaining_units),
            unit_volume: HOMEFRONT_MUTANITE_UNIT_VOLUME_M3,
            depleted: false,
            respawn_at_tick: None,
        },
        Ball {
            id: asteroid_id,
            type_id,
            position: pos,
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 500_000.0,
            radius,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
    );
}

/// Materializes a Homefront scene item into snapshot state via the tracked transient item API.
pub(super) fn insert_scene_item_in_snap(snap: &mut WorldStateSnapshot, item: InventoryItemRecord) {
    let id = item.item_id;
    snap.insert_transient_item(item);
    let _ = snap.materialize_transient_item(id);
}

fn spawn_container_item_in_snap(
    snap: &mut WorldStateSnapshot,
    sys_id: SolarSystemId,
    container_id: i64,
    owner_id: i64,
    pos: [f64; 3],
    now: u64,
    contents: &[(TypeId, u64, bool)],
) -> Vec<i64> {
    insert_scene_item_in_snap(
        snap,
        InventoryItemRecord {
            item_id: container_id,
            type_id: HOMEFRONT_CARGO_CONTAINER_TYPE_ID,
            owner_id,
            location_id: sys_id as i64,
            flag: InventoryFlag::None,
            quantity: 1,
            singleton: true,
            version: 1,
            ..Default::default()
        },
    );
    snap.item_positions.insert(container_id, pos);
    crate::sp6_lifecycle::record_wreck_or_container_meta_in_snap(snap, container_id, now, true);
    let mut spawned_item_ids = Vec::with_capacity(contents.len());
    for &(item_tid, qty, singleton) in contents {
        snap.next_entity_id += 1;
        let item_id = snap.next_entity_id;
        let clamped_qty = if singleton {
            1
        } else {
            i32::try_from(qty).unwrap_or(i32::MAX)
        };
        insert_scene_item_in_snap(
            snap,
            InventoryItemRecord {
                item_id,
                type_id: item_tid,
                owner_id,
                location_id: container_id,
                flag: InventoryFlag::Cargo,
                quantity: clamped_qty,
                singleton,
                version: 1,
                ..Default::default()
            },
        );
        spawned_item_ids.push(item_id);
    }
    spawned_item_ids
}

/// Spawns inner pocket entities or non-destructively rebuilds missing outer/pocket entities
/// after a ballpark restart (`reconcile_only` / `already_spawned`), preserving `progress`,
/// `contributions`, `entered_pilots`, and `elapsed_sim_secs` (`#1196` RT-36).
///
/// All DB-backed artifacts (depot container, salvage wreck items, asteroid records, Traffic Stop
/// smugglers/contraband, and counter-allocated escort ball IDs) are committed atomically inside
/// one transaction returning a [`PocketSpawnPlan`]; on DB error zero balls are spawned (`RT-21`).
pub(super) fn spawn_or_reconcile_pocket_entities_with_handle(
    ctx: &ServerContext,
    sys_h: &SystemHandle,
    instance_id: i64,
    reconcile_only: bool,
) {
    spawn_or_reconcile_pocket_entities_with_writeback_hook(
        ctx,
        sys_h,
        instance_id,
        reconcile_only,
        || {},
    );
}

pub(super) fn spawn_or_reconcile_pocket_entities_with_writeback_hook<F: FnOnce()>(
    ctx: &ServerContext,
    sys_h: &SystemHandle,
    instance_id: i64,
    reconcile_only: bool,
    before_writeback: F,
) {
    struct PocketSpawnPlan {
        rec: HomefrontRuntimeRecord,
        already_spawned: bool,
        escort_ids: Vec<i64>,
        raid_crates: Vec<(i64, DVec3)>,
        aar_rocks: Vec<(i64, u32, DVec3)>,
        salvage_wrecks: Vec<(i64, DVec3)>,
        seeded_raid_escape_at: Option<u64>,
    }

    let pre_opt = ctx.db.with_snapshot(|snap| {
        snap.dungeon_runtime.homefront_runtimes.get(&instance_id).cloned()
    });
    let Some(pre) = pre_opt else {
        return;
    };
    if pre.completed || pre.failed || pre.pocket_spawn_in_flight {
        return;
    }
    if reconcile_only && !pre.pocket_spawned {
        return;
    }
    let (view_sim_elapsed, anchors_present) = {
        let initial_view = sys_h.view();
        (
            initial_view.sim_elapsed_secs,
            pre.pocket_spawned
                && super::pve_homefront_runtime::pocket_anchor_balls_present_in_view(
                    &pre,
                    &initial_view,
                ),
        )
    };
    if anchors_present {
        return;
    }

    let now = ctx.now_unix();
    let claim_res = ctx.db.try_with_mut_snapshot(
        |snap| -> Result<Option<PocketSpawnPlan>, BridgeRpcError> {
            enum PocketDbPrep {
                None,
                Raid {
                    sys_id: SolarSystemId,
                    depot_id: i64,
                    depot_pos: DVec3,
                    pocket_pos: DVec3,
                    dropped_crate_ball_ids: Vec<i64>,
                },
                Metaliminal {
                    sys_id: SolarSystemId,
                    meteoroid_ball_id: i64,
                    mutanite_type_id: TypeId,
                    units: u32,
                    total_units: u32,
                    ast_pos: DVec3,
                },
                Aar {
                    sys_id: SolarSystemId,
                    rocks: Vec<(i64, DVec3)>,
                },
                Salvage {
                    sys_id: SolarSystemId,
                    wrecks: Vec<(i64, DVec3)>,
                },
                TrafficStopInit {
                    hostile_faction_id: u32,
                },
            }

            let (already_spawned, escort_ids, seeded_raid_escape_at, db_prep) = {
                let existing_escorts = snap
                    .dungeon_runtime
                    .homefront_runtimes
                    .get(&instance_id)
                    .map(|live| pocket_escort_ball_ids_of(live, Some(snap), None))
                    .unwrap_or_default();
                let next_entity_id = &mut snap.next_entity_id;
                let Some(live) = snap.dungeon_runtime.homefront_runtimes.get_mut(&instance_id)
                else {
                    return Ok(None);
                };
                if live.completed
                    || live.failed
                    || live.pocket_spawn_in_flight
                    || (reconcile_only && !live.pocket_spawned)
                    || (!reconcile_only && !pre.pocket_spawned && live.pocket_spawned)
                {
                    return Ok(None);
                }
                let was_spawned = live.pocket_spawned;
                let already_spawned = was_spawned && !live.spawned_ball_ids.is_empty();
                live.pocket_spawn_in_flight = true;

                let mut seeded_raid_escape_at = None;
                let mut traffic_init = false;
                if !reconcile_only {
                    if !was_spawned {
                        live.pocket_spawned = true;
                        if live.last_sim_elapsed_secs.is_none() && view_sim_elapsed.is_finite() {
                            live.last_sim_elapsed_secs = Some(view_sim_elapsed.max(0.0));
                        }
                    }
                    match &mut live.progress {
                        HomefrontProgressRecord::Raid {
                            active_hauler_ball_id,
                            active_hauler_escape_at_sec,
                            ..
                        } => {
                            if active_hauler_ball_id.is_some()
                                && *active_hauler_escape_at_sec == 0
                            {
                                let esc = now.saturating_add(90);
                                *active_hauler_escape_at_sec = esc;
                                seeded_raid_escape_at = Some(esc);
                            }
                        }
                        HomefrontProgressRecord::TrafficStop {
                            active_hauler_ball_ids,
                            smuggler_ball_ids,
                            civilian_ball_ids,
                            ..
                        } => {
                            if !was_spawned
                                && active_hauler_ball_ids.is_empty()
                                && smuggler_ball_ids.is_empty()
                                && civilian_ball_ids.is_empty()
                            {
                                traffic_init = true;
                            }
                        }
                        _ => {}
                    }
                }

                // Allocate pocket escort ball IDs monotonically from `snap.next_entity_id` on
                // initial spawn instead of `base_obj + 20 + idx` (`R15`/`RT-39`).
                let escort_ids: Vec<i64> = if !already_spawned {
                    let count = live.blueprint.escort_wave_type_ids.len();
                    let mut ids = Vec::with_capacity(count);
                    for _ in 0..count {
                        *next_entity_id += 1;
                        ids.push(*next_entity_id);
                    }
                    for &eid in &ids {
                        if !live.spawned_ball_ids.contains(&eid) {
                            live.spawned_ball_ids.push(eid);
                        }
                    }
                    if let HomefrontProgressRecord::AbyssalArtifactRecovery {
                        wave_hostile_ball_ids,
                        wave_hostiles_remaining,
                        ..
                    } = &mut live.progress
                    {
                        if wave_hostile_ball_ids.is_empty() {
                            *wave_hostile_ball_ids = ids.clone();
                            *wave_hostiles_remaining = ids.len() as u8;
                        }
                    }
                    ids
                } else {
                    existing_escorts
                };

                let sys_id = live.solar_system_id;
                let pocket_pos = DVec3::from_array(live.pocket_position);
                let db_prep = if traffic_init {
                    PocketDbPrep::TrafficStopInit {
                        hostile_faction_id: live.blueprint.hostile_faction_id,
                    }
                } else {
                    match &live.progress {
                        HomefrontProgressRecord::Raid {
                            delivery_depot_ball_id,
                            dropped_crate_ball_ids,
                            ..
                        } => PocketDbPrep::Raid {
                            sys_id,
                            depot_id: *delivery_depot_ball_id,
                            depot_pos: pocket_pos + DVec3::new(-4_000.0, -5_500.0, 0.0),
                            pocket_pos,
                            dropped_crate_ball_ids: dropped_crate_ball_ids.clone(),
                        },
                        HomefrontProgressRecord::MetaliminalMeteoroid {
                            meteoroid_ball_id,
                            mutanite_type_id,
                            remaining_units,
                            total_units,
                            ..
                        } => {
                            let units = if already_spawned {
                                *remaining_units
                            } else {
                                *total_units
                            };
                            PocketDbPrep::Metaliminal {
                                sys_id,
                                meteoroid_ball_id: *meteoroid_ball_id,
                                mutanite_type_id: *mutanite_type_id,
                                units,
                                total_units: *total_units,
                                ast_pos: pocket_pos + DVec3::new(0.0, 0.0, 3_000.0),
                            }
                        }
                        HomefrontProgressRecord::AbyssalArtifactRecovery {
                            rock_ball_ids, ..
                        } => {
                            let total_rocks =
                                rock_ball_ids.len().max(HOMEFRONT_AAR_ROCKS_PER_WAVE);
                            let rocks = rock_ball_ids
                                .iter()
                                .enumerate()
                                .map(|(idx, &rock_id)| {
                                    let angle =
                                        (idx as f64) * std::f64::consts::TAU / (total_rocks as f64);
                                    let rpos = pocket_pos
                                        + DVec3::new(
                                            angle.cos() * 7_500.0,
                                            0.0,
                                            angle.sin() * 7_500.0,
                                        );
                                    (rock_id, rpos)
                                })
                                .collect();
                            PocketDbPrep::Aar { sys_id, rocks }
                        }
                        HomefrontProgressRecord::SalvageResearch { wreck_ball_ids, .. } => {
                            let wrecks = wreck_ball_ids
                                .iter()
                                .enumerate()
                                .map(|(idx, &wid)| {
                                    let ring = (idx / 10) as f64;
                                    let ang = ((idx % 10) as f64) * std::f64::consts::TAU / 10.0;
                                    let wpos = pocket_pos
                                        + DVec3::new(
                                            ang.cos() * (5_000.0 + ring * 2_500.0),
                                            (idx as f64 - 15.0) * 150.0,
                                            ang.sin() * (5_000.0 + ring * 2_500.0),
                                        );
                                    (wid, wpos)
                                })
                                .collect();
                            PocketDbPrep::Salvage { sys_id, wrecks }
                        }
                        _ => PocketDbPrep::None,
                    }
                };
                sanitize_homefront_runtime_record_floats(live);
                (already_spawned, escort_ids, seeded_raid_escape_at, db_prep)
            };

            let mut raid_crates = Vec::new();
            let mut aar_rocks = Vec::new();
            let mut salvage_wrecks = Vec::new();

            match db_prep {
                PocketDbPrep::None => {}
                PocketDbPrep::Raid {
                    sys_id,
                    depot_id,
                    depot_pos,
                    pocket_pos,
                    dropped_crate_ball_ids,
                } => {
                    if !snap.items.contains_key(&depot_id) {
                        spawn_container_item_in_snap(
                            snap,
                            sys_id,
                            depot_id,
                            0,
                            depot_pos.to_array(),
                            now,
                            &[],
                        );
                    }
                    for cid in dropped_crate_ball_ids {
                        if snap.items.contains_key(&cid) {
                            let cpos = snap
                                .item_positions
                                .get(&cid)
                                .copied()
                                .map(DVec3::from_array)
                                .unwrap_or(pocket_pos + DVec3::new(3_500.0, 0.0, 0.0));
                            raid_crates.push((cid, cpos));
                        }
                    }
                }
                PocketDbPrep::Metaliminal {
                    sys_id,
                    meteoroid_ball_id,
                    mutanite_type_id,
                    units,
                    total_units,
                    ast_pos,
                } => {
                    if units > 0 {
                        if !already_spawned {
                            snap.asteroids.insert(
                                meteoroid_ball_id,
                                AsteroidRecord {
                                    asteroid_id: meteoroid_ball_id,
                                    type_id: mutanite_type_id,
                                    solar_system_id: sys_id,
                                    belt_id: 0,
                                    quantity: i64::from(total_units),
                                    initial_quantity: i64::from(total_units),
                                    position: (ast_pos.x, ast_pos.y, ast_pos.z),
                                    radius: 450.0,
                                },
                            );
                        } else {
                            snap.asteroids.entry(meteoroid_ball_id).or_insert_with(|| {
                                AsteroidRecord {
                                    asteroid_id: meteoroid_ball_id,
                                    type_id: mutanite_type_id,
                                    solar_system_id: sys_id,
                                    belt_id: 0,
                                    quantity: i64::from(units),
                                    initial_quantity: i64::from(total_units),
                                    position: (ast_pos.x, ast_pos.y, ast_pos.z),
                                    radius: 450.0,
                                }
                            });
                        }
                    }
                }
                PocketDbPrep::Aar { sys_id, rocks } => {
                    for (rock_id, rock_pos) in rocks {
                        let units = if !already_spawned {
                            snap.asteroids.insert(
                                rock_id,
                                AsteroidRecord {
                                    asteroid_id: rock_id,
                                    type_id: HOMEFRONT_AAR_MUTANITE_TYPE_ID,
                                    solar_system_id: sys_id,
                                    belt_id: 0,
                                    quantity: i64::from(HOMEFRONT_AAR_UNITS_PER_ROCK),
                                    initial_quantity: i64::from(HOMEFRONT_AAR_UNITS_PER_ROCK),
                                    position: (rock_pos.x, rock_pos.y, rock_pos.z),
                                    radius: 120.0,
                                },
                            );
                            HOMEFRONT_AAR_UNITS_PER_ROCK
                        } else {
                            let u = snap
                                .asteroids
                                .get(&rock_id)
                                .and_then(|a| u32::try_from(a.quantity.max(1)).ok())
                                .unwrap_or(HOMEFRONT_AAR_UNITS_PER_ROCK);
                            snap.asteroids.entry(rock_id).or_insert_with(|| AsteroidRecord {
                                asteroid_id: rock_id,
                                type_id: HOMEFRONT_AAR_MUTANITE_TYPE_ID,
                                solar_system_id: sys_id,
                                belt_id: 0,
                                quantity: i64::from(u),
                                initial_quantity: i64::from(HOMEFRONT_AAR_UNITS_PER_ROCK),
                                position: (rock_pos.x, rock_pos.y, rock_pos.z),
                                radius: 120.0,
                            });
                            u
                        };
                        aar_rocks.push((rock_id, units, rock_pos));
                    }
                }
                PocketDbPrep::Salvage { sys_id, wrecks } => {
                    for (wid, default_pos) in wrecks {
                        let wpos = snap
                            .item_positions
                            .get(&wid)
                            .copied()
                            .map(DVec3::from_array)
                            .unwrap_or(default_pos);
                        if !snap.items.contains_key(&wid) {
                            insert_scene_item_in_snap(
                                snap,
                                InventoryItemRecord {
                                    item_id: wid,
                                    type_id: HOMEFRONT_SALVAGE_WRECK_TYPE_ID,
                                    owner_id: HOMEFRONT_SALVAGE_NPC_OWNER_ID,
                                    location_id: sys_id as i64,
                                    flag: InventoryFlag::None,
                                    quantity: 1,
                                    singleton: true,
                                    version: 1,
                                    ..Default::default()
                                },
                            );
                            snap.item_positions.insert(wid, wpos.to_array());
                            crate::sp6_lifecycle::record_wreck_or_container_meta_in_snap(
                                snap, wid, now, true,
                            );
                        }
                        salvage_wrecks.push((wid, wpos));
                    }
                }
                PocketDbPrep::TrafficStopInit { hostile_faction_id } => {
                    let mut smugglers = Vec::with_capacity(6);
                    for _ in 0..6 {
                        snap.next_entity_id += 1;
                        let hid = snap.next_entity_id;
                        smugglers.push(hid);
                        snap.next_entity_id += 1;
                        let cargo_id = snap.next_entity_id;
                        insert_scene_item_in_snap(
                            snap,
                            InventoryItemRecord {
                                item_id: cargo_id,
                                type_id: HOMEFRONT_TRAFFIC_CONTRABAND_TYPE_ID,
                                owner_id: i64::from(hostile_faction_id),
                                location_id: hid,
                                flag: InventoryFlag::Cargo,
                                quantity: 1,
                                singleton: false,
                                version: 1,
                                ..Default::default()
                            },
                        );
                    }
                    let mut civilians = Vec::with_capacity(3);
                    for _ in 0..3 {
                        snap.next_entity_id += 1;
                        civilians.push(snap.next_entity_id);
                    }
                    if let Some(live) =
                        snap.dungeon_runtime.homefront_runtimes.get_mut(&instance_id)
                    {
                        if let HomefrontProgressRecord::TrafficStop {
                            active_hauler_ball_ids,
                            smuggler_ball_ids,
                            civilian_ball_ids,
                            ..
                        } = &mut live.progress
                        {
                            active_hauler_ball_ids.extend(smugglers.iter().copied());
                            smuggler_ball_ids.extend(smugglers);
                            active_hauler_ball_ids.extend(civilians.iter().copied());
                            civilian_ball_ids.extend(civilians);
                        }
                    }
                }
            }

            // Atomically record every initial/reconciled active outer, boss (when `!already_spawned`),
            // and objective ball ID inside `claim_res` before any ball spawns into space so a
            // transient `writeback_res` failure never blinds damage/kill hooks, leaks balls, or
            // breaks `pocket_anchor_balls_present_in_view` reconciliation (`BF-R2-01`).
            if let Some(live) = snap.dungeon_runtime.homefront_runtimes.get_mut(&instance_id) {
                let outer_beacon = live.outer_beacon_ball_id;
                let outer_gate = live.outer_gate_ball_id;
                let boss_id = live.dispatch_boss_ball_id;
                let spawned_ball_ids = &mut live.spawned_ball_ids;
                let mut push_obj = |id: i64| {
                    if id > 0 && !spawned_ball_ids.contains(&id) {
                        spawned_ball_ids.push(id);
                    }
                };
                push_obj(outer_beacon);
                push_obj(outer_gate);
                if !already_spawned {
                    push_obj(boss_id);
                }
                match &live.progress {
                    HomefrontProgressRecord::Raid {
                        active_hauler_ball_id,
                        freighter_ball_id,
                        delivery_depot_ball_id,
                        ..
                    } => {
                        if let Some(hid) = *active_hauler_ball_id {
                            push_obj(hid);
                        }
                        push_obj(*freighter_ball_id);
                        push_obj(*delivery_depot_ball_id);
                        for &(cid, _) in &raid_crates {
                            push_obj(cid);
                        }
                    }
                    HomefrontProgressRecord::EmergencyAid {
                        protectee_ball_id, ..
                    } => push_obj(*protectee_ball_id),
                    HomefrontProgressRecord::MetaliminalMeteoroid {
                        meteoroid_ball_id,
                        remaining_units,
                        total_units,
                        ..
                    } => {
                        let units = if already_spawned {
                            *remaining_units
                        } else {
                            *total_units
                        };
                        if units > 0 {
                            push_obj(*meteoroid_ball_id);
                        }
                    }
                    HomefrontProgressRecord::DreadAssault {
                        dread_ball_id,
                        base_ball_id,
                        enemy_base_hp,
                        ..
                    } => {
                        push_obj(*dread_ball_id);
                        if *enemy_base_hp > 0.0 {
                            push_obj(*base_ball_id);
                        }
                    }
                    HomefrontProgressRecord::AbyssalArtifactRecovery {
                        rock_ball_ids,
                        wave_hostile_ball_ids,
                        basileus_ball_id,
                        cache_ball_id,
                        ..
                    } => {
                        for &rid in rock_ball_ids {
                            push_obj(rid);
                        }
                        if already_spawned {
                            for &eid in wave_hostile_ball_ids {
                                push_obj(eid);
                            }
                            if let Some(bid) = *basileus_ball_id {
                                push_obj(bid);
                            }
                            if let Some(cid) = *cache_ball_id {
                                push_obj(cid);
                            }
                        }
                    }
                    HomefrontProgressRecord::SuspiciousSignal {
                        relay_ball_id,
                        array_ball_ids,
                        relay_hp,
                        ..
                    } => {
                        if *relay_hp > 0.0 {
                            push_obj(*relay_ball_id);
                        }
                        for &aid in array_ball_ids {
                            push_obj(aid);
                        }
                    }
                    HomefrontProgressRecord::SalvageResearch {
                        werpost_ball_id,
                        wreck_ball_ids,
                        ..
                    } => {
                        push_obj(*werpost_ball_id);
                        for &wid in wreck_ball_ids {
                            push_obj(wid);
                        }
                    }
                    HomefrontProgressRecord::StabilizeRift { array_ball_ids, .. } => {
                        for &aid in array_ball_ids {
                            push_obj(aid);
                        }
                    }
                    HomefrontProgressRecord::TrafficStop {
                        station_ball_id,
                        active_hauler_ball_ids,
                        ..
                    } => {
                        push_obj(*station_ball_id);
                        for &hid in active_hauler_ball_ids {
                            push_obj(hid);
                        }
                    }
                }
            }

            Ok(snap
                .dungeon_runtime
                .homefront_runtimes
                .get(&instance_id)
                .cloned()
                .map(|rec| PocketSpawnPlan {
                    rec,
                    already_spawned,
                    escort_ids,
                    raid_crates,
                    aar_rocks,
                    salvage_wrecks,
                    seeded_raid_escape_at,
                }))
        },
    );
    let Ok(Some(plan)) = claim_res else {
        return;
    };
    let PocketSpawnPlan {
        mut rec,
        already_spawned,
        escort_ids: planned_escort_ids,
        raid_crates,
        aar_rocks,
        salvage_wrecks,
        seeded_raid_escape_at,
    } = plan;

    struct PocketSpawnLeaseGuard<'a> {
        db: &'a WorldRepository,
        instance_id: i64,
        released: bool,
    }
    impl Drop for PocketSpawnLeaseGuard<'_> {
        fn drop(&mut self) {
            if !self.released {
                let _ = self.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
                    if let Some(live) = snap
                        .dungeon_runtime
                        .homefront_runtimes
                        .get_mut(&self.instance_id)
                    {
                        live.pocket_spawn_in_flight = false;
                    }
                    Ok(())
                });
            }
        }
    }
    let mut lease_guard = PocketSpawnLeaseGuard {
        db: &ctx.db,
        instance_id,
        released: false,
    };

    let view = sys_h.view();
    if already_spawned
        && super::pve_homefront_runtime::pocket_anchor_balls_present_in_view(&rec, &view)
    {
        return;
    }
    let sys_id = rec.solar_system_id;
    let pos = DVec3::from_array(rec.pocket_position);
    let bp = record_to_bp(&rec.blueprint);

    crate::services::pve_homefront_lifecycle::spawn_homefront_outer_entry_into_handle(
        &ctx.systems,
        sys_h,
        &ctx.sde,
        &rec,
    );

    // 1. Dispatch commander NPC inside pocket
    let boss_id = rec.dispatch_boss_ball_id;
    let boss_tid = bp.dispatch_commander_type_id;
    let boss_pos = pos + DVec3::new(0.0, 0.0, 2_500.0);
    if !already_spawned || rec.spawned_ball_ids.contains(&boss_id) {
        if !view.balls.contains_key(&boss_id) {
            spawn_ball_sync_with_claim(
                ctx,
                sys_h,
                sys_id,
                Ball {
                    id: boss_id,
                    type_id: boss_tid,
                    position: boss_pos,
                    velocity: DVec3::ZERO,
                    max_velocity: 260.0,
                    inertia: 0.6,
                    mass: 12_000_000.0,
                    radius: 180.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                },
                ctx.build_type_combat_state(boss_tid),
            );
            register_homefront_npc_entity(
                ctx,
                sys_id,
                boss_id,
                boss_tid,
                bp.hostile_faction_id,
                "HomefrontHostile",
                boss_pos,
                bp.damage_profile,
                140.0,
                4_500.0,
                25_000.0,
            );
        }
    }

    // 2. Escort wave NPCs inside pocket (counter-allocated IDs from `PocketSpawnPlan`)
    let escort_tag = if bp.archetype == HomefrontArchetype::EmergencyAid {
        "HomefrontProtecteeTarget"
    } else {
        "HomefrontHostile"
    };
    let mut escort_ids = Vec::with_capacity(planned_escort_ids.len());
    for (idx, esc_id) in planned_escort_ids.into_iter().enumerate() {
        let Some(&esc_tid) = bp
            .escort_wave_type_ids
            .get(idx % bp.escort_wave_type_ids.len().max(1))
        else {
            continue;
        };
        if !already_spawned || rec.spawned_ball_ids.contains(&esc_id) {
            if !view.balls.contains_key(&esc_id) {
                let offset = DVec3::new(3_000.0 + (idx as f64) * 1_500.0, -2_000.0, 0.0);
                let esc_pos = pos + offset;
                spawn_ball_sync_with_claim(
                    ctx,
                    sys_h,
                    sys_id,
                    Ball {
                        id: esc_id,
                        type_id: esc_tid,
                        position: esc_pos,
                        velocity: DVec3::ZERO,
                        max_velocity: 260.0,
                        inertia: 0.5,
                        mass: 2_000_000.0,
                        radius: 120.0,
                        speed_fraction: 0.0,
                        mode: MovementMode::Stop,
                    },
                    ctx.build_type_combat_state(esc_tid),
                );
                let escort_dps = if bp.archetype == HomefrontArchetype::AbyssalArtifactRecovery {
                    HOMEFRONT_AAR_ESCORT_DPS
                } else {
                    90.0
                };
                register_homefront_npc_entity(
                    ctx,
                    sys_id,
                    esc_id,
                    esc_tid,
                    bp.hostile_faction_id,
                    escort_tag,
                    esc_pos,
                    bp.damage_profile,
                    escort_dps,
                    HOMEFRONT_AAR_ESCORT_ORBIT_M,
                    HOMEFRONT_AAR_ESCORT_OPTIMAL_M,
                );
            }
            escort_ids.push(esc_id);
        }
    }

    let ally_target_opt = match &rec.progress {
        HomefrontProgressRecord::EmergencyAid {
            protectee_ball_id, ..
        } => Some(*protectee_ball_id),
        HomefrontProgressRecord::DreadAssault { dread_ball_id, .. } => Some(*dread_ball_id),
        _ => None,
    };
    if let Some(ally_id) = ally_target_opt {
        for nid in std::iter::once(boss_id).chain(escort_ids.iter().copied()) {
            mutate_extended_npc(ctx, sys_id, nid, move |npc| {
                npc.aggression_threat.entry(ally_id).or_insert(500.0);
                npc.threat_table.entry(ally_id).or_insert(500.0);
            });
        }
    }

    // 3. Archetype-specific pocket objectives (DB items/asteroids already committed in `claim_res`)
    let inst_id = rec.instance_id;
    match &mut rec.progress {
        HomefrontProgressRecord::Raid {
            active_hauler_ball_id,
            freighter_ball_id,
            delivery_depot_ball_id,
            ..
        } => {
            if let Some(hauler_id) = *active_hauler_ball_id {
                if !view.balls.contains_key(&hauler_id) {
                    let hauler_tid = resolve_homefront_type_id_or_fallback(
                        bp.objective_structure_type_id,
                        HOMEFRONT_FALLBACK_RAID_HAULER_TYPE_ID,
                        "raid_hauler",
                        inst_id,
                        bp.dungeon_id,
                    );
                    let h_pos = pos + DVec3::new(4_000.0, 0.0, 2_000.0);
                    spawn_ball_sync_with_claim(
                        ctx,
                        sys_h,
                        sys_id,
                        raid_hauler_ball(hauler_id, hauler_tid, h_pos),
                        ctx.build_type_combat_state(hauler_tid),
                    );
                }
            }
            if !view.balls.contains_key(freighter_ball_id) {
                let freighter_tid = resolve_homefront_type_id_or_fallback(
                    bp.support_entity_type_id,
                    HOMEFRONT_BEACON_TYPE_ID,
                    "raid_freighter",
                    inst_id,
                    bp.dungeon_id,
                );
                let f_pos = pos + DVec3::new(-4_000.0, -4_000.0, 0.0);
                spawn_ball_sync_with_claim(
                    ctx,
                    sys_h,
                    sys_id,
                    Ball {
                        id: *freighter_ball_id,
                        type_id: freighter_tid,
                        position: f_pos,
                        velocity: DVec3::ZERO,
                        max_velocity: 0.0,
                        inertia: 1.0,
                        mass: 50_000_000.0,
                        radius: 600.0,
                        speed_fraction: 0.0,
                        mode: MovementMode::Stop,
                    },
                    CombatState {
                        is_tethered: true,
                        shield_hp: 200_000.0,
                        max_shield_hp: 200_000.0,
                        armor_hp: 200_000.0,
                        max_armor_hp: 200_000.0,
                        structure_hp: 200_000.0,
                        max_structure_hp: 200_000.0,
                        ..CombatState::default()
                    },
                );
            }

            let depot_id = *delivery_depot_ball_id;
            let depot_pos = pos + DVec3::new(-4_000.0, -5_500.0, 0.0);
            if !view.balls.contains_key(&depot_id) {
                spawn_ball_sync_with_claim(
                    ctx,
                    sys_h,
                    sys_id,
                    Ball {
                        id: depot_id,
                        type_id: HOMEFRONT_CARGO_CONTAINER_TYPE_ID,
                        position: depot_pos,
                        velocity: DVec3::ZERO,
                        max_velocity: 0.0,
                        inertia: 1.0,
                        mass: 2_000.0,
                        radius: 50.0,
                        speed_fraction: 0.0,
                        mode: MovementMode::Stop,
                    },
                    CombatState {
                        is_tethered: true,
                        structure_hp: 5_000.0,
                        max_structure_hp: 5_000.0,
                        ..CombatState::default()
                    },
                );
            } else {
                ctx.systems.claim_special_site_ball(sys_id, depot_id);
                let _ = sys_h.try_update_combat_state(depot_id, |cs| {
                    cs.is_tethered = true;
                    cs.structure_hp = 5_000.0;
                    cs.max_structure_hp = 5_000.0;
                });
            }

            for (cid, cpos) in raid_crates {
                if !view.balls.contains_key(&cid) {
                    spawn_ball_sync_with_claim(
                        ctx,
                        sys_h,
                        sys_id,
                        Ball {
                            id: cid,
                            type_id: HOMEFRONT_CARGO_CONTAINER_TYPE_ID,
                            position: cpos,
                            velocity: DVec3::ZERO,
                            max_velocity: 0.0,
                            inertia: 1.0,
                            mass: 2_000.0,
                            radius: 40.0,
                            speed_fraction: 0.0,
                            mode: MovementMode::Stop,
                        },
                        CombatState {
                            structure_hp: 1_500.0,
                            max_structure_hp: 1_500.0,
                            ..CombatState::default()
                        },
                    );
                } else {
                    ctx.systems.claim_special_site_ball(sys_id, cid);
                }
            }
        }
        HomefrontProgressRecord::EmergencyAid {
            protectee_ball_id,
            protectee_hp,
            protectee_max_hp,
            ..
        } => {
            if !view.balls.contains_key(protectee_ball_id) {
                let p_tid = resolve_homefront_type_id_or_fallback(
                    bp.support_entity_type_id,
                    HOMEFRONT_FALLBACK_PROTECTEE_TYPE_ID,
                    "emergency_aid_protectee",
                    inst_id,
                    bp.dungeon_id,
                );
                let p_pos = pos;
                let max_hp = sanitize_non_negative_f64(*protectee_max_hp, 120_000.0).max(1.0);
                let max_layer = max_hp / 3.0;
                let cur_hp = if already_spawned {
                    sanitize_clamped_f64(*protectee_hp, 1.0, max_hp, max_hp)
                } else {
                    max_hp
                };
                let cur_layer = cur_hp / 3.0;
                spawn_ball_sync_with_claim(
                    ctx,
                    sys_h,
                    sys_id,
                    Ball {
                        id: *protectee_ball_id,
                        type_id: p_tid,
                        position: p_pos,
                        velocity: DVec3::ZERO,
                        max_velocity: 10.0,
                        inertia: 1.0,
                        mass: 25_000_000.0,
                        radius: 400.0,
                        speed_fraction: 0.0,
                        mode: MovementMode::Stop,
                    },
                    CombatState {
                        shield_hp: cur_layer,
                        max_shield_hp: max_layer,
                        armor_hp: cur_layer,
                        max_armor_hp: max_layer,
                        structure_hp: cur_layer,
                        max_structure_hp: max_layer,
                        is_tethered: false,
                        ..CombatState::default()
                    },
                );
            }
        }
        HomefrontProgressRecord::MetaliminalMeteoroid {
            meteoroid_ball_id,
            mutanite_type_id,
            remaining_units,
            total_units,
            ..
        } => {
            let units = if already_spawned {
                *remaining_units
            } else {
                *total_units
            };
            if units > 0 {
                if !view.balls.contains_key(meteoroid_ball_id) {
                    let ast_pos = pos + DVec3::new(0.0, 0.0, 3_000.0);
                    spawn_asteroid_ball_only(
                        &ctx.systems,
                        sys_h,
                        sys_id,
                        *meteoroid_ball_id,
                        *mutanite_type_id,
                        *total_units,
                        units,
                        ast_pos,
                        450.0,
                    );
                }
            }
        }
        HomefrontProgressRecord::DreadAssault {
            dread_ball_id,
            base_ball_id,
            capacitor_gj,
            enemy_base_hp,
            enemy_base_max_hp,
            ..
        } => {
            if !view.balls.contains_key(dread_ball_id) {
                let d_tid = resolve_homefront_type_id_or_fallback(
                    bp.support_entity_type_id,
                    HOMEFRONT_FALLBACK_DREADNOUGHT_TYPE_ID,
                    "dread_assault_dreadnought",
                    inst_id,
                    bp.dungeon_id,
                );
                spawn_ball_sync_with_claim(
                    ctx,
                    sys_h,
                    sys_id,
                    Ball {
                        id: *dread_ball_id,
                        type_id: d_tid,
                        position: pos + DVec3::new(-4_000.0, 0.0, 0.0),
                        velocity: DVec3::ZERO,
                        max_velocity: 40.0,
                        inertia: 1.0,
                        mass: 90_000_000.0,
                        radius: 900.0,
                        speed_fraction: 0.0,
                        mode: MovementMode::Stop,
                    },
                    CombatState {
                        shield_hp: 150_000.0,
                        max_shield_hp: 150_000.0,
                        armor_hp: 150_000.0,
                        max_armor_hp: 150_000.0,
                        structure_hp: 150_000.0,
                        max_structure_hp: 150_000.0,
                        capacitor: if already_spawned {
                            sanitize_clamped_f64(*capacitor_gj, 0.0, 120_000.0, 0.0)
                        } else {
                            0.0
                        },
                        max_capacitor: 120_000.0,
                        capacitor_recharge_time_ms: HOMEFRONT_DREAD_FROZEN_CAP_RECHARGE_MS,
                        is_tethered: false,
                        ..CombatState::default()
                    },
                );
            }

            if *enemy_base_hp > 0.0 {
                if !view.balls.contains_key(base_ball_id) {
                    let b_tid = resolve_homefront_type_id_or_fallback(
                        bp.objective_structure_type_id,
                        HOMEFRONT_FALLBACK_DREAD_BASE_TYPE_ID,
                        "dread_assault_enemy_base",
                        inst_id,
                        bp.dungeon_id,
                    );
                    let max_hp = sanitize_non_negative_f64(*enemy_base_max_hp, 600_000.0).max(1.0);
                    let max_layer = max_hp / 3.0;
                    let cur_hp = if already_spawned {
                        sanitize_clamped_f64(*enemy_base_hp, 1.0, max_hp, max_hp)
                    } else {
                        max_hp
                    };
                    let cur_layer = cur_hp / 3.0;
                    spawn_ball_sync_with_claim(
                        ctx,
                        sys_h,
                        sys_id,
                        Ball {
                            id: *base_ball_id,
                            type_id: b_tid,
                            position: pos + DVec3::new(8_000.0, 0.0, 0.0),
                            velocity: DVec3::ZERO,
                            max_velocity: 0.0,
                            inertia: 1.0,
                            mass: 200_000_000.0,
                            radius: 1_500.0,
                            speed_fraction: 0.0,
                            mode: MovementMode::Stop,
                        },
                        CombatState {
                            shield_hp: cur_layer,
                            max_shield_hp: max_layer,
                            armor_hp: cur_layer,
                            max_armor_hp: max_layer,
                            structure_hp: cur_layer,
                            max_structure_hp: max_layer,
                            is_tethered: false,
                            ..CombatState::default()
                        },
                    );
                }
            }
        }
        HomefrontProgressRecord::AbyssalArtifactRecovery {
            wave_hostile_ball_ids,
            basileus_ball_id,
            cache_ball_id,
            warp_bubble_active,
            ..
        } => {
            if !already_spawned || *warp_bubble_active {
                sys_h.try_add_mobile_warp_disruptor(aar_warp_bubble_id(inst_id), pos, 150_000.0);
            }
            for (rock_id, units, rock_pos) in aar_rocks {
                if !view.balls.contains_key(&rock_id) {
                    spawn_asteroid_ball_only(
                        &ctx.systems,
                        sys_h,
                        sys_id,
                        rock_id,
                        HOMEFRONT_AAR_MUTANITE_TYPE_ID,
                        HOMEFRONT_AAR_UNITS_PER_ROCK,
                        units,
                        rock_pos,
                        120.0,
                    );
                }
            }
            if already_spawned {
                for (idx, &eid) in wave_hostile_ball_ids.iter().enumerate() {
                    if !view.balls.contains_key(&eid) {
                        let etid = bp
                            .escort_wave_type_ids
                            .get(idx % bp.escort_wave_type_ids.len().max(1))
                            .copied()
                            .unwrap_or(bp.dispatch_commander_type_id);
                        let epos = pos + DVec3::new(3_500.0 + (idx as f64) * 1_200.0, -2_000.0, 0.0);
                        spawn_ball_sync_with_claim(
                            ctx,
                            sys_h,
                            sys_id,
                            Ball {
                                id: eid,
                                type_id: etid,
                                position: epos,
                                velocity: DVec3::ZERO,
                                max_velocity: 260.0,
                                inertia: 0.5,
                                mass: 2_000_000.0,
                                radius: 120.0,
                                speed_fraction: 0.0,
                                mode: MovementMode::Stop,
                            },
                            ctx.build_type_combat_state(etid),
                        );
                        // Unified AAR escort AI parameters matching `apply_aar_wave_spawn_plan` (`RT-24`).
                        register_homefront_npc_entity(
                            ctx,
                            sys_id,
                            eid,
                            etid,
                            bp.hostile_faction_id,
                            "HomefrontHostile",
                            epos,
                            bp.damage_profile,
                            HOMEFRONT_AAR_ESCORT_DPS,
                            HOMEFRONT_AAR_ESCORT_ORBIT_M,
                            HOMEFRONT_AAR_ESCORT_OPTIMAL_M,
                        );
                    }
                }
                if let Some(bid) = *basileus_ball_id {
                    if !view.balls.contains_key(&bid) {
                        spawn_aar_basileus_in_space(ctx, sys_h, sys_id, bid, pos);
                    }
                }
                if let Some(cid) = *cache_ball_id {
                    if !view.balls.contains_key(&cid) {
                        spawn_aar_cache_in_space(ctx, sys_h, sys_id, cid, pos);
                    }
                }
            }
        }
        HomefrontProgressRecord::SuspiciousSignal {
            relay_ball_id,
            array_ball_ids,
            arrays_hacked,
            vulnerability_window_secs,
            relay_hp,
            relay_max_hp,
            ..
        } => {
            if *relay_hp > 0.0 {
                if !view.balls.contains_key(relay_ball_id) {
                    let r_tid = resolve_homefront_type_id_or_fallback(
                        bp.objective_structure_type_id,
                        HOMEFRONT_FALLBACK_SIGNAL_RELAY_TYPE_ID,
                        "suspicious_signal_relay",
                        inst_id,
                        bp.dungeon_id,
                    );
                    let max_hp = sanitize_non_negative_f64(*relay_max_hp, 350_000.0).max(1.0);
                    let max_layer = max_hp / 3.0;
                    let cur_hp = if already_spawned {
                        sanitize_clamped_f64(*relay_hp, 1.0, max_hp, max_hp)
                    } else {
                        max_hp
                    };
                    let cur_layer = cur_hp / 3.0;
                    let tethered = if already_spawned {
                        !arrays_hacked.iter().all(|&h| h) || *vulnerability_window_secs == 0
                    } else {
                        true
                    };
                    spawn_ball_sync_with_claim(
                        ctx,
                        sys_h,
                        sys_id,
                        Ball {
                            id: *relay_ball_id,
                            type_id: r_tid,
                            position: pos + DVec3::new(0.0, 2_500.0, 0.0),
                            velocity: DVec3::ZERO,
                            max_velocity: 0.0,
                            inertia: 1.0,
                            mass: 50_000_000.0,
                            radius: 500.0,
                            speed_fraction: 0.0,
                            mode: MovementMode::Stop,
                        },
                        CombatState {
                            shield_hp: cur_layer,
                            max_shield_hp: max_layer,
                            armor_hp: cur_layer,
                            max_armor_hp: max_layer,
                            structure_hp: cur_layer,
                            max_structure_hp: max_layer,
                            is_tethered: tethered,
                            ..CombatState::default()
                        },
                    );
                }
            }

            let arr_tid = resolve_homefront_type_id_or_fallback(
                bp.support_entity_type_id,
                HOMEFRONT_FALLBACK_SIGNAL_ARRAY_TYPE_ID,
                "suspicious_signal_array",
                inst_id,
                bp.dungeon_id,
            );
            for (idx, &arr_id) in array_ball_ids.iter().enumerate() {
                if !view.balls.contains_key(&arr_id) {
                    let offset = DVec3::new((idx as f64 - 1.0) * 12_000.0, -5_000.0, 0.0);
                    spawn_ball_sync_with_claim(
                        ctx,
                        sys_h,
                        sys_id,
                        Ball {
                            id: arr_id,
                            type_id: arr_tid,
                            position: pos + offset,
                            velocity: DVec3::ZERO,
                            max_velocity: 0.0,
                            inertia: 1.0,
                            mass: 5_000_000.0,
                            radius: 300.0,
                            speed_fraction: 0.0,
                            mode: MovementMode::Stop,
                        },
                        CombatState {
                            is_tethered: true,
                            shield_hp: 50_000.0,
                            max_shield_hp: 50_000.0,
                            armor_hp: 50_000.0,
                            max_armor_hp: 50_000.0,
                            structure_hp: 50_000.0,
                            max_structure_hp: 50_000.0,
                            ..CombatState::default()
                        },
                    );
                }
            }
        }
        HomefrontProgressRecord::SalvageResearch {
            werpost_ball_id, ..
        } => {
            if !view.balls.contains_key(werpost_ball_id) {
                spawn_ball_sync_with_claim(
                    ctx,
                    sys_h,
                    sys_id,
                    Ball {
                        id: *werpost_ball_id,
                        type_id: HOMEFRONT_SALVAGE_WERPOST_TYPE_ID,
                        position: pos + DVec3::new(0.0, 4_000.0, 0.0),
                        velocity: DVec3::ZERO,
                        max_velocity: 0.0,
                        inertia: 1.0,
                        mass: 20_000_000.0,
                        radius: 400.0,
                        speed_fraction: 0.0,
                        mode: MovementMode::Stop,
                    },
                    CombatState {
                        is_tethered: true,
                        shield_hp: 100_000.0,
                        max_shield_hp: 100_000.0,
                        armor_hp: 100_000.0,
                        max_armor_hp: 100_000.0,
                        structure_hp: 100_000.0,
                        max_structure_hp: 100_000.0,
                        ..CombatState::default()
                    },
                );
            }

            for (wid, wpos) in salvage_wrecks {
                if !view.balls.contains_key(&wid) {
                    spawn_ball_sync_with_claim(
                        ctx,
                        sys_h,
                        sys_id,
                        Ball {
                            id: wid,
                            type_id: HOMEFRONT_SALVAGE_WRECK_TYPE_ID,
                            position: wpos,
                            velocity: DVec3::ZERO,
                            max_velocity: 0.0,
                            inertia: 1.0,
                            mass: 10_000.0,
                            radius: 60.0,
                            speed_fraction: 0.0,
                            mode: MovementMode::Stop,
                        },
                        CombatState {
                            structure_hp: 1_500.0,
                            max_structure_hp: 1_500.0,
                            ..CombatState::default()
                        },
                    );
                } else {
                    ctx.systems.claim_special_site_ball(sys_id, wid);
                }
            }
        }
        HomefrontProgressRecord::StabilizeRift {
            array_ball_ids,
            arrays_cap_pct,
            ..
        } => {
            let arr_tid = resolve_homefront_type_id_or_fallback(
                bp.support_entity_type_id,
                HOMEFRONT_FALLBACK_RIFT_ARRAY_TYPE_ID,
                "stabilize_rift_array",
                inst_id,
                bp.dungeon_id,
            );
            for (idx, &arr_id) in array_ball_ids.iter().enumerate() {
                if !view.balls.contains_key(&arr_id) {
                    let ang = (idx as f64) * std::f64::consts::TAU / 5.0;
                    let a_pos = pos + DVec3::new(ang.cos() * 8_000.0, 0.0, ang.sin() * 8_000.0);
                    let cap_now = if already_spawned {
                        sanitize_clamped_f64(
                            arrays_cap_pct.get(idx).copied().unwrap_or(1.0),
                            0.0,
                            1.0,
                            1.0,
                        ) * HOMEFRONT_RIFT_ARRAY_MAX_CAP_GJ
                    } else {
                        HOMEFRONT_RIFT_ARRAY_MAX_CAP_GJ
                    };
                    spawn_ball_sync_with_claim(
                        ctx,
                        sys_h,
                        sys_id,
                        Ball {
                            id: arr_id,
                            type_id: arr_tid,
                            position: a_pos,
                            velocity: DVec3::ZERO,
                            max_velocity: 0.0,
                            inertia: 1.0,
                            mass: 10_000_000.0,
                            radius: 350.0,
                            speed_fraction: 0.0,
                            mode: MovementMode::Stop,
                        },
                        CombatState {
                            shield_hp: 150_000.0,
                            max_shield_hp: 150_000.0,
                            armor_hp: 150_000.0,
                            max_armor_hp: 150_000.0,
                            structure_hp: 150_000.0,
                            max_structure_hp: 150_000.0,
                            capacitor: cap_now,
                            max_capacitor: HOMEFRONT_RIFT_ARRAY_MAX_CAP_GJ,
                            capacitor_recharge_time_ms: 120_000.0,
                            is_tethered: false,
                            ..CombatState::default()
                        },
                    );
                }
            }
        }
        HomefrontProgressRecord::TrafficStop {
            station_ball_id,
            active_hauler_ball_ids,
            ..
        } => {
            if !view.balls.contains_key(station_ball_id) {
                let st_tid = resolve_homefront_type_id_or_fallback(
                    bp.objective_structure_type_id,
                    HOMEFRONT_FALLBACK_TRAFFIC_STATION_TYPE_ID,
                    "traffic_stop_station",
                    inst_id,
                    bp.dungeon_id,
                );
                spawn_ball_sync_with_claim(
                    ctx,
                    sys_h,
                    sys_id,
                    Ball {
                        id: *station_ball_id,
                        type_id: st_tid,
                        position: pos,
                        velocity: DVec3::ZERO,
                        max_velocity: 0.0,
                        inertia: 1.0,
                        mass: 80_000_000.0,
                        radius: 800.0,
                        speed_fraction: 0.0,
                        mode: MovementMode::Stop,
                    },
                    CombatState {
                        is_tethered: true,
                        shield_hp: 250_000.0,
                        max_shield_hp: 250_000.0,
                        armor_hp: 250_000.0,
                        max_armor_hp: 250_000.0,
                        structure_hp: 250_000.0,
                        max_structure_hp: 250_000.0,
                        ..CombatState::default()
                    },
                );
            }

            for (idx, &hid) in active_hauler_ball_ids.iter().enumerate() {
                if !view.balls.contains_key(&hid) {
                    let h_pos = pos + DVec3::new((idx as f64 - 4.0) * 2_500.0, 2_000.0, -3_000.0);
                    spawn_ball_sync_with_claim(
                        ctx,
                        sys_h,
                        sys_id,
                        Ball {
                            id: hid,
                            type_id: HOMEFRONT_TRAFFIC_HAULER_TYPE_ID,
                            position: h_pos,
                            velocity: DVec3::ZERO,
                            max_velocity: 140.0,
                            inertia: 0.9,
                            mass: 12_000_000.0,
                            radius: 220.0,
                            speed_fraction: 0.0,
                            mode: MovementMode::Stop,
                        },
                        CombatState {
                            shield_hp: 10_000.0,
                            max_shield_hp: 10_000.0,
                            armor_hp: 8_000.0,
                            max_armor_hp: 8_000.0,
                            structure_hp: 8_000.0,
                            max_structure_hp: 8_000.0,
                            is_tethered: false,
                            ..CombatState::default()
                        },
                    );
                }
            }
        }
    }

    before_writeback();
    let writeback_res = ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
        if let Some(live) = snap.dungeon_runtime.homefront_runtimes.get_mut(&instance_id) {
            live.pocket_spawn_in_flight = false;
            if live.completed || live.failed {
                return Ok(());
            }
            live.pocket_spawned = true;
            if let Some(esc_sec) = seeded_raid_escape_at {
                if let HomefrontProgressRecord::Raid {
                    active_hauler_ball_id: Some(_),
                    active_hauler_escape_at_sec,
                    ..
                } = &mut live.progress
                {
                    if *active_hauler_escape_at_sec == 0 {
                        *active_hauler_escape_at_sec = esc_sec;
                    }
                }
            }
            sanitize_homefront_runtime_record_floats(live);
            if view_sim_elapsed.is_finite()
                && view_sim_elapsed >= 0.0
                && live
                    .last_sim_elapsed_secs
                    .is_none_or(|prev| view_sim_elapsed < prev)
            {
                live.last_sim_elapsed_secs = Some(view_sim_elapsed);
            }
        }
        Ok(())
    });
    if writeback_res.is_ok() {
        lease_guard.released = true;
    }
}

/// Moves `ship_id` into the Homefront pocket and halts velocity (`R17`).
/// Both `set_ball_position` and `set_movement_mode(Stop)` results are checked; if stopping fails
/// after moving, the ship is restored to `orig_pos` before returning `Err`.
async fn relocate_ship_for_homefront_gate(
    sys_h: &SystemHandle,
    ship_id: i64,
    char_id: i64,
    sys_id: SolarSystemId,
    instance_id: i64,
    orig_pos: DVec3,
    dest: DVec3,
) -> Result<(), BridgeRpcError> {
    if !sys_h.set_ball_position(ship_id, dest).await {
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(sys_id),
            "homefront_site",
            format!(
                "Ship {ship_id} could not be relocated into Homefront pocket for instance {instance_id}"
            ),
        ));
    }
    if let Err(reason) = sys_h.set_movement_mode(ship_id, MovementMode::Stop).await {
        let _ = sys_h.set_ball_position(ship_id, orig_pos).await;
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(sys_id),
            "homefront_site",
            format!(
                "Ship {ship_id} failed to stop in Homefront pocket for instance {instance_id}: {reason}"
            ),
        ));
    }
    Ok(())
}

/// Validates acceleration-gate ship restrictions, proximity in space, and movement guards;
/// relocates and halts the ship in `SystemActor` BEFORE committing pilot entry (`R17`), using
/// entry-order pocket landing coordinates (`RT-41`), and then spawns inner pocket entities.
pub async fn activate_homefront_acceleration_gate(
    ctx: &ServerContext,
    session: &SessionState,
    instance_id: i64,
) -> Result<HomefrontShipEligibility, BridgeRpcError> {
    activate_homefront_acceleration_gate_with_relocator(
        ctx,
        session,
        instance_id,
        |sys_h, ship_id, char_id, sys_id, inst_id, orig_pos, dest| async move {
            relocate_ship_for_homefront_gate(
                &sys_h, ship_id, char_id, sys_id, inst_id, orig_pos, dest,
            )
            .await
        },
    )
    .await
}

pub(super) fn is_pre_relocation_sim_timer_expired(
    started_pre: bool,
    time_limit_pre: u64,
    eff_sim_base: f64,
    last_sim_pre: Option<f64>,
    entry_sim_elapsed_opt: Option<f64>,
) -> bool {
    if !started_pre || time_limit_pre == 0 {
        return false;
    }
    let dt_sim = match (
        entry_sim_elapsed_opt.filter(|v| v.is_finite() && *v >= 0.0),
        last_sim_pre,
    ) {
        (Some(cur_sim), Some(prev_sim))
            if prev_sim.is_finite() && prev_sim >= 0.0 && cur_sim >= prev_sim =>
        {
            sanitize_non_negative_f64(cur_sim - prev_sim, 0.0)
        }
        _ => 0.0,
    };
    (sanitize_non_negative_f64(eff_sim_base, 0.0) + dt_sim + 1e-9) >= time_limit_pre as f64
}

fn homefront_site_not_found_err(instance_id: i64) -> BridgeRpcError {
    hf_err(
        "HomefrontSiteNotFound",
        format!("Unknown Homefront site instance {instance_id}"),
    )
}

fn homefront_site_completed_err(instance_id: i64) -> BridgeRpcError {
    hf_err(
        "SiteAlreadyCompleted",
        format!("Homefront operation {instance_id} is already completed"),
    )
}

pub(super) fn try_fail_expired_homefront_before_relocation_in_snap(
    snap: &mut WorldStateSnapshot,
    sde: &SdeRegistry,
    instance_id: i64,
    now: u64,
    entry_sim_elapsed_opt: Option<f64>,
) -> Result<Option<(BridgeRpcError, SolarSystemId, Vec<i64>)>, BridgeRpcError> {
    let site_done = resolve_site_record_completed_in_snap(snap, instance_id);
    let rec = resolve_runtime_record_in_snap(snap, sde, instance_id)
        .ok_or_else(|| homefront_site_not_found_err(instance_id))?;
    if rec.completed || site_done {
        return Err(homefront_site_completed_err(instance_id));
    }
    if rec.failed {
        return Err(failed_site_err(rec));
    }
    let live_eff_sim =
        super::pve_homefront_runtime::effective_elapsed_sim_secs(rec, entry_sim_elapsed_opt);
    if !rec.started
        || rec.blueprint.time_limit_secs == 0
        || (live_eff_sim + 1e-9) < rec.blueprint.time_limit_secs as f64
    {
        return Ok(None);
    }
    rec.elapsed_sim_secs = rec.blueprint.time_limit_secs as f64;
    let reason = format!(
        "Homefront {} exceeded {}-second operation timer",
        rec.blueprint.dungeon_name, rec.blueprint.time_limit_secs
    );
    let sys_id = rec.solar_system_id;
    let balls = mark_homefront_failed_and_cleanup_in_snap(snap, instance_id, now, reason);
    let err = snap
        .dungeon_runtime
        .homefront_runtimes
        .get(&instance_id)
        .map(failed_site_err)
        .ok_or_else(|| homefront_site_not_found_err(instance_id))?;
    Ok(Some((err, sys_id, balls)))
}

async fn activate_homefront_acceleration_gate_with_relocator<F, Fut>(
    ctx: &ServerContext,
    session: &SessionState,
    instance_id: i64,
    relocator: F,
) -> Result<HomefrontShipEligibility, BridgeRpcError>
where
    F: FnOnce(SystemHandle, i64, i64, SolarSystemId, i64, DVec3, DVec3) -> Fut,
    Fut: std::future::Future<Output = Result<(), BridgeRpcError>>,
{
    let (_, char_id) = ServerContext::require_character(session)?;
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(hf_err(
            "ShipDocked",
            "Cannot activate Homefront acceleration gate while docked",
        ));
    }

    let (
        sys_id,
        ship_id,
        ship_type_id,
        gate_ball_id,
        pocket_pos,
        arch,
        site_done_pre,
        rec_completed_pre,
        failed_err_pre,
        started_pre,
        time_limit_pre,
        eff_sim_base,
        last_sim_pre,
        predicted_entry_index,
        char_sys_opt,
    ) = ctx.db.with_snapshot(|snap| -> Result<_, BridgeRpcError> {
        let sid = session
            .ship_id
            .or_else(|| snap.characters.get(&char_id).map(|c| c.active_ship_id))
            .ok_or_else(|| hf_err("NoActiveShip", "Pilot must be in an active ship"))?;
        let stid = snap
            .items
            .get(&sid)
            .map(|i| i.type_id)
            .ok_or_else(|| hf_err("NoActiveShip", "Active ship item not found"))?;
        let char_sys = snap
            .characters
            .get(&char_id)
            .map(|c| c.solar_system_id)
            .filter(|&id| id > 0);
        let site_done = resolve_site_record_completed_in_snap(snap, instance_id);
        let rec = snap
            .dungeon_runtime
            .homefront_runtimes
            .get(&instance_id)
            .ok_or_else(|| {
                hf_err(
                    "HomefrontSiteNotFound",
                    format!("Unknown Homefront site instance {instance_id}"),
                )
            })?;
        let predicted_entry_index = rec
            .contributions
            .get(&char_id)
            .map(|c| c.entry_sequence.saturating_sub(1))
            .unwrap_or(rec.next_entry_sequence);
        Ok((
            rec.solar_system_id,
            sid,
            stid,
            rec.outer_gate_ball_id,
            DVec3::from_array(rec.pocket_position),
            kind_to_arch(rec.blueprint.archetype),
            site_done,
            rec.completed,
            rec.failed.then(|| failed_site_err(rec)),
            rec.started,
            rec.blueprint.time_limit_secs,
            rec.elapsed_sim_secs,
            rec.last_sim_elapsed_secs,
            predicted_entry_index,
            char_sys,
        ))
    })?;

    let sess_sys = session
        .solar_system_id
        .or(char_sys_opt)
        .ok_or_else(|| hf_err("NotInSpace", "Action requires an active solar system"))?;
    if sess_sys != sys_id {
        return Err(hf_err(
            "WrongSolarSystem",
            format!("Site {instance_id} is in solar system {sys_id}, not {sess_sys}"),
        ));
    }

    let Some(sys_h) = ctx.systems.get_handle(sys_id) else {
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(sys_id),
            "homefront_site",
            format!("Ship {ship_id} is not present in solar system {sys_id}"),
        ));
    };
    let (_, sb) = sys_h
        .get_ball_snapshot(ship_id)
        .await
        .ok()
        .flatten()
        .ok_or_else(|| {
            BridgeRpcError::ship_not_in_space(
                ship_id,
                Some(char_id),
                Some(sys_id),
                "homefront_site",
                format!("Ship {ship_id} is not present in solar system {sys_id}"),
            )
        })?;
    let (_, gb) = sys_h
        .get_ball_snapshot(gate_ball_id)
        .await
        .ok()
        .flatten()
        .ok_or_else(|| {
            hf_err(
                "GateNotFound",
                format!("Homefront acceleration gate {gate_ball_id} is not present in solar system {sys_id}"),
            )
        })?;
    ctx.validate_ship_movement(
        char_id,
        ship_id,
        MovementIntent::AccelerationGate {
            sys_id,
            kind: AccelerationGateKind::Dungeon,
        },
    )
    .await?;
    let surface_dist = (sb.position.distance(gb.position) - sb.radius - gb.radius).max(0.0);
    if surface_dist > HOMEFRONT_GATE_ACTIVATION_RANGE_M {
        return Err(hf_err(
            "OutsideGateActivationRange",
            format!(
                "Ship is {surface_dist:.1} m from Homefront acceleration gate {gate_ball_id} (must be <= {HOMEFRONT_GATE_ACTIVATION_RANGE_M:.0} m)"
            ),
        ));
    }

    if rec_completed_pre || site_done_pre {
        return Err(homefront_site_completed_err(instance_id));
    }
    if let Some(err) = failed_err_pre {
        return Err(err);
    }
    let elig_pre = validate_homefront_ship_eligibility(&ctx.sde, ship_type_id, arch)?;

    let now = ctx.now_unix();
    let raw_sim_elapsed = sys_h.view().sim_elapsed_secs;
    let entry_sim_elapsed_opt =
        (raw_sim_elapsed.is_finite() && raw_sim_elapsed >= 0.0).then_some(raw_sim_elapsed);
    if is_pre_relocation_sim_timer_expired(
        started_pre,
        time_limit_pre,
        eff_sim_base,
        last_sim_pre,
        entry_sim_elapsed_opt,
    ) {
        let timeout_res = ctx.db.try_with_mut_snapshot(|snap| {
            try_fail_expired_homefront_before_relocation_in_snap(
                snap,
                &ctx.sde,
                instance_id,
                now,
                entry_sim_elapsed_opt,
            )
        })?;
        if let Some((err, despawn_sys_id, balls)) = timeout_res {
            despawn_homefront_balls_sync(ctx, despawn_sys_id, instance_id, &balls);
            return Err(err);
        }
    }

    // R17 + RT-41: Compute entry-order landing point and relocate/stop the ship BEFORE recording
    // pilot entry in `entered_pilots`/`contributions`.
    let orig_pos = sb.position;
    let initial_dest = homefront_pocket_landing_position(pocket_pos, predicted_entry_index);
    relocator(
        sys_h.clone(),
        ship_id,
        char_id,
        sys_id,
        instance_id,
        orig_pos,
        initial_dest,
    )
    .await?;

    enum GateCommitOutcome {
        Admitted {
            elig: HomefrontShipEligibility,
            actual_entry_index: u64,
        },
        CommitRejected {
            err: BridgeRpcError,
            despawn: Option<(SolarSystemId, Vec<i64>)>,
        },
    }

    let commit_res = ctx.db.try_with_mut_snapshot(
        |snap| -> Result<GateCommitOutcome, BridgeRpcError> {
            let site_done = resolve_site_record_completed_in_snap(snap, instance_id);
            let rec = resolve_runtime_record_in_snap(snap, &ctx.sde, instance_id)
                .ok_or_else(|| homefront_site_not_found_err(instance_id))?;
            if rec.completed || site_done {
                return Err(homefront_site_completed_err(instance_id));
            }
            if rec.failed {
                return Err(failed_site_err(rec));
            }
            let live_arch = kind_to_arch(rec.blueprint.archetype);
            let elig = if live_arch == arch {
                elig_pre.clone()
            } else {
                validate_homefront_ship_eligibility(&ctx.sde, ship_type_id, live_arch)?
            };
            if !rec.started {
                rec.started = true;
                rec.started_at_sec = now;
                rec.last_tick_sec = now;
                rec.elapsed_sim_secs = 0.0;
                rec.last_sim_elapsed_secs = entry_sim_elapsed_opt;
                rec.sim_clock_initialized = true;
                rec.expires_at_sec = now.saturating_add(rec.blueprint.time_limit_secs);
            } else {
                let eff_sim = super::pve_homefront_runtime::effective_elapsed_sim_secs(
                    rec,
                    entry_sim_elapsed_opt,
                );
                if rec.blueprint.time_limit_secs > 0
                    && (eff_sim + 1e-9) >= rec.blueprint.time_limit_secs as f64
                {
                    rec.elapsed_sim_secs = rec.blueprint.time_limit_secs as f64;
                    rec.failed = true;
                    rec.failure_reason = Some(format!(
                        "Homefront {} exceeded {}-second operation timer",
                        rec.blueprint.dungeon_name, rec.blueprint.time_limit_secs
                    ));
                    sanitize_homefront_runtime_record_floats(rec);
                    mark_homefront_finished_grace_in_snap(rec, now);
                    let sys_id = rec.solar_system_id;
                    let err = failed_site_err(rec);
                    let balls = collect_and_cleanup_homefront_balls_in_snap(snap, instance_id);
                    return Ok(GateCommitOutcome::CommitRejected {
                        err,
                        despawn: Some((sys_id, balls)),
                    });
                }
                if let Some(entry_sim_elapsed) = entry_sim_elapsed_opt {
                    if rec
                        .last_sim_elapsed_secs
                        .is_none_or(|prev| !prev.is_finite() || prev < 0.0 || entry_sim_elapsed < prev)
                    {
                        rec.last_sim_elapsed_secs = Some(entry_sim_elapsed);
                        super::pve_homefront_runtime::update_homefront_expires_at_sec(rec, now);
                    }
                }
            }
            rec.entered_pilots.insert(char_id, elig_to_record(&elig));
            let contrib = ensure_contribution(rec, char_id);
            let actual_entry_index = contrib.entry_sequence.saturating_sub(1);
            sanitize_homefront_runtime_record_floats(rec);
            let final_dest = homefront_pocket_landing_position(pocket_pos, actual_entry_index);
            snap.item_positions.insert(ship_id, final_dest.to_array());
            Ok(GateCommitOutcome::Admitted {
                elig,
                actual_entry_index,
            })
        },
    );

    let (elig, actual_entry_index) = match commit_res {
        Ok(GateCommitOutcome::Admitted {
            elig,
            actual_entry_index,
        }) => (elig, actual_entry_index),
        Ok(GateCommitOutcome::CommitRejected { err, despawn }) => {
            let _ = sys_h.set_ball_position(ship_id, orig_pos).await;
            if let Some((despawn_sys_id, balls)) = despawn {
                despawn_homefront_balls_sync(ctx, despawn_sys_id, instance_id, &balls);
            }
            return Err(err);
        }
        Err(err) => {
            let _ = sys_h.set_ball_position(ship_id, orig_pos).await;
            return Err(err);
        }
    };

    if actual_entry_index != predicted_entry_index {
        let final_dest = homefront_pocket_landing_position(pocket_pos, actual_entry_index);
        let _ = sys_h.set_ball_position(ship_id, final_dest).await;
    }

    spawn_or_reconcile_pocket_entities_with_handle(ctx, &sys_h, instance_id, false);
    Ok(elig)
}

/// Handles `beyonce.ActivateAccelerationGate(gateID)` when targeting a Homefront outer gate.
pub async fn activate_homefront_gate_by_ball_id(
    ctx: &ServerContext,
    session: &mut SessionState,
    sys_id: SolarSystemId,
    gate_ball_id: i64,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let inst_id_opt = ctx.db.with_snapshot(|snap| {
        snap.dungeon_runtime
            .homefront_runtimes
            .values()
            .find(|r| {
                r.solar_system_id == sys_id
                    && r.outer_gate_ball_id == gate_ball_id
                    && !r.completed
                    && !r.failed
            })
            .map(|r| r.instance_id)
    });
    let instance_id = inst_id_opt?;
    let ship_id = match session.ship_id {
        Some(sid) => sid,
        None => return Some(Err(hf_err("NoActiveShip", "Pilot has no active ship"))),
    };
    let Some(sys_h) = ctx.systems.get_handle(sys_id) else {
        return Some(Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            session.character_id,
            Some(sys_id),
            "homefront_site",
            "Active ship is not in space",
        )));
    };
    if sys_h.get_ball_snapshot(ship_id).await.ok().flatten().is_none() {
        return Some(Err(BridgeRpcError::ship_not_in_space(ship_id, session.character_id, Some(sys_id), "homefront_site", "Active ship is not in space")));
    }
    Some(
        activate_homefront_acceleration_gate(ctx, session, instance_id)
            .await
            .map(|elig| {
                PyRep::keyval([
                    ("instanceID", PyRep::Integer(instance_id)),
                    ("gateBallID", PyRep::Integer(gate_ball_id)),
                    ("hullClass", PyRep::String(elig.hull_class.to_string())),
                ])
            }),
    )
}

pub fn get_homefront_runtime_state(
    ctx: &ServerContext,
    instance_id: i64,
) -> Option<HomefrontRuntimeState> {
    let rec = ctx.db.with_snapshot(|snap| {
        snap.dungeon_runtime
            .homefront_runtimes
            .get(&instance_id)
            .cloned()
    })?;
    let mut state = record_to_runtime_state(&rec);
    // RT-38: Project live ballpark HP/capacitor values directly so reads never disagree with
    // the live ballpark between 1 Hz ticks.
    if rec.started && !rec.completed && !rec.failed {
        if let Some(sys_h) = ctx.systems.get_handle(rec.solar_system_id) {
            let view = sys_h.view();
            let live = sample_live_homefront_ballpark_state(&view, &rec);
            match &mut state.progress {
                HomefrontArchetypeProgress::EmergencyAid { protectee_hp, .. } => {
                    if let Some(hp) = live.protectee_hp {
                        *protectee_hp = hp;
                    }
                }
                HomefrontArchetypeProgress::DreadAssault {
                    capacitor_gj,
                    in_siege_mode,
                    ..
                } => {
                    if !*in_siege_mode {
                        if let Some(cap) = live.dread_cap {
                            *capacitor_gj = cap;
                        }
                    }
                }
                HomefrontArchetypeProgress::StabilizeRift { arrays_cap_pct, .. } => {
                    if let Some(caps) = live.rift_caps {
                        *arrays_cap_pct = caps;
                    }
                }
                _ => {}
            }
        }
    }
    Some(state)
}

#[cfg(test)]
pub(crate) fn get_homefront_runtime_record(
    ctx: &ServerContext,
    instance_id: i64,
) -> Option<HomefrontRuntimeRecord> {
    ctx.db.with_snapshot(|snap| {
        snap.dungeon_runtime.homefront_runtimes.get(&instance_id).cloned()
    })
}

fn failed_site_err(rec: &HomefrontRuntimeRecord) -> BridgeRpcError {
    let code = if rec
        .failure_reason
        .as_deref()
        .is_some_and(|r| r.contains("operation timer"))
    {
        "OperationTimedOut"
    } else {
        "OperationFailed"
    };
    hf_err(
        code,
        rec.failure_reason
            .clone()
            .unwrap_or_else(|| "Homefront operation failed".into()),
    )
}

fn peek_instance_sim_elapsed_secs(ctx: &ServerContext, instance_id: i64) -> Option<f64> {
    let sys_id = ctx.db.with_snapshot(|snap| {
        snap.dungeon_runtime
            .homefront_runtimes
            .get(&instance_id)
            .map(|r| r.solar_system_id)
    })?;
    ctx.systems
        .get_handle(sys_id)
        .map(|h| h.view().sim_elapsed_secs)
}

struct HomefrontPilotActionFailure {
    err: BridgeRpcError,
    despawn: Option<(SolarSystemId, Vec<i64>)>,
}

/// Distinguishes ordinary rollback errors (`Err(BridgeRpcError)`, which abort `try_with_mut_snapshot`
/// with zero persisted changes — `RT-42`) from deliberate game-state failure transitions that MUST
/// commit before returning `Err` (site timeout, protectee destruction, civilian collateral, or
/// untackled Raid hauler escape).
enum PilotActionOutcome {
    Ok(HomefrontRuntimeState),
    OkWithDespawn(HomefrontRuntimeState, Option<(SolarSystemId, Vec<i64>)>),
    CommitFailure(HomefrontPilotActionFailure),
}

enum VerifyPilotError {
    /// Abort DB transaction without committing (`RT-42`).
    Rollback(BridgeRpcError),
    /// Commit recorded site state transition (timeout / synced completion) and despawn balls.
    Commit(HomefrontPilotActionFailure),
}

fn verify_active_pilot_and_timeout_in_snap<'a>(
    snap: &'a mut WorldStateSnapshot,
    sde: &SdeRegistry,
    char_id: i64,
    instance_id: i64,
    now: u64,
    cur_sim_opt: Option<f64>,
) -> Result<&'a mut HomefrontRuntimeRecord, VerifyPilotError> {
    let site_done = resolve_site_record_completed_in_snap(snap, instance_id);
    if resolve_runtime_record_in_snap(snap, sde, instance_id).is_none() {
        return Err(VerifyPilotError::Rollback(hf_err(
            "HomefrontSiteNotFound",
            format!("Unknown Homefront site instance {instance_id}"),
        )));
    }
    let timeout_opt = {
        let rec = snap
            .dungeon_runtime
            .homefront_runtimes
            .get_mut(&instance_id)
            .expect("resolved above");
        if rec.completed || site_done {
            let needs_sync = !rec.completed || rec.despawn_at_sec == 0;
            let err = hf_err(
                "SiteAlreadyCompleted",
                format!("Homefront operation {instance_id} is already completed"),
            );
            if needs_sync {
                rec.completed = true;
                mark_homefront_finished_grace_in_snap(rec, now);
                return Err(VerifyPilotError::Commit(HomefrontPilotActionFailure {
                    err,
                    despawn: None,
                }));
            }
            return Err(VerifyPilotError::Rollback(err));
        }
        if rec.failed {
            let needs_grace = rec.despawn_at_sec == 0;
            let err = failed_site_err(rec);
            if needs_grace {
                mark_homefront_finished_grace_in_snap(rec, now);
                return Err(VerifyPilotError::Commit(HomefrontPilotActionFailure {
                    err,
                    despawn: None,
                }));
            }
            return Err(VerifyPilotError::Rollback(err));
        }
        if !rec.started || !rec.entered_pilots.contains_key(&char_id) {
            return Err(VerifyPilotError::Rollback(hf_err(
                "GateNotEntered",
                "Pilot must pass the Homefront acceleration gate first",
            )));
        }
        let eff_sim = super::pve_homefront_runtime::effective_elapsed_sim_secs(rec, cur_sim_opt);
        if rec.blueprint.time_limit_secs > 0
            && (eff_sim + 1e-9) >= rec.blueprint.time_limit_secs as f64
        {
            rec.elapsed_sim_secs = rec.blueprint.time_limit_secs as f64;
            Some((
                rec.solar_system_id,
                format!(
                    "Homefront {} exceeded {}-second operation timer",
                    rec.blueprint.dungeon_name, rec.blueprint.time_limit_secs
                ),
            ))
        } else {
            None
        }
    };
    if let Some((sys_id, reason)) = timeout_opt {
        let balls =
            mark_homefront_failed_and_cleanup_in_snap(snap, instance_id, now, reason.clone());
        return Err(VerifyPilotError::Commit(HomefrontPilotActionFailure {
            err: hf_err("OperationTimedOut", reason),
            despawn: Some((sys_id, balls)),
        }));
    }
    Ok(snap
        .dungeon_runtime
        .homefront_runtimes
        .get_mut(&instance_id)
        .expect("resolved above"))
}

fn with_verified_active_pilot_outcome<F>(
    ctx: &ServerContext,
    session: &SessionState,
    instance_id: i64,
    f: F,
) -> Result<HomefrontRuntimeState, BridgeRpcError>
where
    F: FnOnce(&mut WorldStateSnapshot, i64, u64) -> Result<PilotActionOutcome, BridgeRpcError>,
{
    let (_, char_id) = ServerContext::require_character(session)?;
    let now = ctx.now_unix();
    let cur_sim_opt = peek_instance_sim_elapsed_secs(ctx, instance_id);
    let outcome = ctx.db.try_with_mut_snapshot(
        |snap| -> Result<PilotActionOutcome, BridgeRpcError> {
            match verify_active_pilot_and_timeout_in_snap(
                snap,
                &ctx.sde,
                char_id,
                instance_id,
                now,
                cur_sim_opt,
            ) {
                Ok(_) => {
                    let out = f(snap, char_id, now)?;
                    if let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&instance_id)
                    {
                        sanitize_homefront_runtime_record_floats(rec);
                    }
                    Ok(out)
                }
                Err(VerifyPilotError::Rollback(err)) => Err(err),
                Err(VerifyPilotError::Commit(failure)) => {
                    if let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&instance_id)
                    {
                        sanitize_homefront_runtime_record_floats(rec);
                    }
                    Ok(PilotActionOutcome::CommitFailure(failure))
                }
            }
        },
    )?;
    match outcome {
        PilotActionOutcome::Ok(state) => Ok(state),
        PilotActionOutcome::OkWithDespawn(state, despawn) => {
            if let Some((sys_id, balls)) = despawn {
                remove_extended_npcs_with_locks(&ctx.systems, sys_id, &balls);
                if let Some(sys_h) = ctx.systems.get_handle(sys_id) {
                    for bid in balls {
                        sys_h.try_remove_ball(bid);
                    }
                }
            }
            Ok(state)
        }
        PilotActionOutcome::CommitFailure(failure) => {
            if let Some((sys_id, balls)) = failure.despawn {
                despawn_homefront_balls_sync(ctx, sys_id, instance_id, &balls);
            }
            Err(failure.err)
        }
    }
}

/// Executes a verified active-pilot Homefront mutation inside `try_with_mut_snapshot`.
/// Any `Err` returned by `f` aborts the transaction and rolls back snapshot changes (`RT-42`).
fn with_verified_active_pilot<F>(
    ctx: &ServerContext,
    session: &SessionState,
    instance_id: i64,
    f: F,
) -> Result<HomefrontRuntimeState, BridgeRpcError>
where
    F: FnOnce(&mut WorldStateSnapshot, i64, u64) -> Result<HomefrontRuntimeState, BridgeRpcError>,
{
    with_verified_active_pilot_outcome(ctx, session, instance_id, |snap, char_id, now| {
        f(snap, char_id, now).map(PilotActionOutcome::Ok)
    })
}

pub(super) fn ensure_contribution_fields<'a>(
    contributions: &'a mut BTreeMap<i64, HomefrontContributionRecord>,
    next_entry_sequence: &mut u64,
    char_id: i64,
) -> &'a mut HomefrontContributionRecord {
    if !contributions.contains_key(&char_id) {
        *next_entry_sequence = next_entry_sequence.saturating_add(1);
        contributions.insert(
            char_id,
            HomefrontContributionRecord {
                character_id: char_id,
                entry_sequence: *next_entry_sequence,
                ..Default::default()
            },
        );
    }
    contributions.get_mut(&char_id).expect("inserted above")
}

fn ensure_contribution<'a>(
    rec: &'a mut HomefrontRuntimeRecord,
    char_id: i64,
) -> &'a mut HomefrontContributionRecord {
    ensure_contribution_fields(&mut rec.contributions, &mut rec.next_entry_sequence, char_id)
}

fn active_ship_id_for_pilot(snap: &WorldStateSnapshot, session: &SessionState, char_id: i64) -> Option<i64> {
    session
        .ship_id
        .or_else(|| snap.characters.get(&char_id).map(|c| c.active_ship_id))
}

/// Validates pilot has a fitted ONLINE mining module (`HiSlot0..7`, `group_id 54|464|483`)
/// OR a launched Mining Drone (`group_id == 101`) in space.
fn validate_pilot_mining_capability(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    _ship_type_id: TypeId,
) -> Result<(), BridgeRpcError> {
    let has_online_miner_module = ctx.db.with_snapshot(|snap| {
        let Some(ship_id) = active_ship_id_for_pilot(snap, session, char_id) else {
            return false;
        };
        snap.items.items_in_location(ship_id).any(|item| {
            (27..=34).contains(&(item.flag as u16))
                && snap.module_online_states.get(&item.item_id).copied() != Some(false)
                && ctx
                    .sde
                    .types
                    .get(&item.type_id)
                    .is_some_and(|t| matches!(t.group_id, 54 | 464 | 483))
        })
    });
    if has_online_miner_module {
        return Ok(());
    }
    let has_mining_drone = ctx
        .systems
        .all_active_drones()
        .into_iter()
        .any(|(_, d)| d.ball_id > 0 && d.owner_char_id == char_id && d.group_id == 101);
    if has_mining_drone {
        return Ok(());
    }
    Err(hf_err(
        "MiningModuleRequired",
        "Requires a fitted online Mining Laser / Strip Miner or launched Mining Drone",
    ))
}

/// Computes pilot's salvager module + Salvaging skill + salvage tackle rig bonus.
fn validate_pilot_salvage_capability(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
) -> Result<f64, BridgeRpcError> {
    let (mod_bonus_opt, skill_bonus, rig_bonus) = ctx.db.with_snapshot(|snap| {
        let ship_id = active_ship_id_for_pilot(snap, session, char_id).unwrap_or(0);
        let mod_bonus = snap
            .items
            .items_in_location(ship_id)
            .filter(|i| {
                (11..=34).contains(&(i.flag as u16))
                    && snap.module_online_states.get(&i.item_id).copied() != Some(false)
            })
            .filter_map(|i| ctx.sde.types.get(&i.type_id))
            .filter(|t| t.group_id == 1122 || t.default_attributes.contains_key(&902))
            .filter_map(|t| {
                t.default_attributes
                    .get(&902)
                    .copied()
                    .or_else(|| t.default_attributes.get(&901).copied())
            })
            .reduce(f64::max);

        let sk_map = snap.skills.get(&char_id);
        let lv = sk_map
            .and_then(|m| m.get(&25_863).or_else(|| m.get(&3_438)))
            .map(|s| s.level as f64)
            .unwrap_or(0.0);

        let r_bonus: f64 = snap
            .items
            .items_in_location(ship_id)
            .filter(|i| {
                matches!(
                    i.flag,
                    InventoryFlag::RigSlot0 | InventoryFlag::RigSlot1 | InventoryFlag::RigSlot2
                )
            })
            .filter_map(|i| ctx.sde.types.get(&i.type_id))
            .filter_map(|t| {
                t.default_attributes
                    .get(&901)
                    .copied()
                    .or_else(|| t.default_attributes.get(&902).copied())
            })
            .sum();

        (mod_bonus, 5.0 * lv, r_bonus)
    });

    let drone_bonus = if mod_bonus_opt.is_none() {
        ctx.systems
            .all_active_drones()
            .into_iter()
            .any(|(_, d)| d.ball_id > 0 && d.owner_char_id == char_id && d.type_id == 32_787)
            .then_some(3.0)
    } else {
        None
    };

    let base_bonus = mod_bonus_opt.or(drone_bonus).ok_or_else(|| {
        hf_err(
            "SalvagerModuleRequired",
            "Requires a fitted online Salvager module or launched Salvage Drone",
        )
    })?;
    let total_bonus = base_bonus + skill_bonus + rig_bonus;
    if total_bonus < HOMEFRONT_MIN_SALVAGE_BONUS_PCT {
        return Err(hf_err(
            "InsufficientSalvageBonus",
            format!(
                "Salvage Research wrecks require >= {HOMEFRONT_MIN_SALVAGE_BONUS_PCT:.0}% combined salvager/skill/rig access bonus (pilot has {total_bonus:.1}%)"
            ),
        ));
    }
    Ok(total_bonus)
}

fn validate_fitted_online_data_analyzer(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
) -> Result<(), BridgeRpcError> {
    resolve_fitted_analyzer_virus_stats(ctx, session, char_id, false)?;
    let has_online_data = ctx.db.with_snapshot(|snap| {
        let Some(ship_id) = active_ship_id_for_pilot(snap, session, char_id) else {
            return false;
        };
        snap.items.items_in_location(ship_id).any(|i| {
            (11..=34).contains(&(i.flag as u16))
                && snap.module_online_states.get(&i.item_id).copied() != Some(false)
                && ctx.sde.types.get(&i.type_id).is_some_and(|t| {
                    let is_relic = t.default_attributes.get(&183) == Some(&13_278.0)
                        || t.default_attributes.contains_key(&1331)
                        || t.name.contains("Relic");
                    (t.group_id == 538 || t.default_attributes.get(&1909).copied().unwrap_or(0.0) > 0.0)
                        && !is_relic
                })
        })
    });
    if !has_online_data {
        return Err(hf_err(
            "AnalyzerModuleOffline",
            "Fitted Data Analyzer must be online",
        ));
    }
    Ok(())
}

/// Records fleet DPS and Logistics contribution for any Homefront archetype.
pub fn record_homefront_combat_and_logistics(
    ctx: &ServerContext,
    session: &SessionState,
    instance_id: i64,
    damage_dealt: f64,
    repair_hp: f64,
) -> Result<HomefrontRuntimeState, BridgeRpcError> {
    validate_finite_non_negative("damage_dealt", damage_dealt)?;
    validate_finite_non_negative("repair_hp", repair_hp)?;
    with_verified_active_pilot(ctx, session, instance_id, |snap, char_id, _| {
        let rec = snap
            .dungeon_runtime
            .homefront_runtimes
            .get_mut(&instance_id)
            .ok_or_else(|| hf_err("HomefrontSiteNotFound", "Site missing"))?;
        let c = ensure_contribution(rec, char_id);
        c.damage_dealt += damage_dealt;
        c.repair_hp += repair_hp;
        Ok(record_to_runtime_state(rec))
    })
}

/// Raid archetype step: requires tackling the industrial hauler (`applied_tackle == true`); untackled
/// haulers warp off (`TargetEscaped` persisted in DB BEFORE returning `Err`).
pub fn raid_tackle_and_destroy_hauler(
    ctx: &ServerContext,
    session: &SessionState,
    instance_id: i64,
    applied_tackle: bool,
    damage_dealt: f64,
) -> Result<HomefrontRuntimeState, BridgeRpcError> {
    validate_finite_non_negative("damage_dealt", damage_dealt)?;
    with_verified_active_pilot_outcome(ctx, session, instance_id, |snap, char_id, _| {
        let next_entity_id = &mut snap.next_entity_id;
        let rec = snap
            .dungeon_runtime
            .homefront_runtimes
            .get_mut(&instance_id)
            .ok_or_else(|| hf_err("HomefrontSiteNotFound", "Site missing"))?;
        let rec_sys_id = rec.solar_system_id;
        let old_hauler_id;
        let spawned_ball_ids = &mut rec.spawned_ball_ids;
        match &mut rec.progress {
            HomefrontProgressRecord::Raid {
                haulers_spawned,
                haulers_destroyed,
                haulers_escaped,
                active_hauler_ball_id,
                active_hauler_tackled,
                cargo_dropped,
                required_deliveries,
                ..
            } => {
                old_hauler_id = *active_hauler_ball_id;
                if let Some(old_hid) = old_hauler_id {
                    spawned_ball_ids.retain(|&id| id != old_hid);
                }
                if !applied_tackle {
                    *haulers_escaped = haulers_escaped.saturating_add(1);
                    *active_hauler_tackled = false;
                    *haulers_spawned = haulers_spawned.saturating_add(1);
                    // Allocate replacement Raid hauler ball IDs monotonically from `next_entity_id`
                    // so repeated escapes never overflow a fixed per-site stride into sibling site
                    // balls or duplicate an ID once `haulers_spawned` saturates at `u8::MAX`.
                    *next_entity_id += 1;
                    let new_hid = *next_entity_id;
                    *active_hauler_ball_id = Some(new_hid);
                    if !spawned_ball_ids.contains(&new_hid) {
                        spawned_ball_ids.push(new_hid);
                    }
                    return Ok(PilotActionOutcome::CommitFailure(
                        HomefrontPilotActionFailure {
                            err: hf_err(
                                "TargetEscaped",
                                "Untackled Raid industrial hauler warped out without dropping cargo",
                            ),
                            despawn: old_hauler_id.map(|old_hid| (rec_sys_id, vec![old_hid])),
                        },
                    ));
                }
                *active_hauler_tackled = true;
                *haulers_destroyed = haulers_destroyed.saturating_add(1);
                *cargo_dropped = cargo_dropped.saturating_add(1);
                if *haulers_destroyed < *required_deliveries {
                    *haulers_spawned = haulers_spawned.saturating_add(1);
                    *next_entity_id += 1;
                    let new_hid = *next_entity_id;
                    *active_hauler_ball_id = Some(new_hid);
                    *active_hauler_tackled = false;
                    if !spawned_ball_ids.contains(&new_hid) {
                        spawned_ball_ids.push(new_hid);
                    }
                } else {
                    *active_hauler_ball_id = None;
                }
            }
            _ => {
                return Err(hf_err(
                    "InvalidArchetypeAction",
                    "Hauler tackle/kill applies only to Raid operations",
                ));
            }
        }
        let c = ensure_contribution(rec, char_id);
        c.damage_dealt += damage_dealt;
        c.objective_actions += 1;
        Ok(PilotActionOutcome::OkWithDespawn(
            record_to_runtime_state(rec),
            old_hauler_id.map(|old_hid| (rec_sys_id, vec![old_hid])),
        ))
    })
}

/// Raid archetype cargo delivery step: enforces ship cargo capacity `>= 3,500 m3`.
pub fn raid_deliver_cargo_to_freighter(
    ctx: &ServerContext,
    session: &SessionState,
    instance_id: i64,
) -> Result<HomefrontRuntimeState, BridgeRpcError> {
    with_verified_active_pilot(ctx, session, instance_id, |snap, char_id, _| {
        let ship_id = active_ship_id_for_pilot(snap, session, char_id);
        let ship_tid = ship_id
            .and_then(|sid| snap.items.get(&sid))
            .map(|i| i.type_id)
            .ok_or_else(|| {
                hf_err("NoActiveShip", "Pilot must be piloting a ship to deliver Raid cargo")
            })?;
        let ship_type = ctx.sde.types.get(&ship_tid).ok_or_else(|| {
            hf_err("UnknownShipType", format!("Unknown ship type {ship_tid}"))
        })?;
        let fleet_hangar = ship_type.default_attributes.get(&912).copied().unwrap_or(0.0);
        let general_fleet = ship_type.default_attributes.get(&1559).copied().unwrap_or(0.0);
        let eff_cargo = ship_type.capacity.max(fleet_hangar).max(general_fleet);
        if eff_cargo < HOMEFRONT_RAID_CARGO_VOLUME_M3 {
            return Err(hf_err(
                "CargoCapacityTooSmall",
                format!(
                    "{} has {eff_cargo:.0} m3 hold (< {HOMEFRONT_RAID_CARGO_VOLUME_M3:.0} m3 Raid crate); bring a T1 Hauler/Squall",
                    ship_type.name
                ),
            ));
        }

        let rec = snap
            .dungeon_runtime
            .homefront_runtimes
            .get_mut(&instance_id)
            .ok_or_else(|| hf_err("HomefrontSiteNotFound", "Site missing"))?;
        match &mut rec.progress {
            HomefrontProgressRecord::Raid {
                cargo_dropped,
                cargo_delivered,
                required_deliveries,
                ..
            } => {
                if *cargo_delivered >= *cargo_dropped {
                    return Err(hf_err(
                        "NoCargoAvailable",
                        "No dropped Raid hauler cargo crate available to deliver",
                    ));
                }
                if *cargo_delivered < *required_deliveries {
                    *cargo_delivered = cargo_delivered.saturating_add(1);
                }
            }
            _ => {
                return Err(hf_err(
                    "InvalidArchetypeAction",
                    "Cargo delivery applies only to Raid operations",
                ));
            }
        }
        let c = ensure_contribution(rec, char_id);
        c.cargo_delivered += 1;
        Ok(record_to_runtime_state(rec))
    })
}

/// Emergency Aid archetype defense step (`repair_hp` vs `incoming_hostile_damage` over `elapsed_secs`).
pub fn emergency_aid_advance_defense(
    ctx: &ServerContext,
    session: &SessionState,
    instance_id: i64,
    repair_hp: f64,
    incoming_hostile_damage: f64,
    elapsed_secs: u64,
) -> Result<HomefrontRuntimeState, BridgeRpcError> {
    validate_finite_non_negative("repair_hp", repair_hp)?;
    validate_finite_non_negative("incoming_hostile_damage", incoming_hostile_damage)?;
    let mut sync_ballpark_hp: Option<(SolarSystemId, i64, f64)> = None;
    let out = with_verified_active_pilot_outcome(ctx, session, instance_id, |snap, char_id, now| {
        let mut defense_failed = false;
        let sys_id;
        {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&instance_id)
                .ok_or_else(|| hf_err("HomefrontSiteNotFound", "Site missing"))?;
            sys_id = rec.solar_system_id;
            match &mut rec.progress {
                HomefrontProgressRecord::EmergencyAid {
                    protectee_ball_id,
                    protectee_hp,
                    protectee_max_hp,
                    survival_elapsed_secs,
                    required_survival_secs,
                    waves_repelled,
                    ..
                } => {
                    let max_hp = sanitize_non_negative_f64(*protectee_max_hp, 120_000.0).max(1.0);
                    let next_hp = sanitize_clamped_f64(
                        *protectee_hp - incoming_hostile_damage + repair_hp,
                        0.0,
                        max_hp,
                        0.0,
                    );
                    *protectee_hp = next_hp;
                    if next_hp <= 0.0 {
                        defense_failed = true;
                    } else {
                        sync_ballpark_hp = Some((sys_id, *protectee_ball_id, next_hp));
                        *survival_elapsed_secs = survival_elapsed_secs
                            .saturating_add(elapsed_secs)
                            .min(*required_survival_secs);
                        let wave_stage = (*survival_elapsed_secs / 200).min(3) as u8;
                        *waves_repelled = (*waves_repelled).max(wave_stage);
                    }
                }
                _ => {
                    return Err(hf_err(
                        "InvalidArchetypeAction",
                        "Protectee defense applies only to Emergency Aid operations",
                    ));
                }
            }
            if !defense_failed {
                let c = ensure_contribution(rec, char_id);
                c.repair_hp += repair_hp;
                c.objective_actions += 1;
                return Ok(PilotActionOutcome::Ok(record_to_runtime_state(rec)));
            }
        }
        let balls = mark_homefront_failed_and_cleanup_in_snap(
            snap,
            instance_id,
            now,
            "Emergency Aid allied vessel was destroyed",
        );
        Ok(PilotActionOutcome::CommitFailure(
            HomefrontPilotActionFailure {
                err: hf_err(
                    "OperationFailed",
                    "Emergency Aid allied vessel was destroyed",
                ),
                despawn: Some((sys_id, balls)),
            },
        ))
    })?;
    if let Some((sys_id, protectee_ball_id, next_hp)) = sync_ballpark_hp {
        if let Some(sys_h) = ctx.systems.get_handle(sys_id) {
            let layer = next_hp / 3.0;
            let _ = sys_h.try_update_combat_state(protectee_ball_id, move |cs| {
                cs.shield_hp = layer.min(cs.max_shield_hp);
                cs.armor_hp = layer.min(cs.max_armor_hp);
                cs.structure_hp = layer.min(cs.max_structure_hp);
            });
        }
    }
    Ok(out)
}

/// Metaliminal Meteoroid mining step: requires fitted online mining laser or launched mining drone.
pub fn metaliminal_mine_mutanite(
    ctx: &ServerContext,
    session: &SessionState,
    instance_id: i64,
    yield_units: u32,
    residue_units: u32,
) -> Result<HomefrontRuntimeState, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let ship_tid = ctx
        .db
        .with_snapshot(|snap| {
            active_ship_id_for_pilot(snap, session, char_id)
                .and_then(|sid| snap.items.get(&sid))
                .map(|i| i.type_id)
        })
        .ok_or_else(|| hf_err("NoActiveShip", "Pilot must be piloting a ship"))?;
    validate_pilot_mining_capability(ctx, session, char_id, ship_tid)?;

    with_verified_active_pilot(ctx, session, instance_id, |snap, char_id, _| {
        let rec = snap
            .dungeon_runtime
            .homefront_runtimes
            .get_mut(&instance_id)
            .ok_or_else(|| hf_err("HomefrontSiteNotFound", "Site missing"))?;
        let mined_actual;
        match &mut rec.progress {
            HomefrontProgressRecord::MetaliminalMeteoroid {
                remaining_units,
                total_residue_units,
                ore_mined_by_fleet,
                ..
            } => {
                mined_actual = yield_units.min(*remaining_units);
                *remaining_units -= mined_actual;
                let res_actual = residue_units.min(*remaining_units);
                *remaining_units -= res_actual;
                *ore_mined_by_fleet += mined_actual;
                *total_residue_units += res_actual;
            }
            _ => {
                return Err(hf_err(
                    "InvalidArchetypeAction",
                    "Mutanite asteroid mining applies only to Metaliminal Meteoroid operations",
                ));
            }
        }
        let c = ensure_contribution(rec, char_id);
        c.ore_mined_units += mined_actual;
        Ok(record_to_runtime_state(rec))
    })
}

/// Dread Assault capacitor transfer step (capped by Siege lockout when already sieged).
pub fn dread_assault_transfer_capacitor(
    ctx: &ServerContext,
    session: &SessionState,
    instance_id: i64,
    cap_transferred_gj: f64,
    hostile_neut_drain_gj: f64,
) -> Result<HomefrontRuntimeState, BridgeRpcError> {
    validate_finite_non_negative("cap_transferred_gj", cap_transferred_gj)?;
    validate_finite_non_negative("hostile_neut_drain_gj", hostile_neut_drain_gj)?;
    let mut sync_dread_cap: Option<(SolarSystemId, i64, f64)> = None;
    let out = with_verified_active_pilot(ctx, session, instance_id, |snap, char_id, _| {
        let rec = snap
            .dungeon_runtime
            .homefront_runtimes
            .get_mut(&instance_id)
            .ok_or_else(|| hf_err("HomefrontSiteNotFound", "Site missing"))?;
        let sys_id = rec.solar_system_id;
        match &mut rec.progress {
            HomefrontProgressRecord::DreadAssault {
                dread_ball_id,
                capacitor_gj,
                capacitor_target_gj,
                in_siege_mode,
                siege_remaining_secs,
                ..
            } => {
                if *in_siege_mode {
                    return Err(hf_err(
                        "DreadInSiegeMode",
                        "Allied Dreadnought cannot receive remote capacitor while Siege is active",
                    ));
                }
                let target = sanitize_non_negative_f64(*capacitor_target_gj, 30_000.0).max(1.0);
                *capacitor_gj = sanitize_clamped_f64(
                    *capacitor_gj + cap_transferred_gj - hostile_neut_drain_gj,
                    0.0,
                    target,
                    0.0,
                );
                sync_dread_cap = Some((sys_id, *dread_ball_id, *capacitor_gj));
                if *capacitor_gj >= target {
                    *in_siege_mode = true;
                    *siege_remaining_secs = 90;
                }
            }
            _ => {
                return Err(hf_err(
                    "InvalidArchetypeAction",
                    "Dreadnought capacitor transfer applies only to Dread Assault operations",
                ));
            }
        }
        let c = ensure_contribution(rec, char_id);
        c.cap_transferred += cap_transferred_gj;
        c.objective_actions += 1;
        Ok(record_to_runtime_state(rec))
    })?;
    if let Some((sys_id, dread_ball_id, cap)) = sync_dread_cap {
        if let Some(sys_h) = ctx.systems.get_handle(sys_id) {
            let _ = sys_h.try_update_combat_state(dread_ball_id, move |cs| {
                cs.capacitor = cap.clamp(0.0, cs.max_capacitor.max(cap));
            });
        }
    }
    Ok(out)
}

/// Dread Assault Siege volley progression step (`90s` Siege cycle destroys 1/3 of enemy base HP).
pub fn dread_assault_advance_siege(
    ctx: &ServerContext,
    session: &SessionState,
    instance_id: i64,
    elapsed_secs: u64,
) -> Result<HomefrontRuntimeState, BridgeRpcError> {
    let mut reset_dread_cap: Option<(SolarSystemId, i64)> = None;
    let out = with_verified_active_pilot(ctx, session, instance_id, |snap, _, _| {
        let rec = snap
            .dungeon_runtime
            .homefront_runtimes
            .get_mut(&instance_id)
            .ok_or_else(|| hf_err("HomefrontSiteNotFound", "Site missing"))?;
        let sys_id = rec.solar_system_id;
        match &mut rec.progress {
            HomefrontProgressRecord::DreadAssault {
                dread_ball_id,
                capacitor_gj,
                siege_cycles_completed,
                target_siege_cycles,
                in_siege_mode,
                siege_remaining_secs,
                enemy_base_hp,
                enemy_base_max_hp,
                ..
            } => {
                if !*in_siege_mode {
                    return Err(hf_err(
                        "DreadNotInSiegeMode",
                        "Transfer capacitor to target before Dreadnought enters Siege cycle",
                    ));
                }
                if elapsed_secs >= *siege_remaining_secs {
                    *siege_remaining_secs = 0;
                    *in_siege_mode = false;
                    *capacitor_gj = 0.0;
                    reset_dread_cap = Some((sys_id, *dread_ball_id));
                    *siege_cycles_completed = siege_cycles_completed.saturating_add(1);
                    let max_hp = sanitize_non_negative_f64(*enemy_base_max_hp, 600_000.0).max(1.0);
                    let chunk = max_hp / f64::from((*target_siege_cycles).max(1));
                    *enemy_base_hp = sanitize_clamped_f64(*enemy_base_hp - chunk, 0.0, max_hp, 0.0);
                } else {
                    *siege_remaining_secs -= elapsed_secs;
                }
            }
            _ => {
                return Err(hf_err(
                    "InvalidArchetypeAction",
                    "Siege advancement applies only to Dread Assault operations",
                ));
            }
        }
        Ok(record_to_runtime_state(rec))
    })?;
    if let Some((sys_id, dread_ball_id)) = reset_dread_cap {
        if let Some(sys_h) = ctx.systems.get_handle(sys_id) {
            let _ = sys_h.try_update_combat_state(dread_ball_id, |cs| {
                cs.capacitor = 0.0;
            });
        }
    }
    Ok(out)
}

fn aar_wave_duration_secs(wave: u8) -> u64 {
    match wave {
        1..=3 => 180,
        4..=6 => 150,
        _ => 120,
    }
}

/// Abyssal Artifact Recovery wave progression: clears Mutanite (`12 x 27 = 324` units/wave); clears
/// the warp bubble immediately when `mutanite_units_remaining == 0` regardless of hostiles.
pub async fn abyssal_clear_wave(
    ctx: &ServerContext,
    session: &SessionState,
    instance_id: i64,
    mined_units: u32,
    hostile_damage: f64,
    recover_cache: bool,
) -> Result<HomefrontRuntimeState, BridgeRpcError> {
    validate_finite_non_negative("hostile_damage", hostile_damage)?;
    let (_, char_id) = ServerContext::require_character(session)?;
    if mined_units > 0 {
        let ship_tid = ctx
            .db
            .with_snapshot(|snap| {
                active_ship_id_for_pilot(snap, session, char_id)
                    .and_then(|sid| snap.items.get(&sid))
                    .map(|i| i.type_id)
            })
            .ok_or_else(|| {
                hf_err(
                    "NoActiveShip",
                    "Pilot must be piloting a ship to mine Admixti Mutanite",
                )
            })?;
        validate_pilot_mining_capability(ctx, session, char_id, ship_tid)?;
    }

    let now = ctx.now_unix();
    let cur_sim_opt = peek_instance_sim_elapsed_secs(ctx, instance_id);
    enum AarWaveOutcome {
        Ok {
            state: HomefrontRuntimeState,
            sys_id: SolarSystemId,
            site_pos: DVec3,
            disperse_bubble: bool,
            respawn_bubble: bool,
        },
        CommitFailure(HomefrontPilotActionFailure),
    }

    let aar_res = ctx.db.tx(
        "homefront_abyssal_clear_wave",
        |tx| -> Result<AarWaveOutcome, BridgeRpcError> {
            let mut cleared_wave_opt: Option<u8> = None;
            let mut disperse_bubble = false;
            let mut respawn_bubble = false;
            let (sys_id_out, site_pos_out) = {
                let rec = match verify_active_pilot_and_timeout_in_snap(
                    tx.snap,
                    &ctx.sde,
                    char_id,
                    instance_id,
                    now,
                    cur_sim_opt,
                ) {
                    Ok(rec) => rec,
                    Err(VerifyPilotError::Rollback(err)) => return Err(err),
                    Err(VerifyPilotError::Commit(failure)) => {
                        return Ok(AarWaveOutcome::CommitFailure(failure));
                    }
                };
                if !matches!(
                    rec.progress,
                    HomefrontProgressRecord::AbyssalArtifactRecovery { .. }
                ) {
                    return Err(hf_err(
                        "InvalidArchetypeAction",
                        "Abyssal wave progression applies only to Abyssal Artifact Recovery",
                    ));
                }
                let sys_id_out = rec.solar_system_id;
                let site_pos_out = DVec3::from_array(rec.pocket_position);
                let c = ensure_contribution(rec, char_id);
                c.ore_mined_units += mined_units;
                c.damage_dealt += hostile_damage;
                if recover_cache {
                    c.objective_actions += 1;
                }
                if let HomefrontProgressRecord::AbyssalArtifactRecovery {
                    current_wave,
                    total_waves,
                    mutanite_units_remaining,
                    wave_hostiles_remaining,
                    warp_bubble_active,
                    caches_recovered,
                    wave_time_remaining_secs,
                    evacuation_active,
                    extraction_window_secs,
                    ..
                } = &mut rec.progress
                {
                    *mutanite_units_remaining =
                        mutanite_units_remaining.saturating_sub(mined_units);
                    if *mutanite_units_remaining == 0 && *warp_bubble_active {
                        *warp_bubble_active = false;
                        disperse_bubble = true;
                    }
                    if hostile_damage >= HOMEFRONT_MIN_SKILL_CONTRIBUTION {
                        *wave_hostiles_remaining = 0;
                    }
                    if recover_cache {
                        *caches_recovered += 1;
                    }
                    if *mutanite_units_remaining == 0 && *wave_hostiles_remaining == 0 {
                        cleared_wave_opt = Some(*current_wave);
                        if *current_wave < *total_waves {
                            *current_wave += 1;
                            *mutanite_units_remaining = (HOMEFRONT_AAR_ROCKS_PER_WAVE as u32)
                                * HOMEFRONT_AAR_UNITS_PER_ROCK;
                            *wave_hostiles_remaining = 3 + *current_wave / 2;
                            *wave_time_remaining_secs = aar_wave_duration_secs(*current_wave);
                            *warp_bubble_active = true;
                            respawn_bubble = true;
                        } else {
                            *evacuation_active = true;
                            *extraction_window_secs = 60;
                        }
                    }
                }
                sanitize_homefront_runtime_record_floats(rec);
                (sys_id_out, site_pos_out)
            };
            if let Some(wave_num) = cleared_wave_opt {
                let _ = pay_aar_wave_in_tx(tx.snap, tx.effects, instance_id, wave_num);
            }
            let Some(state_out) = tx
                .snap
                .dungeon_runtime
                .homefront_runtimes
                .get(&instance_id)
                .map(record_to_runtime_state)
            else {
                return Err(hf_err("HomefrontSiteNotFound", "Site missing"));
            };
            Ok(AarWaveOutcome::Ok {
                state: state_out,
                sys_id: sys_id_out,
                site_pos: site_pos_out,
                disperse_bubble,
                respawn_bubble,
            })
        },
    )?;

    let (state, sys_id_out, site_pos_out, disperse_bubble, respawn_bubble) = match aar_res {
        AarWaveOutcome::Ok {
            state,
            sys_id,
            site_pos,
            disperse_bubble,
            respawn_bubble,
        } => (state, sys_id, site_pos, disperse_bubble, respawn_bubble),
        AarWaveOutcome::CommitFailure(failure) => {
            if let Some((despawn_sys_id, balls)) = failure.despawn {
                despawn_homefront_balls_sync(ctx, despawn_sys_id, instance_id, &balls);
            }
            return Err(failure.err);
        }
    };

    if sys_id_out > 0 {
        if let Some(sys_h) = ctx.systems.get_handle(sys_id_out) {
            let bubble_id = aar_warp_bubble_id(instance_id);
            if disperse_bubble {
                let _ = sys_h.remove_warp_bubble(bubble_id).await;
            }
            if respawn_bubble {
                let _ = sys_h
                    .add_warp_bubble(bubble_id, site_pos_out, 150_000.0)
                    .await;
            }
        }
    }
    Ok(state)
}

/// Suspicious Signal array hack: requires fitted online Data Analyzer and sets a `90s`
/// vulnerability window when all 3 arrays are hacked (`is_tethered = false` in `Ballpark`).
pub fn suspicious_signal_hack_array(
    ctx: &ServerContext,
    session: &SessionState,
    instance_id: i64,
    array_index: usize,
) -> Result<HomefrontRuntimeState, BridgeRpcError> {
    if array_index >= 3 {
        return Err(hf_err(
            "InvalidArrayIndex",
            format!("Suspicious Signal array index must be 0..3, got {array_index}"),
        ));
    }
    let (_, char_id) = ServerContext::require_character(session)?;
    validate_fitted_online_data_analyzer(ctx, session, char_id)?;

    let mut clear_relay_tether: Option<(SolarSystemId, i64)> = None;
    let out = with_verified_active_pilot(ctx, session, instance_id, |snap, char_id, _| {
        let rec = snap
            .dungeon_runtime
            .homefront_runtimes
            .get_mut(&instance_id)
            .ok_or_else(|| hf_err("HomefrontSiteNotFound", "Site missing"))?;
        let sys_id = rec.solar_system_id;
        match &mut rec.progress {
            HomefrontProgressRecord::SuspiciousSignal {
                relay_ball_id,
                arrays_hacked,
                vulnerability_window_secs,
                ..
            } => {
                arrays_hacked[array_index] = true;
                if arrays_hacked.iter().all(|&h| h) {
                    *vulnerability_window_secs = HOMEFRONT_SIGNAL_VULN_WINDOW_SECS;
                    clear_relay_tether = Some((sys_id, *relay_ball_id));
                }
            }
            _ => {
                return Err(hf_err(
                    "InvalidArchetypeAction",
                    "Array hacking applies only to Suspicious Signal operations",
                ));
            }
        }
        let c = ensure_contribution(rec, char_id);
        c.arrays_hacked += 1;
        Ok(record_to_runtime_state(rec))
    })?;

    if let Some((sys_id, relay_id)) = clear_relay_tether {
        set_homefront_relay_tethered(ctx, sys_id, relay_id, false);
    }
    Ok(out)
}

/// Suspicious Signal relay attack: rejects damage while `vulnerability_window_secs == 0`, re-arms
/// all 3 arrays and restores `is_tethered = true` if the 90s window expires before relay death.
pub fn suspicious_signal_attack_relay(
    ctx: &ServerContext,
    session: &SessionState,
    instance_id: i64,
    damage: f64,
    elapsed_secs: u64,
) -> Result<HomefrontRuntimeState, BridgeRpcError> {
    validate_finite_non_negative("damage", damage)?;
    let mut retether_relay: Option<(SolarSystemId, i64)> = None;
    let out = with_verified_active_pilot(ctx, session, instance_id, |snap, char_id, _| {
        let rec = snap
            .dungeon_runtime
            .homefront_runtimes
            .get_mut(&instance_id)
            .ok_or_else(|| hf_err("HomefrontSiteNotFound", "Site missing"))?;
        let sys_id = rec.solar_system_id;
        match &mut rec.progress {
            HomefrontProgressRecord::SuspiciousSignal {
                relay_ball_id,
                arrays_hacked,
                vulnerability_window_secs,
                relay_hp,
                ..
            } => {
                if !arrays_hacked.iter().all(|&h| h) || *vulnerability_window_secs == 0 {
                    return Err(hf_err(
                        "StructureInvulnerable",
                        "Relay structure is invulnerable until all 3 Data Arrays are hacked",
                    ));
                }
                *relay_hp = (*relay_hp - damage).max(0.0);
                if *relay_hp > 0.0 && elapsed_secs >= *vulnerability_window_secs {
                    *vulnerability_window_secs = 0;
                    *arrays_hacked = [false; 3];
                    retether_relay = Some((sys_id, *relay_ball_id));
                } else {
                    *vulnerability_window_secs =
                        vulnerability_window_secs.saturating_sub(elapsed_secs);
                }
            }
            _ => {
                return Err(hf_err(
                    "InvalidArchetypeAction",
                    "Relay attack applies only to Suspicious Signal operations",
                ));
            }
        }
        let c = ensure_contribution(rec, char_id);
        c.damage_dealt += damage;
        Ok(record_to_runtime_state(rec))
    })?;

    if let Some((sys_id, relay_id)) = retether_relay {
        set_homefront_relay_tethered(ctx, sys_id, relay_id, true);
    }
    Ok(out)
}

/// Salvage Research processing step: enforces online Salvager/Drone AND `>= 20%` combined access bonus.
pub fn salvage_research_process_wreck(
    ctx: &ServerContext,
    session: &SessionState,
    instance_id: i64,
    wrecks_count: u8,
    activate_werpost: bool,
) -> Result<HomefrontRuntimeState, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    if wrecks_count > 0 {
        validate_pilot_salvage_capability(ctx, session, char_id)?;
    }
    if activate_werpost {
        validate_fitted_online_data_analyzer(ctx, session, char_id)?;
    }
    with_verified_active_pilot_outcome(ctx, session, instance_id, |snap, char_id, _| {
        let (sys_id, drained_wrecks, state) = {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&instance_id)
                .ok_or_else(|| hf_err("HomefrontSiteNotFound", "Site missing"))?;
            let sys_id = rec.solar_system_id;
            let drained_wrecks: Vec<i64>;
            let delta;
            match &mut rec.progress {
                HomefrontProgressRecord::SalvageResearch {
                    wreck_ball_ids,
                    wrecks_salvaged,
                    total_wrecks,
                    werpost_activated,
                    ..
                } => {
                    delta = wrecks_count.min(total_wrecks.saturating_sub(*wrecks_salvaged));
                    *wrecks_salvaged = wrecks_salvaged.saturating_add(delta);
                    let drop_n = usize::from(delta).min(wreck_ball_ids.len());
                    drained_wrecks = wreck_ball_ids.drain(0..drop_n).collect();
                    if activate_werpost {
                        *werpost_activated = true;
                    }
                }
                _ => {
                    return Err(hf_err(
                        "InvalidArchetypeAction",
                        "Wreck salvage applies only to Salvage Research operations",
                    ));
                }
            }
            if !drained_wrecks.is_empty() {
                rec.spawned_ball_ids
                    .retain(|id| !drained_wrecks.contains(id));
            }
            let c = ensure_contribution(rec, char_id);
            c.objective_actions += u32::from(delta);
            if activate_werpost {
                c.arrays_hacked += 1;
            }
            (sys_id, drained_wrecks, record_to_runtime_state(rec))
        };
        for &wid in &drained_wrecks {
            snap.remove_system_cleanup_item(wid);
            snap.sp6_lifecycle.space_object_meta.remove(&wid);
        }
        Ok(PilotActionOutcome::OkWithDespawn(
            state,
            (!drained_wrecks.is_empty()).then_some((sys_id, drained_wrecks)),
        ))
    })
}

/// Stabilize Rift neutralizer step: requires all 5 Destabilizing Arrays `< 20%` capacitor held continuously.
pub fn stabilize_rift_neutralize_arrays(
    ctx: &ServerContext,
    session: &SessionState,
    instance_id: i64,
    array_cap_drain: [f64; 5],
    elapsed_secs: u64,
) -> Result<HomefrontRuntimeState, BridgeRpcError> {
    for (i, &v) in array_cap_drain.iter().enumerate() {
        validate_finite_unit_fraction(&format!("array_cap_drain[{i}]"), v)?;
    }
    let mut sync_rift_caps: Option<(SolarSystemId, Vec<(i64, f64)>)> = None;
    let out = with_verified_active_pilot(ctx, session, instance_id, |snap, char_id, _| {
        let rec = snap
            .dungeon_runtime
            .homefront_runtimes
            .get_mut(&instance_id)
            .ok_or_else(|| hf_err("HomefrontSiteNotFound", "Site missing"))?;
        let sys_id = rec.solar_system_id;
        let mut drained_any = false;
        match &mut rec.progress {
            HomefrontProgressRecord::StabilizeRift {
                array_ball_ids,
                arrays_cap_pct,
                held_low_secs,
                required_hold_secs,
                ..
            } => {
                for (pct, drain) in arrays_cap_pct.iter_mut().zip(array_cap_drain.iter()) {
                    if *drain > 0.0 {
                        drained_any = true;
                    }
                    *pct = sanitize_clamped_f64(*pct - *drain, 0.0, 1.0, 1.0);
                }
                sync_rift_caps = Some((
                    sys_id,
                    array_ball_ids
                        .iter()
                        .copied()
                        .zip(arrays_cap_pct.iter().copied())
                        .collect(),
                ));
                if arrays_cap_pct.iter().all(|&p| p < 0.20) {
                    *held_low_secs = held_low_secs.saturating_add(elapsed_secs).min(*required_hold_secs);
                } else {
                    *held_low_secs = 0;
                }
            }
            _ => {
                return Err(hf_err(
                    "InvalidArchetypeAction",
                    "Array neutralization applies only to Stabilize Rift operations",
                ));
            }
        }
        let c = ensure_contribution(rec, char_id);
        let total_drain_pct: f64 = array_cap_drain.iter().copied().sum();
        c.cap_transferred += total_drain_pct * 500.0;
        if drained_any {
            c.objective_actions += 1;
        }
        Ok(record_to_runtime_state(rec))
    })?;
    if let Some((sys_id, pairs)) = sync_rift_caps {
        if let Some(sys_h) = ctx.systems.get_handle(sys_id) {
            for (aid, pct) in pairs {
                let _ = sys_h.try_update_combat_state(aid, move |cs| {
                    cs.capacitor = (pct * cs.max_capacitor).clamp(0.0, cs.max_capacitor);
                });
            }
        }
    }
    Ok(out)
}

/// Traffic Stop intercept step: persists collateral failure if `civilians_harmed >= 3`.
pub fn traffic_stop_scan_and_intercept(
    ctx: &ServerContext,
    session: &SessionState,
    instance_id: i64,
    smugglers_caught: u8,
    civilians_attacked: u8,
    damage_dealt: f64,
) -> Result<HomefrontRuntimeState, BridgeRpcError> {
    validate_finite_non_negative("damage_dealt", damage_dealt)?;
    with_verified_active_pilot_outcome(ctx, session, instance_id, |snap, char_id, now| {
        let mut collateral_failed = false;
        let sys_id;
        let (drained, ok_state) = {
            let rec = snap
                .dungeon_runtime
                .homefront_runtimes
                .get_mut(&instance_id)
                .ok_or_else(|| hf_err("HomefrontSiteNotFound", "Site missing"))?;
            sys_id = rec.solar_system_id;
            let drained = match &mut rec.progress {
                HomefrontProgressRecord::TrafficStop {
                    active_hauler_ball_ids,
                    smuggler_ball_ids,
                    smugglers_destroyed,
                    required_smugglers,
                    civilians_harmed,
                    ..
                } => {
                    let drain_count = usize::from(smugglers_caught).min(smuggler_ball_ids.len());
                    let drained: Vec<i64> = if drain_count > 0 {
                        let ids: Vec<i64> = smuggler_ball_ids.drain(..drain_count).collect();
                        active_hauler_ball_ids.retain(|id| !ids.contains(id));
                        ids
                    } else {
                        Vec::new()
                    };
                    *smugglers_destroyed = smugglers_destroyed
                        .saturating_add(smugglers_caught)
                        .min(*required_smugglers);
                    *civilians_harmed = civilians_harmed.saturating_add(civilians_attacked);
                    if *civilians_harmed >= 3 {
                        collateral_failed = true;
                    }
                    drained
                }
                _ => {
                    return Err(hf_err(
                        "InvalidArchetypeAction",
                        "Convoy interception applies only to Traffic Stop operations",
                    ));
                }
            };
            let ok_state = if !collateral_failed {
                if !drained.is_empty() {
                    rec.spawned_ball_ids.retain(|id| !drained.contains(id));
                }
                let c = ensure_contribution(rec, char_id);
                c.damage_dealt += damage_dealt;
                c.objective_actions += u32::from(smugglers_caught);
                Some(record_to_runtime_state(rec))
            } else {
                None
            };
            (drained, ok_state)
        };
        for &hid in &drained {
            remove_children_in_location_in_snap(snap, hid);
        }
        if let Some(state) = ok_state {
            return Ok(PilotActionOutcome::OkWithDespawn(
                state,
                (!drained.is_empty()).then_some((sys_id, drained)),
            ));
        }
        let mut balls = mark_homefront_failed_and_cleanup_in_snap(
            snap,
            instance_id,
            now,
            "Traffic Stop failed due to excessive civilian collateral damage",
        );
        for hid in drained {
            if !balls.contains(&hid) {
                balls.push(hid);
            }
        }
        Ok(PilotActionOutcome::CommitFailure(
            HomefrontPilotActionFailure {
                err: hf_err(
                    "OperationFailed",
                    "Traffic Stop failed: >= 3 civilian haulers harmed",
                ),
                despawn: Some((sys_id, balls)),
            },
        ))
    })
}

/// Unified space + NPC AI cleanup effects for every Homefront completion, failure, or despawn
/// path (`RT-25`).
pub(super) struct HomefrontTerminalEffects {
    pub solar_system_id: SolarSystemId,
    pub instance_id: i64,
    pub despawn_ball_ids: Vec<i64>,
}

/// Single applier for Homefront completion/failure space cleanup: removes every NPC AI entity from
/// `SystemRegistry` and despawns every space ball plus any AAR warp bubble (`RT-25`).
pub(super) fn apply_homefront_terminal_effects(
    systems: &SystemRegistry,
    fx: &HomefrontTerminalEffects,
) {
    remove_extended_npcs_with_locks(systems, fx.solar_system_id, &fx.despawn_ball_ids);
    let Some(sys_h) = systems.get_handle(fx.solar_system_id) else {
        return;
    };
    for bid in &fx.despawn_ball_ids {
        sys_h.try_remove_ball(*bid);
    }
    sys_h.try_remove_warp_bubble(aar_warp_bubble_id(fx.instance_id));
}

fn despawn_homefront_balls_db(
    systems: &SystemRegistry,
    sys_id: SolarSystemId,
    instance_id: i64,
    balls: &[i64],
) {
    apply_homefront_terminal_effects(
        systems,
        &HomefrontTerminalEffects {
            solar_system_id: sys_id,
            instance_id,
            despawn_ball_ids: balls.to_vec(),
        },
    );
}

pub(super) fn despawn_homefront_balls_sync(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    instance_id: i64,
    balls: &[i64],
) {
    despawn_homefront_balls_db(&ctx.systems, sys_id, instance_id, balls);
}

/// Credits ISK & LP payouts inside an active `WorldTx`, queuing `OnLPChange` via
/// `effects.notify_character` so EVERY completion path (kill-triggered and non-kill-triggered)
/// delivers `OnLPChange` atomically on SQLite `COMMIT` (`RT-25`).
///
/// Overflow protection (`RT-27`): ISK credits are explicitly capped to remaining `i64::MAX`
/// wallet headroom; a wallet journal entry is written ONLY for the exact positive amount actually
/// credited (never journaling uncredited overflow), and `OnLPChange` is queued ONLY when LP
/// actually increases.
fn credit_payouts_in_tx(
    snap: &mut WorldStateSnapshot,
    effects: &mut Effects,
    dname: &str,
    issuer_corp_id: i64,
    summary: &HomefrontFleetPayoutSummary,
    ratio_num: usize,
    ratio_den: usize,
) -> Vec<(HomefrontPilotPayout, IskCents, Option<(i64, i64, i64)>)> {
    let mut emitted = Vec::new();
    for payout in &summary.payouts {
        if !payout.eligible {
            continue;
        }
        let requested_cents = if ratio_num == ratio_den || ratio_den == 0 {
            payout.isk_cents
        } else {
            let scaled = (payout.isk_cents.raw_cents() as i128) * (ratio_num as i128)
                / (ratio_den as i128);
            IskCents::from_raw_cents(scaled as i64)
        };
        if let Some(ch) = snap.characters.get_mut(&payout.character_id) {
            let mut actual_credit = IskCents::ZERO;
            let mut new_bal = ch.balance;
            let mut lp_delta = None;
            if requested_cents.raw_cents() > 0 {
                // RT-27: Explicit headroom cap so balance overflow never writes a phantom journal
                // entry or emits a payout for uncredited ISK.
                let headroom = i64::MAX.saturating_sub(ch.balance.raw_cents()).max(0);
                let credit_raw = requested_cents.raw_cents().min(headroom);
                if credit_raw > 0 {
                    let credit_cents = IskCents::from_raw_cents(credit_raw);
                    if let Some(updated_bal) = ch.balance.checked_add(credit_cents) {
                        ch.balance = updated_bal;
                        new_bal = updated_bal;
                        actual_credit = credit_cents;
                    }
                }
            }
            if payout.lp > 0 {
                let before = ch.loyalty_points.get(&issuer_corp_id).copied().unwrap_or(0);
                let after = before.saturating_add(payout.lp);
                if after > before {
                    ch.loyalty_points.insert(issuer_corp_id, after);
                    lp_delta = Some((issuer_corp_id, before, after));
                    effects.notify_character(
                        payout.character_id,
                        OnLPChange::EVENT,
                        OnLPChange::DEFAULT_ID_TYPE,
                        typed_args_checked(OnLPChange {
                            change_type: "homefront_payout".into(),
                            issuer_corp_id,
                            lp_before: before,
                            lp_after: after,
                        }),
                    );
                }
            }
            if actual_credit.raw_cents() > 0 {
                snap.append_journal(
                    payout.character_id,
                    "CorporateRewardPayout",
                    actual_credit,
                    new_bal,
                    format!("Homefront Operation Payout ({dname})"),
                );
            }
            let mut adjusted = payout.clone();
            adjusted.isk_cents = actual_credit;
            adjusted.isk = actual_credit.raw_cents() / 100;
            emitted.push((adjusted, new_bal, lp_delta));
        }
    }
    emitted
}

type SettledPayoutRow = (HomefrontPilotPayout, IskCents, Option<(i64, i64, i64)>);

fn settle_homefront_completion_atomic_db(
    db: &WorldRepository,
    sde: &SdeRegistry,
    systems: &SystemRegistry,
    instance_id: i64,
    require_pilot_entered: Option<i64>,
) -> Result<(HomefrontFleetPayoutSummary, SolarSystemId, Vec<i64>, Vec<SettledPayoutRow>), BridgeRpcError> {
    enum SettleTxOutcome {
        Settled {
            summary: HomefrontFleetPayoutSummary,
            terminal_fx: HomefrontTerminalEffects,
            emitted: Vec<SettledPayoutRow>,
        },
        CommitErr(BridgeRpcError),
    }

    let now = db.clock().now_unix_secs();
    let tx_outcome = db.tx(
        "homefront_settle_completion",
        |tx| -> Result<SettleTxOutcome, BridgeRpcError> {
            let (snap, effects) = (&mut *tx.snap, &mut *tx.effects);
            let site_done = resolve_site_record_completed_in_snap(snap, instance_id);
            let (site_sys, base_isk, base_lp, opt_fleet, contributors) = {
                let Some(rec) = resolve_runtime_record_in_snap(snap, sde, instance_id) else {
                    return Err(hf_err(
                        "HomefrontSiteNotFound",
                        format!("Unknown Homefront site instance {instance_id}"),
                    ));
                };
                if rec.completed || site_done {
                    let needs_sync = !rec.completed || rec.despawn_at_sec == 0;
                    let err = hf_err(
                        "SiteAlreadyCompleted",
                        format!("Homefront operation {instance_id} is already completed"),
                    );
                    if needs_sync {
                        rec.completed = true;
                        mark_homefront_finished_grace_in_snap(rec, now);
                        return Ok(SettleTxOutcome::CommitErr(err));
                    }
                    return Err(err);
                }
                if rec.failed {
                    return Err(failed_site_err(rec));
                }
                if let Some(cid) = require_pilot_entered {
                    if !rec.started || !rec.entered_pilots.contains_key(&cid) {
                        return Err(hf_err(
                            "GateNotEntered",
                            "Pilot must pass the Homefront acceleration gate first",
                        ));
                    }
                }
                if !runtime_record_objective_complete(rec) {
                    return Err(hf_err(
                        "ObjectivesIncomplete",
                        format!(
                            "Cannot complete Homefront {:?} ({instance_id}): role objectives not yet satisfied",
                            rec.blueprint.archetype
                        ),
                    ));
                }
                let snap_ro: &WorldStateSnapshot = &*snap;
                let rec_ro = snap_ro
                    .dungeon_runtime
                    .homefront_runtimes
                    .get(&instance_id)
                    .expect("resolved above");
                let eligible_contribs: Vec<HomefrontParticipantContribution> = rec_ro
                    .contributions
                    .values()
                    .filter(|c| is_contributor_eligible_for_payout_in_snap(snap_ro, rec_ro, c.character_id))
                    .map(contrib_to_public)
                    .collect();
                (
                    rec_ro.solar_system_id,
                    rec_ro.blueprint.base_pilot_isk,
                    rec_ro.blueprint.base_pilot_lp,
                    rec_ro.blueprint.optimal_fleet_size,
                    eligible_contribs,
                )
            };
            let _ = site_sys;

            let mut summary = compute_homefront_fleet_payouts(
                base_isk,
                base_lp,
                opt_fleet,
                &contributors,
            );
            // RT-28: Manual pilot completion still rejects when no contributor met threshold;
            // live/tick completions (`require_pilot_entered.is_none()`) explicitly mark the site
            // completed with zero payout rather than returning an error that retries at 1 Hz.
            if summary.eligible_pilot_count == 0 && require_pilot_entered.is_some() {
                return Err(hf_err(
                    "NoEligibleContributors",
                    "No pilot met the minimum contribution threshold for Homefront payout",
                ));
            }

            let (sys_id, dname, issuer_corp, unpaid_num, unpaid_den) = {
                let rec = snap
                    .dungeon_runtime
                    .homefront_runtimes
                    .get_mut(&instance_id)
                    .ok_or_else(|| {
                        hf_err(
                            "HomefrontSiteNotFound",
                            format!("Unknown Homefront site instance {instance_id}"),
                        )
                    })?;

                // Abyssal Artifact Recovery pays exclusively per wave cleared live via `pay_aar_wave_in_tx`.
                let (unpaid_num, unpaid_den) = match &rec.progress {
                    HomefrontProgressRecord::AbyssalArtifactRecovery { .. } => (0, 1),
                    _ => (1, 1),
                };

                rec.completed = true;
                mark_homefront_finished_grace_in_snap(rec, now);
                sanitize_homefront_runtime_record_floats(rec);
                (
                    rec.solar_system_id,
                    rec.blueprint.dungeon_name.clone(),
                    i64::from(rec.blueprint.sovereign_faction_id),
                    unpaid_num,
                    unpaid_den,
                )
            };

            let emitted = credit_payouts_in_tx(
                snap,
                effects,
                &dname,
                issuer_corp,
                &summary,
                unpaid_num,
                unpaid_den,
            );
            // RT-27: For sites settled at completion (`unpaid_num > 0`), propagate headroom-capped
            // wallet credits back into `summary` so returned summaries and RPC totals never report
            // phantom uncredited ISK. AAR (`unpaid_num == 0`) keeps its cumulative wave summary.
            if unpaid_num > 0 {
                let mut total_fleet_cents_raw: i64 = 0;
                for p in &mut summary.payouts {
                    if !p.eligible {
                        continue;
                    }
                    if let Some((adj, _, _)) = emitted
                        .iter()
                        .find(|(row, _, _)| row.character_id == p.character_id)
                    {
                        p.isk_cents = adj.isk_cents;
                        p.isk = adj.isk;
                        total_fleet_cents_raw =
                            total_fleet_cents_raw.saturating_add(adj.isk_cents.raw_cents());
                    } else {
                        p.isk_cents = IskCents::ZERO;
                        p.isk = 0;
                    }
                }
                summary.total_fleet_isk_cents = IskCents::from_raw_cents(total_fleet_cents_raw);
                summary.total_fleet_isk = total_fleet_cents_raw / 100;
            }
            let rep_per_pilot = emitted
                .iter()
                .filter(|(p, _, _)| p.eligible)
                .map(|(p, _, _)| p.isk)
                .max()
                .unwrap_or(0);

            if let Some(list) = snap.pve_special_sites.homefront_sites.get_mut(&sys_id) {
                if let Some(srec) = list.iter_mut().find(|s| s.instance_id == instance_id) {
                    srec.completed = true;
                    srec.reward_paid_isk = rep_per_pilot;
                }
            }

            let balls = collect_and_cleanup_homefront_balls_in_snap(snap, instance_id);
            Ok(SettleTxOutcome::Settled {
                summary,
                terminal_fx: HomefrontTerminalEffects {
                    solar_system_id: sys_id,
                    instance_id,
                    despawn_ball_ids: balls,
                },
                emitted,
            })
        },
    )?;

    let (summary, terminal_fx, emitted) = match tx_outcome {
        SettleTxOutcome::Settled {
            summary,
            terminal_fx,
            emitted,
        } => (summary, terminal_fx, emitted),
        SettleTxOutcome::CommitErr(err) => return Err(err),
    };
    apply_homefront_terminal_effects(systems, &terminal_fx);
    Ok((
        summary,
        terminal_fx.solar_system_id,
        terminal_fx.despawn_ball_ids,
        emitted,
    ))
}

fn settle_homefront_completion_atomic_sync(
    ctx: &ServerContext,
    instance_id: i64,
    require_pilot_entered: Option<i64>,
) -> Result<(HomefrontFleetPayoutSummary, SolarSystemId, Vec<i64>, Vec<SettledPayoutRow>), BridgeRpcError> {
    settle_homefront_completion_atomic_db(
        &ctx.db,
        &ctx.sde,
        &ctx.systems,
        instance_id,
        require_pilot_entered,
    )
}

/// Verifies all multi-role operation objectives atomically inside one `WorldTx` transaction,
/// pays whole cents + queues `OnAccountChange`/`OnLPChange`, and cleans up NPC AI + pocket balls.
pub async fn complete_homefront_operation_and_pay(
    ctx: &ServerContext,
    session: &SessionState,
    instance_id: i64,
) -> Result<HomefrontFleetPayoutSummary, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let (summary, _, _, _) =
        settle_homefront_completion_atomic_sync(ctx, instance_id, Some(char_id))?;
    Ok(summary)
}

fn pay_aar_wave_in_tx(
    snap: &mut WorldStateSnapshot,
    effects: &mut Effects,
    instance_id: i64,
    wave_num: u8,
) -> Option<Vec<(HomefrontPilotPayout, IskCents, Option<(i64, i64, i64)>)>> {
    if wave_num == 0 || u32::from(wave_num) > u16::BITS {
        return None;
    }
    let wave_idx = usize::from(wave_num - 1);
    let wave_bit = 1_u16 << wave_idx;
    let (wave_base_isk, opt_fleet, dname, issuer, contributors) = {
        let rec = snap.dungeon_runtime.homefront_runtimes.get(&instance_id)?;
        if rec.completed || rec.failed {
            return None;
        }
        let wave_base_isk = rec
            .blueprint
            .abyssal_wave_payouts_isk
            .get(wave_idx)
            .copied()
            .unwrap_or(0);
        if wave_base_isk <= 0 {
            return None;
        }
        if let HomefrontProgressRecord::AbyssalArtifactRecovery {
            waves_paid_mask,
            waves_paid,
            ..
        } = &rec.progress
        {
            if (*waves_paid_mask & wave_bit) != 0
                || (*waves_paid_mask == 0 && *waves_paid >= wave_num)
            {
                return None;
            }
        } else {
            return None;
        }
        let contributors: Vec<HomefrontParticipantContribution> = rec
            .contributions
            .values()
            .filter(|c| is_contributor_eligible_for_payout_in_snap(snap, rec, c.character_id))
            .map(contrib_to_public)
            .collect();
        (
            wave_base_isk,
            rec.blueprint.optimal_fleet_size,
            format!("{} Wave {}", rec.blueprint.dungeon_name, wave_num),
            i64::from(rec.blueprint.sovereign_faction_id),
            contributors,
        )
    };
    let summary = compute_homefront_fleet_payouts(wave_base_isk, 0, opt_fleet, &contributors);
    if summary.eligible_pilot_count == 0 {
        return None;
    }
    if let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&instance_id) {
        if let HomefrontProgressRecord::AbyssalArtifactRecovery {
            waves_paid,
            waves_paid_mask,
            ..
        } = &mut rec.progress
        {
            if *waves_paid_mask == 0 && *waves_paid > 0 {
                *waves_paid_mask = 1_u16
                    .checked_shl(u32::from(*waves_paid))
                    .unwrap_or(0)
                    .wrapping_sub(1);
            }
            *waves_paid_mask |= wave_bit;
            *waves_paid = waves_paid_mask.count_ones() as u8;
        }
    }
    let emitted = credit_payouts_in_tx(snap, effects, &dname, issuer, &summary, 1, 1);
    Some(emitted)
}

fn pay_aar_wave_live_if_needed(ctx: &ServerContext, instance_id: i64, wave_num: u8) {
    let _ = ctx.db.tx("homefront_pay_aar_wave", |tx| -> Result<(), BridgeRpcError> {
        let _ = pay_aar_wave_in_tx(tx.snap, tx.effects, instance_id, wave_num);
        Ok(())
    });
}

pub(super) fn try_settle_completed_homefront_live(ctx: &ServerContext, instance_id: i64) {
    let _ = settle_homefront_completion_atomic_sync(ctx, instance_id, None);
}

/// Complete, committed Abyssal Artifact Recovery wave spawn plan (`RT-21`, `RT-24`).
struct AarWaveSpawnPlan {
    solar_system_id: SolarSystemId,
    instance_id: i64,
    pocket_pos: DVec3,
    hostile_faction_id: u32,
    damage_profile: [f64; 4],
    despawn_ball_ids: Vec<i64>,
    rock_spawns: Vec<(i64, DVec3)>,
    escort_spawns: Vec<(i64, TypeId, DVec3)>,
}

/// Atomically allocates the next AAR wave's rock + escort IDs, writes new `AsteroidRecord`s,
/// removes prior-wave `AsteroidRecord`s, and updates `HomefrontRuntimeRecord` inside ONE DB
/// transaction returning the full [`AarWaveSpawnPlan`] (`RT-21`, `RT-24`).
fn plan_and_commit_next_aar_wave_db(
    db: &WorldRepository,
    instance_id: i64,
    next_wave: u8,
) -> Result<Option<AarWaveSpawnPlan>, BridgeRpcError> {
    db.try_with_mut_snapshot(|snap| -> Result<Option<AarWaveSpawnPlan>, BridgeRpcError> {
        let Some((sys_id, pocket_pos, hostile_faction_id, damage_profile, esc_tids)) = snap
            .dungeon_runtime
            .homefront_runtimes
            .get(&instance_id)
            .filter(|rec| {
                !rec.completed
                    && !rec.failed
                    && matches!(
                        rec.progress,
                        HomefrontProgressRecord::AbyssalArtifactRecovery { .. }
                    )
            })
            .map(|rec| {
                (
                    rec.solar_system_id,
                    DVec3::from_array(rec.pocket_position),
                    rec.blueprint.hostile_faction_id,
                    rec.blueprint.damage_profile,
                    rec.blueprint.escort_wave_type_ids.clone(),
                )
            })
        else {
            return Ok(None);
        };

        let mut rock_spawns = Vec::with_capacity(HOMEFRONT_AAR_ROCKS_PER_WAVE);
        let mut rock_ids = Vec::with_capacity(HOMEFRONT_AAR_ROCKS_PER_WAVE);
        for idx in 0..HOMEFRONT_AAR_ROCKS_PER_WAVE {
            snap.next_entity_id += 1;
            let rock_id = snap.next_entity_id;
            let angle = (idx as f64) * std::f64::consts::TAU
                / (HOMEFRONT_AAR_ROCKS_PER_WAVE as f64);
            let rpos = pocket_pos + DVec3::new(angle.cos() * 7_500.0, 0.0, angle.sin() * 7_500.0);
            rock_ids.push(rock_id);
            rock_spawns.push((rock_id, rpos));
        }

        let mut escort_spawns = Vec::with_capacity(esc_tids.len());
        let mut esc_ids = Vec::with_capacity(esc_tids.len());
        for (idx, etid) in esc_tids.into_iter().enumerate() {
            snap.next_entity_id += 1;
            let eid = snap.next_entity_id;
            let epos = pocket_pos + DVec3::new(3_500.0 + (idx as f64) * 1_200.0, -2_000.0, 0.0);
            esc_ids.push(eid);
            escort_spawns.push((eid, etid, epos));
        }

        let mut prev_balls = Vec::new();
        {
            let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&instance_id) else {
                return Ok(None);
            };
            if let HomefrontProgressRecord::AbyssalArtifactRecovery {
                current_wave,
                rock_ball_ids,
                wave_hostile_ball_ids,
                mutanite_units_remaining,
                wave_hostiles_remaining,
                warp_bubble_active,
                wave_time_remaining_secs,
                ..
            } = &mut rec.progress
            {
                prev_balls.extend(rock_ball_ids.iter().copied());
                prev_balls.extend(wave_hostile_ball_ids.iter().copied());
                *current_wave = next_wave;
                *rock_ball_ids = rock_ids.clone();
                *wave_hostile_ball_ids = esc_ids.clone();
                *mutanite_units_remaining =
                    (HOMEFRONT_AAR_ROCKS_PER_WAVE as u32) * HOMEFRONT_AAR_UNITS_PER_ROCK;
                *wave_hostiles_remaining = esc_ids.len() as u8;
                *warp_bubble_active = true;
                *wave_time_remaining_secs = aar_wave_duration_secs(next_wave);
            }
            rec.spawned_ball_ids.retain(|id| !prev_balls.contains(id));
            rec.spawned_ball_ids.extend(rock_ids.iter().copied());
            rec.spawned_ball_ids.extend(esc_ids.iter().copied());
            sanitize_homefront_runtime_record_floats(rec);
        }

        for pid in &prev_balls {
            snap.asteroids.remove(pid);
        }
        for &(rock_id, rpos) in &rock_spawns {
            snap.asteroids.insert(
                rock_id,
                AsteroidRecord {
                    asteroid_id: rock_id,
                    type_id: HOMEFRONT_AAR_MUTANITE_TYPE_ID,
                    solar_system_id: sys_id,
                    belt_id: 0,
                    quantity: i64::from(HOMEFRONT_AAR_UNITS_PER_ROCK),
                    initial_quantity: i64::from(HOMEFRONT_AAR_UNITS_PER_ROCK),
                    position: (rpos.x, rpos.y, rpos.z),
                    radius: 120.0,
                },
            );
        }

        Ok(Some(AarWaveSpawnPlan {
            solar_system_id: sys_id,
            instance_id,
            pocket_pos,
            hostile_faction_id,
            damage_profile,
            despawn_ball_ids: prev_balls,
            rock_spawns,
            escort_spawns,
        }))
    })
}

/// Single applier for [`AarWaveSpawnPlan`]: despawns prior wave balls + AI entities, re-arms the
/// warp bubble, spawns all new wave rocks + escort balls, and registers every escort's
/// `ExtendedNpcEntity` AI with identical faction/damage profile/DPS on BOTH kill-triggered and
/// tick-triggered paths (`RT-24`).
fn apply_aar_wave_spawn_plan(
    systems: &SystemRegistry,
    sde: &SdeRegistry,
    plan: AarWaveSpawnPlan,
) {
    let sys_id = plan.solar_system_id;
    if !plan.despawn_ball_ids.is_empty() {
        remove_extended_npcs_with_locks(systems, sys_id, &plan.despawn_ball_ids);
    }
    let Some(sys_h) = systems.get_handle(sys_id) else {
        return;
    };
    for pid in &plan.despawn_ball_ids {
        sys_h.try_remove_ball(*pid);
    }
    sys_h.try_add_mobile_warp_disruptor(
        aar_warp_bubble_id(plan.instance_id),
        plan.pocket_pos,
        150_000.0,
    );
    for (rock_id, rpos) in plan.rock_spawns {
        spawn_asteroid_ball_only(
            systems,
            &sys_h,
            sys_id,
            rock_id,
            HOMEFRONT_AAR_MUTANITE_TYPE_ID,
            HOMEFRONT_AAR_UNITS_PER_ROCK,
            HOMEFRONT_AAR_UNITS_PER_ROCK,
            rpos,
            120.0,
        );
    }
    let mut ai_entities = Vec::with_capacity(plan.escort_spawns.len());
    for (eid, etid, epos) in plan.escort_spawns {
        spawn_ball_db_with_claim(
            systems,
            &sys_h,
            sys_id,
            Ball {
                id: eid,
                type_id: etid,
                position: epos,
                velocity: DVec3::ZERO,
                max_velocity: 260.0,
                inertia: 0.5,
                mass: 2_000_000.0,
                radius: 120.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            build_type_combat_state_from_sde(sde, etid),
        );
        ai_entities.push(build_homefront_npc_entity(
            sys_id,
            eid,
            etid,
            plan.hostile_faction_id,
            "HomefrontHostile",
            epos,
            plan.damage_profile,
            HOMEFRONT_AAR_ESCORT_DPS,
            HOMEFRONT_AAR_ESCORT_ORBIT_M,
            HOMEFRONT_AAR_ESCORT_OPTIMAL_M,
        ));
    }
    insert_extended_npcs_with_locks(systems, sys_id, ai_entities);
}

fn spawn_next_aar_wave_unified(
    systems: &SystemRegistry,
    db: &WorldRepository,
    sde: &SdeRegistry,
    instance_id: i64,
    next_wave: u8,
) {
    if let Ok(Some(plan)) = plan_and_commit_next_aar_wave_db(db, instance_id, next_wave) {
        apply_aar_wave_spawn_plan(systems, sde, plan);
    }
}

pub(super) fn spawn_next_aar_wave_in_space(ctx: &ServerContext, instance_id: i64, next_wave: u8) {
    spawn_next_aar_wave_unified(&ctx.systems, &ctx.db, &ctx.sde, instance_id, next_wave);
}

/// Hook for warping onto a Homefront Operations bookmark/anomaly: spawns ONLY outer entry.
pub async fn on_homefront_warp_landed(
    ctx: &ServerContext,
    _char_id: i64,
    sys_id: SolarSystemId,
    dest_pos: DVec3,
) -> bool {
    enum WarpLandMatch {
        None,
        NeedMaterialize(i64),
        Ready(HomefrontRuntimeRecord),
    }

    let pre = ctx.db.with_snapshot(|snap| {
        for rt in snap.dungeon_runtime.homefront_runtimes.values() {
            if rt.solar_system_id == sys_id
                && !rt.completed
                && !rt.failed
                && dest_pos.distance(DVec3::from_array(rt.site_position))
                    <= HOMEFRONT_WARP_ARRIVAL_RADIUS_M
            {
                return WarpLandMatch::Ready(rt.clone());
            }
        }
        if let Some(list) = snap.pve_special_sites.homefront_sites.get(&sys_id) {
            for (slot_idx, site_rec) in list.iter().enumerate() {
                if site_rec.completed
                    || snap
                        .dungeon_runtime
                        .homefront_runtimes
                        .contains_key(&site_rec.instance_id)
                {
                    continue;
                }
                let expected = DVec3::from_array(homefront_outer_site_position(slot_idx));
                if dest_pos.distance(expected) <= HOMEFRONT_WARP_ARRIVAL_RADIUS_M {
                    return WarpLandMatch::NeedMaterialize(site_rec.instance_id);
                }
            }
        }
        WarpLandMatch::None
    });

    let matched_opt = match pre {
        WarpLandMatch::None => None,
        WarpLandMatch::Ready(rec) => Some(rec),
        WarpLandMatch::NeedMaterialize(inst_id) => ctx
            .db
            .try_with_mut_snapshot(|snap| -> Result<Option<HomefrontRuntimeRecord>, BridgeRpcError> {
                Ok(resolve_runtime_record_in_snap(snap, &ctx.sde, inst_id)
                    .filter(|rt| !rt.completed && !rt.failed)
                    .cloned())
            })
            .ok()
            .flatten(),
    };

    if let Some(rec) = matched_opt {
        spawn_homefront_outer_entry_sync(ctx, &rec);
        return true;
    }
    false
}

/// Checks if a Homefront dungeon instance is present for `pve_special_sites::complete_special_dungeon_instance`.
pub fn is_homefront_pve_completion_target(
    ctx: &ServerContext,
    _sys_id: SolarSystemId,
    instance_id: i64,
) -> bool {
    ctx.db.with_snapshot(|snap| {
        snap.dungeon_runtime
            .homefront_runtimes
            .contains_key(&instance_id)
            || snap
                .pve_special_sites
                .homefront_sites
                .values()
                .flatten()
                .any(|s| s.instance_id == instance_id)
    })
}

/// Replaces legacy single-boss shortcut completion in `complete_special_dungeon_instance`.
pub fn complete_homefront_from_special_dungeon(
    ctx: &ServerContext,
    session: &SessionState,
    sys_id: SolarSystemId,
    instance_id: i64,
) -> Result<(Vec<(i64, i64, IskCents)>, HomefrontFleetPayoutSummary), BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let site_check = ctx.db.try_with_mut_snapshot(
        |snap| -> Result<(SolarSystemId, String), BridgeRpcError> {
            let Some(rec) = resolve_runtime_record_in_snap(snap, &ctx.sde, instance_id) else {
                return Err(hf_err(
                    "HomefrontSiteNotFound",
                    format!("Unknown Homefront site instance {instance_id}"),
                ));
            };
            Ok((rec.solar_system_id, rec.blueprint.dungeon_name.clone()))
        },
    )?;
    if site_check.0 != sys_id {
        return Err(hf_err(
            "NotInSiteSystem",
            format!("Must be in system {} to complete {}", site_check.0, site_check.1),
        ));
    }
    let (summary, _, _, emitted) =
        settle_homefront_completion_atomic_sync(ctx, instance_id, Some(char_id))?;
    let payouts: Vec<(i64, i64, IskCents)> = emitted
        .into_iter()
        .filter(|(p, _, _)| p.eligible && p.isk_cents.raw_cents() > 0)
        .map(|(p, new_bal, _)| (p.character_id, p.isk, new_bal))
        .collect();
    Ok((payouts, summary))
}

fn is_allied_homefront_ball(rec: &HomefrontRuntimeRecord, ball_id: i64) -> bool {
    match &rec.progress {
        HomefrontProgressRecord::EmergencyAid {
            protectee_ball_id, ..
        } => *protectee_ball_id == ball_id,
        HomefrontProgressRecord::DreadAssault { dread_ball_id, .. } => *dread_ball_id == ball_id,
        HomefrontProgressRecord::TrafficStop {
            station_ball_id,
            civilian_ball_ids,
            ..
        } => *station_ball_id == ball_id || civilian_ball_ids.contains(&ball_id),
        _ => false,
    }
}

fn combat_damage_would_mutate(
    rec: &HomefrontRuntimeRecord,
    attacker_char_opt: Option<i64>,
    target_ball_id: i64,
) -> bool {
    if rec.completed
        || rec.failed
        || (!rec.spawned_ball_ids.contains(&target_ball_id)
            && rec.dispatch_boss_ball_id != target_ball_id)
    {
        return false;
    }
    let records_contrib = attacker_char_opt.is_some_and(|cid| {
        !is_allied_homefront_ball(rec, target_ball_id) && rec.entered_pilots.contains_key(&cid)
    });
    if records_contrib {
        return true;
    }
    match &rec.progress {
        HomefrontProgressRecord::EmergencyAid {
            protectee_ball_id, ..
        } => *protectee_ball_id == target_ball_id,
        HomefrontProgressRecord::SuspiciousSignal {
            relay_ball_id,
            arrays_hacked,
            vulnerability_window_secs,
            ..
        } => {
            *relay_ball_id == target_ball_id
                && arrays_hacked.iter().all(|&h| h)
                && *vulnerability_window_secs > 0
        }
        HomefrontProgressRecord::DreadAssault {
            base_ball_id,
            in_siege_mode,
            ..
        } => *base_ball_id == target_ball_id && *in_siege_mode,
        _ => false,
    }
}

/// Synchronous weapon/drone/NPC damage tracking for Homefront NPCs and structures.
pub fn on_homefront_combat_damage_event_sync(
    ctx: &ServerContext,
    attacker_char_opt: Option<i64>,
    _attacker_ball_id: i64,
    target_ball_id: i64,
    damage_dealt: f64,
) {
    if !damage_dealt.is_finite() || damage_dealt <= 0.0 {
        return;
    }
    let pre_match = ctx.db.with_snapshot(|snap| {
        snap.dungeon_runtime
            .homefront_runtimes
            .values()
            .find(|rec| {
                !rec.completed
                    && !rec.failed
                    && (rec.spawned_ball_ids.contains(&target_ball_id)
                        || rec.dispatch_boss_ball_id == target_ball_id)
            })
            .map(|rec| {
                let base_mutates = combat_damage_would_mutate(rec, attacker_char_opt, target_ball_id);
                let check_hauler_tackle = matches!(
                    &rec.progress,
                    HomefrontProgressRecord::Raid {
                        active_hauler_ball_id: Some(hid),
                        active_hauler_tackled: false,
                        ..
                    } if *hid == target_ball_id
                );
                let is_protectee = matches!(
                    &rec.progress,
                    HomefrontProgressRecord::EmergencyAid {
                        protectee_ball_id, ..
                    } if *protectee_ball_id == target_ball_id
                );
                (
                    rec.instance_id,
                    rec.solar_system_id,
                    base_mutates,
                    check_hauler_tackle,
                    is_protectee,
                    if is_protectee { Some(rec.clone()) } else { None },
                )
            })
    });
    let Some((inst_id, sys_id, base_mutates, check_hauler_tackle, is_protectee, pre_rec_opt)) =
        pre_match
    else {
        return;
    };
    if !base_mutates && !check_hauler_tackle {
        return;
    }

    // Sample live ballpark tackle / protectee HP outside DB write lock (`RT-23`, `RT-38`).
    let mut live_hauler_tackled = false;
    let mut live_protectee_hp: Option<f64> = None;
    if check_hauler_tackle || is_protectee {
        if let Some(sys_h) = ctx.systems.get_handle(sys_id) {
            let view = sys_h.view();
            if check_hauler_tackle {
                live_hauler_tackled = is_ball_tackled_in_view(&view, target_ball_id);
            }
            if let Some(pre_rec) = pre_rec_opt.as_ref() {
                live_protectee_hp = sample_live_homefront_ballpark_state(&view, pre_rec).protectee_hp;
            }
        }
    }
    if !base_mutates && !live_hauler_tackled {
        return;
    }

    let _ = ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
        let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&inst_id) else {
            return Ok(());
        };
        let can_latch_tackle = live_hauler_tackled
            && matches!(
                &rec.progress,
                HomefrontProgressRecord::Raid {
                    active_hauler_ball_id: Some(hid),
                    active_hauler_tackled: false,
                    ..
                } if *hid == target_ball_id
            );
        if !combat_damage_would_mutate(rec, attacker_char_opt, target_ball_id) && !can_latch_tackle
        {
            return Ok(());
        }
        let allied_target = is_allied_homefront_ball(rec, target_ball_id);
        if let Some(cid) = attacker_char_opt {
            if !allied_target && rec.entered_pilots.contains_key(&cid) {
                ensure_contribution(rec, cid).damage_dealt += damage_dealt;
            }
        }
        match &mut rec.progress {
            HomefrontProgressRecord::Raid {
                active_hauler_ball_id,
                active_hauler_tackled,
                ..
            } if *active_hauler_ball_id == Some(target_ball_id) && live_hauler_tackled => {
                *active_hauler_tackled = true;
            }
            HomefrontProgressRecord::EmergencyAid {
                protectee_ball_id,
                protectee_hp,
                protectee_max_hp,
                ..
            } if *protectee_ball_id == target_ball_id => {
                if let Some(lhp) = live_protectee_hp {
                    *protectee_hp =
                        sanitize_clamped_f64(lhp, 0.0, *protectee_max_hp, *protectee_hp);
                } else {
                    *protectee_hp = (*protectee_hp - damage_dealt).max(0.0);
                }
            }
            HomefrontProgressRecord::SuspiciousSignal {
                relay_ball_id,
                arrays_hacked,
                vulnerability_window_secs,
                relay_hp,
                ..
            } if *relay_ball_id == target_ball_id => {
                if arrays_hacked.iter().all(|&h| h) && *vulnerability_window_secs > 0 {
                    *relay_hp = (*relay_hp - damage_dealt).max(0.0);
                }
            }
            HomefrontProgressRecord::DreadAssault {
                base_ball_id,
                enemy_base_hp,
                in_siege_mode,
                ..
            } if *base_ball_id == target_ball_id && *in_siege_mode => {
                *enemy_base_hp = (*enemy_base_hp - damage_dealt).max(0.0);
            }
            _ => {}
        }
        sanitize_homefront_runtime_record_floats(rec);
        Ok(())
    });
}

/// Live weapon/drone damage tracking for Homefront NPCs and structures.
pub async fn on_homefront_combat_damage_event(
    ctx: &ServerContext,
    attacker_char_opt: Option<i64>,
    attacker_ball_id: i64,
    target_ball_id: i64,
    damage_dealt: f64,
) {
    on_homefront_combat_damage_event_sync(
        ctx,
        attacker_char_opt,
        attacker_ball_id,
        target_ball_id,
        damage_dealt,
    );
}

pub(super) fn raid_hauler_ball(id: i64, type_id: TypeId, position: DVec3) -> Ball {
    Ball {
        id,
        type_id,
        position,
        velocity: DVec3::ZERO,
        max_velocity: 180.0,
        inertia: 0.8,
        mass: 15_000_000.0,
        radius: 260.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    }
}

pub(super) fn advance_next_raid_hauler(
    next_entity_id: &mut i64,
    now: u64,
    hauler_tid: TypeId,
    pocket_pos: DVec3,
    haulers_spawned: &mut u8,
    haulers_destroyed: u8,
    required_deliveries: u8,
    active_hauler_ball_id: &mut Option<i64>,
    active_hauler_tackled: &mut bool,
    active_hauler_escape_at_sec: &mut u64,
    spawned_ball_ids: &mut Vec<i64>,
) -> Option<(i64, TypeId, DVec3)> {
    *active_hauler_tackled = false;
    if haulers_destroyed < required_deliveries {
        *haulers_spawned = haulers_spawned.saturating_add(1);
        // Allocate each replacement Raid hauler from the snapshot entity counter so repeated
        // escapes/kills never collide with adjacent Homefront site balls or saturate at `u8::MAX`.
        *next_entity_id += 1;
        let hid = *next_entity_id;
        *active_hauler_ball_id = Some(hid);
        *active_hauler_escape_at_sec = now.saturating_add(90);
        spawned_ball_ids.push(hid);
        Some((hid, hauler_tid, pocket_pos + DVec3::new(4_000.0, 0.0, 2_000.0)))
    } else {
        *active_hauler_ball_id = None;
        *active_hauler_escape_at_sec = 0;
        None
    }
}

/// Latches `active_hauler_tackled = true` when a Raid hauler is warp-scrambled/disrupted before
/// destruction (`RT-23`). Performs 0 DB writes when `hauler_ball_id` is not an untackled active
/// Raid hauler in `sys_id`.
pub fn on_homefront_hauler_tackled_sync(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    hauler_ball_id: i64,
) {
    let target_inst = ctx.db.with_snapshot(|snap| {
        snap.dungeon_runtime
            .homefront_runtimes
            .values()
            .find(|r| {
                r.solar_system_id == sys_id
                    && !r.completed
                    && !r.failed
                    && matches!(
                        &r.progress,
                        HomefrontProgressRecord::Raid {
                            active_hauler_ball_id: Some(hid),
                            active_hauler_tackled: false,
                            ..
                        } if *hid == hauler_ball_id
                    )
            })
            .map(|r| r.instance_id)
    });
    let Some(inst_id) = target_inst else {
        return;
    };
    let _ = ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
        if let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&inst_id) {
            if let HomefrontProgressRecord::Raid {
                active_hauler_ball_id,
                active_hauler_tackled,
                ..
            } = &mut rec.progress
            {
                if *active_hauler_ball_id == Some(hauler_ball_id) {
                    *active_hauler_tackled = true;
                }
            }
        }
        Ok(())
    });
}

/// Live entity destruction handler called by `pve_special_sites_combat`.
/// Returns `None` if `ball_id` is not part of an active Homefront site, or `Some(account_changes)`
/// (`(character_id, new_balance_isk)`) when handled so the caller emits `OnAccountChange`.
pub async fn on_homefront_entity_destroyed_core(
    systems: &Arc<SystemRegistry>,
    db: &Arc<WorldRepository>,
    sde: &Arc<SdeRegistry>,
    sys_id: SolarSystemId,
    ball_id: i64,
    killer_char_opt: Option<i64>,
) -> Option<Vec<(i64, f64)>> {
    on_homefront_entity_destroyed_with_tackle_core(
        systems,
        db,
        sde,
        sys_id,
        ball_id,
        killer_char_opt,
        None,
    )
    .await
}

/// Live entity destruction handler carrying optional pre-destroy tackle state captured before ball
/// removal (`RT-23`). Also combines persisted `active_hauler_tackled` (latched on tackle/damage/tick)
/// and live `is_ball_tackled_in_view`.
///
/// Note: Kill-only synthetic damage credit (`RT-30`) is intentionally absent; payout eligibility
/// requires real recorded damage, logistics, mining, cargo delivery, or objective progress.
pub async fn on_homefront_entity_destroyed_with_tackle_core(
    systems: &Arc<SystemRegistry>,
    db: &Arc<WorldRepository>,
    sde: &Arc<SdeRegistry>,
    sys_id: SolarSystemId,
    ball_id: i64,
    _killer_char_opt: Option<i64>,
    was_tackled_at_death: Option<bool>,
) -> Option<Vec<(i64, f64)>> {
    enum PostKillAction {
        None,
        SpawnRaidHauler {
            hauler_id: i64,
            hauler_tid: TypeId,
            hauler_pos: DVec3,
        },
        DropRaidCrate {
            crate_id: i64,
            crate_pos: DVec3,
            next_hauler_opt: Option<(i64, TypeId, DVec3)>,
        },
        SettleComplete(i64),
        SettleFail(i64, Vec<i64>),
        SpawnNextAarWave(i64, u8),
        DropAarCacheWreck(i64, DVec3),
    }

    let target_inst = db.with_snapshot(|snap| {
        snap.dungeon_runtime
            .homefront_runtimes
            .values()
            .find(|r| {
                r.solar_system_id == sys_id
                    && !r.completed
                    && !r.failed
                    && (r.spawned_ball_ids.contains(&ball_id)
                        || r.dispatch_boss_ball_id == ball_id)
            })
            .map(|r| r.instance_id)
    });
    let Some(inst_id) = target_inst else {
        return None;
    };

    let now = db.clock().now_unix_secs();
    // Sample live ballpark view strictly outside DB write lock.
    let (pre_sys_sim, pre_was_tackled, pre_ball_pos) =
        if let Some(sys_h) = systems.get_handle(sys_id) {
            let view = sys_h.view();
            (
                Some(view.sim_elapsed_secs),
                is_ball_tackled_in_view(&view, ball_id),
                view.balls.get(&ball_id).map(|b| b.position),
            )
        } else {
            (None, false, None)
        };

    let action_res = db.try_with_mut_snapshot(
        |snap| -> Result<Option<(PostKillAction, bool)>, BridgeRpcError> {
            let still_matches = snap
                .dungeon_runtime
                .homefront_runtimes
                .get(&inst_id)
                .is_some_and(|r| {
                    r.solar_system_id == sys_id
                        && !r.completed
                        && !r.failed
                        && (r.spawned_ball_ids.contains(&ball_id)
                            || r.dispatch_boss_ball_id == ball_id)
                });
            if !still_matches {
                return Ok(None);
            }
            snap.next_entity_id += 1;
            let extra_id = snap.next_entity_id;

            let mut post = PostKillAction::None;
            let mut add_crate_to_snap: Option<(i64, [f64; 3], TypeId)> = None;
            let mut fail_reason: Option<String> = None;
            let mut cleanup_destroyed_children_loc: Option<i64> = None;
            let mut cleanup_destroyed_wreck_item: Option<i64> = None;
            let destroyed_item_tid = snap.items.get(&ball_id).map(|it| it.type_id);
            let pruned_killed_ball = {
                let next_entity_id = &mut snap.next_entity_id;
                let rec = snap
                    .dungeon_runtime
                    .homefront_runtimes
                    .get_mut(&inst_id)
                    .expect("checked above");
                let bp_loot_tid = rec.blueprint.loot_commodity_type_id;
                let bp_obj_tid = rec.blueprint.objective_structure_type_id;
                let bp_dungeon_id = rec.blueprint.dungeon_id;
                let pocket_pos = DVec3::from_array(rec.pocket_position);

                let mut prune_killed_ball = true;

                let spawned_ball_ids = &mut rec.spawned_ball_ids;
                match &mut rec.progress {
                    HomefrontProgressRecord::Raid {
                        haulers_spawned,
                        haulers_destroyed,
                        haulers_escaped,
                        active_hauler_ball_id,
                        active_hauler_tackled,
                        active_hauler_escape_at_sec,
                        dropped_crate_ball_ids,
                        cargo_dropped,
                        required_deliveries,
                        ..
                    } if *active_hauler_ball_id == Some(ball_id) => {
                        let loot_tid = resolve_homefront_type_id_or_fallback(
                            bp_loot_tid,
                            HOMEFRONT_RAID_CRATE_TYPE_ID,
                            "raid_crate",
                            inst_id,
                            bp_dungeon_id,
                        );
                        let hauler_tid = resolve_homefront_type_id_or_fallback(
                            bp_obj_tid,
                            HOMEFRONT_FALLBACK_RAID_HAULER_TYPE_ID,
                            "raid_hauler",
                            inst_id,
                            bp_dungeon_id,
                        );
                        spawned_ball_ids.retain(|&id| id != ball_id);
                        let was_tackled = was_tackled_at_death.unwrap_or(false)
                            || *active_hauler_tackled
                            || pre_was_tackled;
                        if !was_tackled {
                            *haulers_escaped = haulers_escaped.saturating_add(1);
                            if let Some((hauler_id, h_tid, hauler_pos)) = advance_next_raid_hauler(
                                next_entity_id,
                                now,
                                hauler_tid,
                                pocket_pos,
                                haulers_spawned,
                                *haulers_destroyed,
                                *required_deliveries,
                                active_hauler_ball_id,
                                active_hauler_tackled,
                                active_hauler_escape_at_sec,
                                spawned_ball_ids,
                            ) {
                                post = PostKillAction::SpawnRaidHauler {
                                    hauler_id,
                                    hauler_tid: h_tid,
                                    hauler_pos,
                                };
                            }
                        } else {
                            *haulers_destroyed = haulers_destroyed.saturating_add(1);
                            *cargo_dropped = cargo_dropped.saturating_add(1);
                            let crate_pos =
                                pre_ball_pos.unwrap_or(pocket_pos + DVec3::new(3_500.0, 0.0, 0.0));
                            dropped_crate_ball_ids.push(extra_id);
                            spawned_ball_ids.push(extra_id);
                            add_crate_to_snap = Some((extra_id, crate_pos.to_array(), loot_tid));

                            let next_hauler = advance_next_raid_hauler(
                                next_entity_id,
                                now,
                                hauler_tid,
                                pocket_pos,
                                haulers_spawned,
                                *haulers_destroyed,
                                *required_deliveries,
                                active_hauler_ball_id,
                                active_hauler_tackled,
                                active_hauler_escape_at_sec,
                                spawned_ball_ids,
                            );
                            post = PostKillAction::DropRaidCrate {
                                crate_id: extra_id,
                                crate_pos,
                                next_hauler_opt: next_hauler,
                            };
                        }
                    }
                    HomefrontProgressRecord::EmergencyAid {
                        protectee_ball_id,
                        protectee_hp,
                        ..
                    } if *protectee_ball_id == ball_id => {
                        *protectee_hp = 0.0;
                        fail_reason = Some("Emergency Aid allied vessel was destroyed".into());
                    }
                    HomefrontProgressRecord::SuspiciousSignal {
                        relay_ball_id,
                        arrays_hacked,
                        relay_hp,
                        ..
                    } if *relay_ball_id == ball_id => {
                        if arrays_hacked.iter().all(|&h| h) {
                            *relay_hp = 0.0;
                            post = PostKillAction::SettleComplete(inst_id);
                        } else {
                            // Invulnerable relay rejected premature destruction; preserve ID in `spawned_ball_ids`.
                            prune_killed_ball = false;
                        }
                    }
                    HomefrontProgressRecord::DreadAssault {
                        dread_ball_id,
                        base_ball_id,
                        enemy_base_hp,
                        ..
                    } => {
                        if *dread_ball_id == ball_id {
                            fail_reason = Some("Allied Dreadnought was destroyed".into());
                        } else if *base_ball_id == ball_id {
                            *enemy_base_hp = 0.0;
                            if runtime_record_objective_complete(rec) {
                                post = PostKillAction::SettleComplete(inst_id);
                            }
                        }
                    }
                    HomefrontProgressRecord::AbyssalArtifactRecovery {
                        current_wave,
                        total_waves,
                        wave_hostile_ball_ids,
                        wave_hostiles_remaining,
                        mutanite_units_remaining,
                        evacuation_active,
                        basileus_spawned,
                        basileus_ball_id,
                        cache_ball_id,
                        caches_recovered,
                        ..
                    } => {
                        if *cache_ball_id == Some(ball_id) {
                            *cache_ball_id = None;
                            *caches_recovered += 1;
                            spawned_ball_ids.push(extra_id);
                            let cpos = pre_ball_pos.unwrap_or(pocket_pos);
                            post = PostKillAction::DropAarCacheWreck(extra_id, cpos);
                        } else if *basileus_ball_id == Some(ball_id) {
                            *basileus_ball_id = None;
                        } else if destroyed_item_tid == Some(HOMEFRONT_AAR_CACHE_WRECK_TYPE_ID) {
                            cleanup_destroyed_wreck_item = Some(ball_id);
                        } else if wave_hostile_ball_ids.contains(&ball_id) {
                            wave_hostile_ball_ids.retain(|&id| id != ball_id);
                            *wave_hostiles_remaining = wave_hostile_ball_ids.len() as u8;
                            if *mutanite_units_remaining == 0
                                && *wave_hostiles_remaining == 0
                                && *current_wave < *total_waves
                            {
                                post = PostKillAction::SpawnNextAarWave(inst_id, *current_wave + 1);
                            } else if (!*evacuation_active
                                || (*basileus_spawned && cache_ball_id.is_none()))
                                && runtime_record_objective_complete(rec)
                            {
                                post = PostKillAction::SettleComplete(inst_id);
                            }
                        }
                    }
                    HomefrontProgressRecord::TrafficStop {
                        active_hauler_ball_ids,
                        smuggler_ball_ids,
                        civilian_ball_ids,
                        smugglers_destroyed,
                        required_smugglers,
                        civilians_harmed,
                        ..
                    } => {
                        active_hauler_ball_ids.retain(|&id| id != ball_id);
                        if smuggler_ball_ids.contains(&ball_id) {
                            smuggler_ball_ids.retain(|&id| id != ball_id);
                            cleanup_destroyed_children_loc = Some(ball_id);
                            *smugglers_destroyed =
                                smugglers_destroyed.saturating_add(1).min(*required_smugglers);
                            if runtime_record_objective_complete(rec) {
                                post = PostKillAction::SettleComplete(inst_id);
                            }
                        } else if civilian_ball_ids.contains(&ball_id) {
                            civilian_ball_ids.retain(|&id| id != ball_id);
                            *civilians_harmed = civilians_harmed.saturating_add(1);
                            if *civilians_harmed >= 3 {
                                fail_reason = Some(
                                    "Traffic Stop failed due to civilian collateral damage".into(),
                                );
                            }
                        }
                    }
                    HomefrontProgressRecord::SalvageResearch { wreck_ball_ids, .. } => {
                        let was_wreck = wreck_ball_ids.contains(&ball_id);
                        wreck_ball_ids.retain(|&id| id != ball_id);
                        if was_wreck || destroyed_item_tid == Some(HOMEFRONT_SALVAGE_WRECK_TYPE_ID) {
                            cleanup_destroyed_wreck_item = Some(ball_id);
                        }
                    }
                    _ => {}
                }

                if prune_killed_ball {
                    rec.spawned_ball_ids.retain(|&id| id != ball_id);
                }

                if matches!(
                    post,
                    PostKillAction::SpawnRaidHauler { .. }
                        | PostKillAction::DropRaidCrate {
                            next_hauler_opt: Some(_),
                            ..
                        }
                ) {
                    let _ = super::pve_homefront_runtime::advance_homefront_sim_clock(
                        rec,
                        pre_sys_sim,
                        now,
                    );
                    rec.last_tick_sec = now;
                }
                sanitize_homefront_runtime_record_floats(rec);
                prune_killed_ball
            };

            if let Some(smuggler_loc) = cleanup_destroyed_children_loc {
                remove_children_in_location_in_snap(snap, smuggler_loc);
            }
            if let Some(wreck_item_id) = cleanup_destroyed_wreck_item {
                snap.remove_system_cleanup_item(wreck_item_id);
                snap.sp6_lifecycle.space_object_meta.remove(&wreck_item_id);
            }

            if let Some(reason) = fail_reason {
                let balls = mark_homefront_failed_and_cleanup_in_snap(snap, inst_id, now, reason);
                post = PostKillAction::SettleFail(inst_id, balls);
            }

            if let Some((crate_id, pos_arr, loot_tid)) = add_crate_to_snap {
                let crate_item_ids = spawn_container_item_in_snap(
                    snap,
                    sys_id,
                    crate_id,
                    0,
                    pos_arr,
                    now,
                    &[(loot_tid, 1, true)],
                );
                if let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&inst_id) {
                    if let HomefrontProgressRecord::Raid {
                        dropped_crate_item_ids,
                        ..
                    } = &mut rec.progress
                    {
                        dropped_crate_item_ids.extend(crate_item_ids);
                    }
                }
            }
            if let PostKillAction::DropAarCacheWreck(wreck_id, cpos) = post {
                insert_scene_item_in_snap(
                    snap,
                    InventoryItemRecord {
                        item_id: wreck_id,
                        type_id: HOMEFRONT_AAR_CACHE_WRECK_TYPE_ID,
                        owner_id: 0,
                        location_id: sys_id as i64,
                        flag: InventoryFlag::None,
                        quantity: 1,
                        singleton: true,
                        version: 1,
                        ..Default::default()
                    },
                );
                snap.item_positions.insert(wreck_id, cpos.to_array());
            }

            Ok(Some((post, pruned_killed_ball)))
        },
    );

    let Ok(Some((post, pruned_killed_ball))) = action_res else {
        return None;
    };
    if pruned_killed_ball {
        remove_extended_npcs_with_locks(systems, sys_id, &[ball_id]);
    }
    let sys_h_opt = systems.get_handle(sys_id);
    let mut account_changes = Vec::new();
    match post {
        PostKillAction::None => {}
        PostKillAction::SpawnRaidHauler {
            hauler_id,
            hauler_tid,
            hauler_pos,
        } => {
            if let Some(ref sys_h) = sys_h_opt {
                spawn_ball_db_with_claim(
                    systems,
                    sys_h,
                    sys_id,
                    raid_hauler_ball(hauler_id, hauler_tid, hauler_pos),
                    build_type_combat_state_from_sde(sde, hauler_tid),
                );
            }
        }
        PostKillAction::DropRaidCrate {
            crate_id,
            crate_pos,
            next_hauler_opt,
        } => {
            if let Some(ref sys_h) = sys_h_opt {
                spawn_ball_db_with_claim(
                    systems,
                    sys_h,
                    sys_id,
                    Ball {
                        id: crate_id,
                        type_id: HOMEFRONT_CARGO_CONTAINER_TYPE_ID,
                        position: crate_pos,
                        velocity: DVec3::ZERO,
                        max_velocity: 0.0,
                        inertia: 1.0,
                        mass: 2_000.0,
                        radius: 40.0,
                        speed_fraction: 0.0,
                        mode: MovementMode::Stop,
                    },
                    CombatState {
                        structure_hp: 1_500.0,
                        max_structure_hp: 1_500.0,
                        ..CombatState::default()
                    },
                );
                if let Some((nh_id, nh_tid, nh_pos)) = next_hauler_opt {
                    spawn_ball_db_with_claim(
                        systems,
                        sys_h,
                        sys_id,
                        raid_hauler_ball(nh_id, nh_tid, nh_pos),
                        build_type_combat_state_from_sde(sde, nh_tid),
                    );
                }
            }
        }
        PostKillAction::SettleComplete(inst_id) => {
            if let Ok((_, _, _, emitted)) =
                settle_homefront_completion_atomic_db(db, sde, systems, inst_id, None)
            {
                for (payout, new_balance, _) in emitted {
                    if payout.eligible && payout.isk_cents.raw_cents() > 0 {
                        account_changes.push((payout.character_id, new_balance.to_wire_f64()));
                    }
                }
            }
        }
        PostKillAction::SettleFail(inst_id, balls) => {
            despawn_homefront_balls_db(systems, sys_id, inst_id, &balls);
        }
        PostKillAction::SpawnNextAarWave(inst_id, next_w) => {
            spawn_next_aar_wave_unified(systems, db, sde, inst_id, next_w);
        }
        PostKillAction::DropAarCacheWreck(wreck_id, wpos) => {
            if let Some(ref sys_h) = sys_h_opt {
                spawn_ball_db_with_claim(
                    systems,
                    sys_h,
                    sys_id,
                    Ball {
                        id: wreck_id,
                        type_id: HOMEFRONT_AAR_CACHE_WRECK_TYPE_ID,
                        position: wpos,
                        velocity: DVec3::ZERO,
                        max_velocity: 0.0,
                        inertia: 1.0,
                        mass: 5_000.0,
                        radius: 50.0,
                        speed_fraction: 0.0,
                        mode: MovementMode::Stop,
                    },
                    CombatState {
                        structure_hp: 1_500.0,
                        max_structure_hp: 1_500.0,
                        ..CombatState::default()
                    },
                );
            }
        }
    }
    Some(account_changes)
}

/// Live ore extraction hook called by `space_entity_mining` after extracting Mutanite.
pub async fn on_homefront_ore_mined(
    ctx: &ServerContext,
    char_id: i64,
    _ship_id: i64,
    sys_id: SolarSystemId,
    asteroid_id: i64,
    _ore_type_id: TypeId,
    mined_units: u64,
    wasted_units: u64,
    remaining_rock_units: u64,
) {
    let target_inst = ctx.db.with_snapshot(|snap| {
        snap.dungeon_runtime
            .homefront_runtimes
            .values()
            .find(|rec| {
                rec.solar_system_id == sys_id
                    && rec.started
                    && !rec.completed
                    && !rec.failed
                    && match &rec.progress {
                        HomefrontProgressRecord::MetaliminalMeteoroid {
                            meteoroid_ball_id,
                            ..
                        } => *meteoroid_ball_id == asteroid_id,
                        HomefrontProgressRecord::AbyssalArtifactRecovery {
                            rock_ball_ids, ..
                        } => rock_ball_ids.contains(&asteroid_id),
                        _ => false,
                    }
            })
            .map(|rec| rec.instance_id)
    });
    let Some(inst_id) = target_inst else {
        return;
    };

    type OreMinedEffects = (Option<i64>, Option<(i64, u8, bool)>, Option<i64>);
    let res = ctx
        .db
        .try_with_mut_snapshot(|snap| -> Result<OreMinedEffects, BridgeRpcError> {
            let mut wave_to_pay: Option<(i64, u8, bool)> = None;
            let mut settle_inst: Option<i64> = None;
            let mut depleted_aar_rock: Option<i64> = None;

            let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&inst_id) else {
                return Ok((None, None, None));
            };
            if rec.solar_system_id != sys_id || !rec.started || rec.completed || rec.failed {
                return Ok((None, None, None));
            }
            let char_entered = rec.entered_pilots.contains_key(&char_id);
            match &mut rec.progress {
                HomefrontProgressRecord::MetaliminalMeteoroid {
                    meteoroid_ball_id,
                    remaining_units,
                    total_residue_units,
                    ore_mined_by_fleet,
                    ..
                } if *meteoroid_ball_id == asteroid_id => {
                    *remaining_units = u32::try_from(remaining_rock_units).unwrap_or(0);
                    *ore_mined_by_fleet = ore_mined_by_fleet
                        .saturating_add(u32::try_from(mined_units).unwrap_or(u32::MAX));
                    *total_residue_units = total_residue_units
                        .saturating_add(u32::try_from(wasted_units).unwrap_or(u32::MAX));
                    if char_entered {
                        ensure_contribution_fields(
                            &mut rec.contributions,
                            &mut rec.next_entry_sequence,
                            char_id,
                        )
                        .ore_mined_units += u32::try_from(mined_units).unwrap_or(u32::MAX);
                    }
                    if *remaining_units == 0 {
                        settle_inst = Some(rec.instance_id);
                    }
                }
                HomefrontProgressRecord::AbyssalArtifactRecovery {
                    current_wave,
                    total_waves,
                    rock_ball_ids,
                    mutanite_units_remaining,
                    warp_bubble_active,
                    evacuation_active,
                    extraction_window_secs,
                    ..
                } if rock_ball_ids.contains(&asteroid_id) => {
                    let removed = u32::try_from(mined_units.saturating_add(wasted_units))
                        .unwrap_or(u32::MAX);
                    *mutanite_units_remaining = mutanite_units_remaining.saturating_sub(removed);
                    if remaining_rock_units == 0 {
                        rock_ball_ids.retain(|&id| id != asteroid_id);
                        depleted_aar_rock = Some(asteroid_id);
                        if rock_ball_ids.is_empty() {
                            *mutanite_units_remaining = 0;
                        }
                    }
                    if char_entered {
                        ensure_contribution_fields(
                            &mut rec.contributions,
                            &mut rec.next_entry_sequence,
                            char_id,
                        )
                        .ore_mined_units += u32::try_from(mined_units).unwrap_or(u32::MAX);
                    }
                    if *mutanite_units_remaining == 0 {
                        let bubble_was = *warp_bubble_active;
                        *warp_bubble_active = false;
                        if *current_wave >= *total_waves && !*evacuation_active {
                            *evacuation_active = true;
                            *extraction_window_secs = 60;
                        }
                        wave_to_pay = Some((rec.instance_id, *current_wave, bubble_was));
                    }
                }
                _ => {}
            }
            sanitize_homefront_runtime_record_floats(rec);
            if let Some(depleted_id) = depleted_aar_rock {
                // Depleted mining targets stay in `snap.asteroids` with `quantity == 0` by default;
                // remove depleted AAR rocks right away so cleared waves do not accumulate in storage.
                if let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&inst_id) {
                    rec.spawned_ball_ids.retain(|&id| id != depleted_id);
                }
                snap.asteroids.remove(&depleted_id);
            }
            Ok((depleted_aar_rock, wave_to_pay, settle_inst))
        });

    let Ok((depleted_aar_rock, wave_to_pay, settle_inst)) = res else {
        return;
    };

    if let Some(depleted_id) = depleted_aar_rock {
        if let Some(sys_h) = ctx.systems.get_handle(sys_id) {
            sys_h.try_remove_ball(depleted_id);
        }
    }

    if let Some((inst_id, wnum, bubble_was)) = wave_to_pay {
        if bubble_was {
            if let Some(sys_h) = ctx.systems.get_handle(sys_id) {
                let _ = sys_h.remove_warp_bubble(aar_warp_bubble_id(inst_id)).await;
            }
        }
        pay_aar_wave_live_if_needed(ctx, inst_id, wnum);
    }
    if let Some(inst_id) = settle_inst {
        try_settle_completed_homefront_live(ctx, inst_id);
    }
}

/// Identifies a Homefront hackable object (`SuspiciousSignal` Data Arrays or `SalvageResearch` Werpost).
/// Returns `Ok(Some((is_relic=false, site_difficulty)))` if matched for an entered pilot,
/// `Err(GateNotEntered)` if matched for an unentered pilot, or `Ok(None)` if not a Homefront target.
pub fn is_homefront_hackable_structure(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    ball_id: i64,
) -> Result<Option<(bool, i64)>, BridgeRpcError> {
    ctx.db.with_snapshot(|snap| {
        for rec in snap.dungeon_runtime.homefront_runtimes.values() {
            if rec.solar_system_id != sys_id || rec.completed || rec.failed {
                continue;
            }
            let matched = match &rec.progress {
                HomefrontProgressRecord::SuspiciousSignal {
                    array_ball_ids,
                    arrays_hacked,
                    ..
                } => array_ball_ids
                    .iter()
                    .position(|&id| id == ball_id)
                    .is_some_and(|idx| !arrays_hacked.get(idx).copied().unwrap_or(false)),
                HomefrontProgressRecord::SalvageResearch {
                    werpost_ball_id,
                    werpost_activated,
                    ..
                } => *werpost_ball_id == ball_id && !*werpost_activated,
                _ => false,
            };
            if matched {
                if !rec.started || !rec.entered_pilots.contains_key(&char_id) {
                    return Err(hf_err(
                        "GateNotEntered",
                        "Pilot has not entered the Homefront acceleration gate",
                    ));
                }
                return Ok(Some((false, i64::from(rec.blueprint.difficulty.max(1)))));
            }
        }
        Ok(None)
    })
}

/// Untethers a Suspicious Signal relay in Ballpark after its vulnerability window opens.
pub(crate) async fn untether_homefront_relay(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    relay_id: i64,
) {
    if let Some(sys_h) = ctx.systems.get_handle(sys_id) {
        let _ = sys_h
            .modify_combat_state(relay_id, |cs| {
                cs.is_tethered = false;
            })
            .await;
    }
}

/// Atomically claims and completes a Homefront hacking objective inside an open
/// `WorldStateSnapshot` transaction (`PVE-145`, `PVE-186`).
///
/// When `require_entered` is `true` (used by live `hackingMgr` RPCs), rejects unentered pilots
/// (`GateNotEntered`), already-hacked arrays/werposts (`HackingGameAlreadyFinished`), and inactive
/// targets (`TargetNotFound`). Returns `Ok(clear_relay)` on success so the caller untethers the
/// Suspicious Signal relay post-commit.
pub(crate) fn claim_homefront_structure_hacked_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    char_id: i64,
    sys_id: SolarSystemId,
    container_id: i64,
    require_entered: bool,
) -> Result<Option<(SolarSystemId, i64)>, BridgeRpcError> {
    for rec in snap.dungeon_runtime.homefront_runtimes.values_mut() {
        if rec.solar_system_id != sys_id || rec.completed || rec.failed {
            continue;
        }
        enum MatchKind {
            SignalArray(usize),
            SalvageWerpost,
        }
        let matched = match &rec.progress {
            HomefrontProgressRecord::SuspiciousSignal { array_ball_ids, .. } => array_ball_ids
                .iter()
                .position(|&id| id == container_id)
                .map(MatchKind::SignalArray),
            HomefrontProgressRecord::SalvageResearch {
                werpost_ball_id, ..
            } if *werpost_ball_id == container_id => Some(MatchKind::SalvageWerpost),
            _ => None,
        };
        let Some(kind) = matched else {
            continue;
        };
        if require_entered && (!rec.started || !rec.entered_pilots.contains_key(&char_id)) {
            return Err(crate::services::pve_exploration::pve_custom_info_err(
                crate::services::pve_exploration::PveRpcErrorCode::GateNotEntered,
                "Pilot has not entered the Homefront acceleration gate",
            ));
        }
        let char_entered = rec.entered_pilots.contains_key(&char_id);
        let mut clear_relay: Option<(SolarSystemId, i64)> = None;
        match (&mut rec.progress, kind) {
            (
                HomefrontProgressRecord::SuspiciousSignal {
                    relay_ball_id,
                    arrays_hacked,
                    vulnerability_window_secs,
                    ..
                },
                MatchKind::SignalArray(idx),
            ) => {
                if arrays_hacked.get(idx).copied().unwrap_or(false) {
                    return Err(crate::services::pve_exploration::pve_custom_info_err(
                        crate::services::pve_exploration::PveRpcErrorCode::HackingGameAlreadyFinished,
                        "Homefront hacking target has already been hacked",
                    ));
                }
                if idx < 3 {
                    arrays_hacked[idx] = true;
                }
                if arrays_hacked.iter().all(|&h| h) {
                    *vulnerability_window_secs = HOMEFRONT_SIGNAL_VULN_WINDOW_SECS;
                    clear_relay = Some((sys_id, *relay_ball_id));
                }
                if char_entered {
                    ensure_contribution(rec, char_id).arrays_hacked += 1;
                }
                return Ok(clear_relay);
            }
            (
                HomefrontProgressRecord::SalvageResearch {
                    werpost_activated, ..
                },
                MatchKind::SalvageWerpost,
            ) => {
                if *werpost_activated {
                    return Err(crate::services::pve_exploration::pve_custom_info_err(
                        crate::services::pve_exploration::PveRpcErrorCode::HackingGameAlreadyFinished,
                        "Homefront hacking target has already been hacked",
                    ));
                }
                *werpost_activated = true;
                if char_entered {
                    let c = ensure_contribution(rec, char_id);
                    c.arrays_hacked += 1;
                    c.objective_actions += 1;
                }
                return Ok(None);
            }
            _ => {}
        }
    }
    Err(crate::services::pve_exploration::pve_custom_info_err(
        crate::services::pve_exploration::PveRpcErrorCode::TargetNotFound,
        "Homefront hacking target is no longer active",
    ))
}

/// Live hacking completion hook called by direct Homefront integration callers/tests.
pub async fn on_homefront_structure_hacked(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    container_id: i64,
) -> bool {
    let res = ctx.db.try_with_mut_snapshot(
        |snap| -> Result<(bool, Option<(SolarSystemId, i64)>), BridgeRpcError> {
            match claim_homefront_structure_hacked_in_snap(
                snap,
                char_id,
                sys_id,
                container_id,
                false,
            ) {
                Ok(relay) => Ok((true, relay)),
                Err(_) => Ok((false, None)),
            }
        },
    );

    let Ok((handled, clear_relay)) = res else {
        return false;
    };
    if let Some((sid, relay_id)) = clear_relay {
        untether_homefront_relay(ctx, sid, relay_id).await;
    }
    handled
}

/// Validates Salvage Research gate entry and `>= 20%` combined salvager access bonus in `drones_salvage_tractor`.
pub fn validate_homefront_salvage_attempt(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    wreck_id: i64,
    mod_bonus: f64,
    skill_bonus: f64,
    rig_bonus: f64,
) -> Result<bool, BridgeRpcError> {
    let match_state = ctx.db.with_snapshot(|snap| {
        snap.dungeon_runtime
            .homefront_runtimes
            .values()
            .find_map(|rec| {
                if rec.solar_system_id == sys_id
                    && !rec.completed
                    && !rec.failed
                    && matches!(
                        &rec.progress,
                        HomefrontProgressRecord::SalvageResearch { wreck_ball_ids, .. }
                            if wreck_ball_ids.contains(&wreck_id)
                    )
                {
                    Some(rec.entered_pilots.contains_key(&char_id))
                } else {
                    None
                }
            })
    });
    let Some(pilot_entered) = match_state else {
        return Ok(false);
    };
    if !pilot_entered {
        return Err(hf_err(
            "GateNotEntered",
            "Pilot has not entered the Homefront acceleration gate",
        ));
    }
    let pilot_bonus = mod_bonus + skill_bonus + rig_bonus;
    if pilot_bonus < HOMEFRONT_MIN_SALVAGE_BONUS_PCT {
        return Err(hf_err(
            "InsufficientAccessChance",
            format!(
                "Salvage Research wrecks require >= {HOMEFRONT_MIN_SALVAGE_BONUS_PCT:.0}% combined salvager bonus (got {pilot_bonus:.1}%)"
            ),
        ));
    }
    Ok(true)
}

/// Live wreck salvage completion hook called by `drones_salvage_tractor` (returns `true` if handled).
pub async fn on_homefront_wreck_salvaged(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    wreck_id: i64,
) -> bool {
    let target_inst = ctx.db.with_snapshot(|snap| {
        snap.dungeon_runtime
            .homefront_runtimes
            .values()
            .find(|rec| {
                rec.solar_system_id == sys_id
                    && !rec.completed
                    && !rec.failed
                    && match &rec.progress {
                        HomefrontProgressRecord::SalvageResearch { wreck_ball_ids, .. } => {
                            wreck_ball_ids.contains(&wreck_id)
                        }
                        HomefrontProgressRecord::AbyssalArtifactRecovery { .. } => {
                            rec.spawned_ball_ids.contains(&wreck_id)
                                && !known_non_escort_ball_ids_of(rec).contains(&wreck_id)
                                && !snap.asteroids.contains_key(&wreck_id)
                        }
                        _ => false,
                    }
            })
            .map(|rec| rec.instance_id)
    });
    let Some(inst_id) = target_inst else {
        return false;
    };

    let res = ctx.db.try_with_mut_snapshot(
        |snap| -> Result<(bool, Option<i64>), BridgeRpcError> {
            let known_ids_opt = snap
                .dungeon_runtime
                .homefront_runtimes
                .get(&inst_id)
                .map(known_non_escort_ball_ids_of);
            let is_aar_wreck = snap
                .dungeon_runtime
                .homefront_runtimes
                .get(&inst_id)
                .is_some_and(|rec| {
                    matches!(
                        rec.progress,
                        HomefrontProgressRecord::AbyssalArtifactRecovery { .. }
                    ) && rec.spawned_ball_ids.contains(&wreck_id)
                        && known_ids_opt
                            .as_ref()
                            .is_some_and(|known| !known.contains(&wreck_id))
                        && !snap.asteroids.contains_key(&wreck_id)
                });
            let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&inst_id) else {
                return Ok((false, None));
            };
            if rec.solar_system_id != sys_id || rec.completed || rec.failed {
                return Ok((false, None));
            }
            let char_entered = rec.entered_pilots.contains_key(&char_id);
            let mut complete_inst = None;
            let mut salvaged = false;
            match &mut rec.progress {
                HomefrontProgressRecord::SalvageResearch {
                    wreck_ball_ids,
                    wrecks_salvaged,
                    total_wrecks,
                    ..
                } => {
                    if wreck_ball_ids.contains(&wreck_id) {
                        wreck_ball_ids.retain(|&id| id != wreck_id);
                        *wrecks_salvaged = wrecks_salvaged.saturating_add(1).min(*total_wrecks);
                        if char_entered {
                            ensure_contribution_fields(
                                &mut rec.contributions,
                                &mut rec.next_entry_sequence,
                                char_id,
                            )
                            .objective_actions += 1;
                        }
                        if *wrecks_salvaged >= *total_wrecks {
                            complete_inst = Some(rec.instance_id);
                        }
                        salvaged = true;
                    }
                }
                HomefrontProgressRecord::AbyssalArtifactRecovery { .. } if is_aar_wreck => {
                    salvaged = true;
                }
                _ => {}
            }
            if salvaged {
                rec.spawned_ball_ids.retain(|&id| id != wreck_id);
                snap.sp6_lifecycle.space_object_meta.remove(&wreck_id);
                return Ok((true, complete_inst));
            }
            Ok((false, None))
        },
    );
    let Ok((handled, complete_inst)) = res else {
        return false;
    };
    if let Some(inst_id) = complete_inst {
        try_settle_completed_homefront_live(ctx, inst_id);
    }
    handled
}

/// Live Cargo Scanner hook called by `fitting_scanners_superweapons`.
/// Deduplicates cargo scans via persisted `scanned_hauler_ball_ids` so repeated scans on the same
/// hauler perform 0 DB writes and never inflate `objective_actions` (`RT-31`).
pub async fn on_homefront_cargo_scanned(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    target_id: i64,
    _cargo_list: &[(i32, i64)],
) {
    let target_inst = ctx.db.with_snapshot(|snap| {
        snap.dungeon_runtime
            .homefront_runtimes
            .values()
            .find(|rec| {
                rec.solar_system_id == sys_id
                    && rec.started
                    && !rec.completed
                    && !rec.failed
                    && matches!(
                        &rec.progress,
                        HomefrontProgressRecord::TrafficStop {
                            active_hauler_ball_ids,
                            scanned_hauler_ball_ids,
                            ..
                        } if active_hauler_ball_ids.contains(&target_id)
                            && !scanned_hauler_ball_ids.contains(&target_id)
                    )
            })
            .map(|rec| rec.instance_id)
    });
    let Some(inst_id) = target_inst else {
        return;
    };

    let _ = ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
        let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&inst_id) else {
            return Ok(());
        };
        if rec.solar_system_id != sys_id || !rec.started || rec.completed || rec.failed {
            return Ok(());
        }
        let char_entered = rec.entered_pilots.contains_key(&char_id);
        if let HomefrontProgressRecord::TrafficStop {
            active_hauler_ball_ids,
            scanned_hauler_ball_ids,
            ..
        } = &mut rec.progress
        {
            if active_hauler_ball_ids.contains(&target_id)
                && !scanned_hauler_ball_ids.contains(&target_id)
            {
                scanned_hauler_ball_ids.push(target_id);
                if char_entered {
                    ensure_contribution(rec, char_id).objective_actions += 1;
                }
            }
        }
        Ok(())
    });
}

fn find_matching_raid_depot_insts_in_snap(
    snap: &WorldStateSnapshot,
    sys_id_opt: Option<SolarSystemId>,
    depot_id: i64,
    item_type_id: TypeId,
) -> Vec<i64> {
    snap.dungeon_runtime
        .homefront_runtimes
        .values()
        .filter(|rec| {
            rec.started
                && !rec.completed
                && !rec.failed
                && sys_id_opt.is_none_or(|sid| rec.solar_system_id == sid)
                && matches!(
                    &rec.progress,
                    HomefrontProgressRecord::Raid {
                        delivery_depot_ball_id,
                        ..
                    } if *delivery_depot_ball_id == depot_id
                )
                && item_type_id
                    == rec
                        .blueprint
                        .loot_commodity_type_id
                        .unwrap_or(HOMEFRONT_RAID_CRATE_TYPE_ID)
        })
        .map(|rec| rec.instance_id)
        .collect()
}

fn reconcile_raid_depot_in_snap(
    snap: &mut WorldStateSnapshot,
    char_id: i64,
    sys_id_opt: Option<SolarSystemId>,
    depot_id: i64,
    item_type_id: TypeId,
) -> Vec<i64> {
    let mut complete_insts: Vec<i64> = Vec::new();
    let matching_insts =
        find_matching_raid_depot_insts_in_snap(snap, sys_id_opt, depot_id, item_type_id);
    let mut depot_counts: Vec<(i64, u8, BTreeMap<i64, u32>)> =
        Vec::with_capacity(matching_insts.len());
    for inst_id in matching_insts {
        if let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get(&inst_id) {
            if let Some((delivered_in_depot, per_owner)) =
                count_valid_raid_depot_crates_in_snap(snap, rec)
            {
                depot_counts.push((inst_id, delivered_in_depot, per_owner));
            }
        }
    }
    for (inst_id, delivered_in_depot, per_owner) in depot_counts {
        if let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&inst_id) {
            let char_entered = rec.entered_pilots.contains_key(&char_id);
            if let HomefrontProgressRecord::Raid {
                cargo_delivered,
                required_deliveries,
                ..
            } = &mut rec.progress
            {
                if delivered_in_depot > *cargo_delivered {
                    let delta = delivered_in_depot - *cargo_delivered;
                    *cargo_delivered = delivered_in_depot;
                    if char_entered {
                        ensure_contribution_fields(
                            &mut rec.contributions,
                            &mut rec.next_entry_sequence,
                            char_id,
                        )
                        .cargo_delivered += u32::from(delta);
                    }
                } else if delivered_in_depot < *cargo_delivered {
                    let mut remaining_to_deduct = u32::from(*cargo_delivered - delivered_in_depot);
                    *cargo_delivered = delivered_in_depot;
                    // Deduct from the withdrawing pilot first only when their credited deliveries
                    // exceed crates they still own in the depot, so withdrawing another pilot's
                    // crate preserves the withdrawing pilot's own delivery credit.
                    if let Some(c) = rec.contributions.get_mut(&char_id) {
                        let held = per_owner.get(&char_id).copied().unwrap_or(0);
                        if c.cargo_delivered > held {
                            let sub = (c.cargo_delivered - held).min(remaining_to_deduct);
                            c.cargo_delivered -= sub;
                            remaining_to_deduct -= sub;
                        }
                    }
                    if remaining_to_deduct > 0 {
                        // Reconcile unentered or cross-pilot withdrawals against crates left in depot.
                        for (&cid, c) in rec.contributions.iter_mut() {
                            if remaining_to_deduct == 0 {
                                break;
                            }
                            let held = per_owner.get(&cid).copied().unwrap_or(0);
                            if c.cargo_delivered > held {
                                let sub = (c.cargo_delivered - held).min(remaining_to_deduct);
                                c.cargo_delivered -= sub;
                                remaining_to_deduct -= sub;
                            }
                        }
                    }
                    // Valid Raid crates are strictly `singleton == true && quantity == 1`, so the
                    // two owner-matched loops above already guarantee `c.cargo_delivered <= held`
                    // (and `sum(contributions[*].cargo_delivered) <= delivered_in_depot`). Any
                    // leftover `remaining_to_deduct` came from uncredited crates deposited by
                    // unentered pilots and must never reduce an entered pilot's credit for crates
                    // still held in `delivery_depot_ball_id`.
                }
                if *cargo_delivered >= *required_deliveries {
                    complete_insts.push(inst_id);
                }
            }
        }
    }
    complete_insts
}

/// Synchronous live item move hook called when cargo items are transferred into a Raid delivery depot.
/// Reconciles depot deliveries and crate ownership strictly against `snap.items`.
pub fn on_homefront_item_moved_sync(
    ctx: &ServerContext,
    char_id: i64,
    dest_id: i64,
    item_type_id: TypeId,
    quantity: u64,
) {
    if quantity == 0 {
        return;
    }
    let has_match = ctx.db.with_snapshot(|snap| {
        !find_matching_raid_depot_insts_in_snap(snap, None, dest_id, item_type_id).is_empty()
    });
    if !has_match {
        return;
    }
    let res = ctx.db.try_with_mut_snapshot(|snap| -> Result<Vec<i64>, BridgeRpcError> {
        Ok(reconcile_raid_depot_in_snap(snap, char_id, None, dest_id, item_type_id))
    });
    if let Ok(complete_insts) = res {
        for inst_id in complete_insts {
            try_settle_completed_homefront_live(ctx, inst_id);
        }
    }
}

/// Async wrapper around [`on_homefront_item_moved_sync`].
pub async fn on_homefront_item_moved(
    ctx: &ServerContext,
    char_id: i64,
    dest_id: i64,
    item_type_id: TypeId,
    quantity: u64,
) {
    on_homefront_item_moved_sync(ctx, char_id, dest_id, item_type_id, quantity);
}

/// Synchronous live inventory-movement hook verifying depot deposits and withdrawals in `snap.items`.
pub fn on_homefront_inventory_event_sync(
    ctx: &ServerContext,
    char_id: i64,
    sys_id_opt: Option<SolarSystemId>,
    source_or_dest_id: i64,
    item_type_id: TypeId,
) {
    let has_match = ctx.db.with_snapshot(|snap| {
        !find_matching_raid_depot_insts_in_snap(snap, sys_id_opt, source_or_dest_id, item_type_id)
            .is_empty()
    });
    if !has_match {
        return;
    }
    let res = ctx.db.try_with_mut_snapshot(|snap| -> Result<Vec<i64>, BridgeRpcError> {
        Ok(reconcile_raid_depot_in_snap(
            snap,
            char_id,
            sys_id_opt,
            source_or_dest_id,
            item_type_id,
        ))
    });
    if let Ok(complete_insts) = res {
        for inst_id in complete_insts {
            try_settle_completed_homefront_live(ctx, inst_id);
        }
    }
}

/// Live inventory-movement hook invoked via `pve_dungeon_runtime::on_dungeon_item_looted` whenever a pilot
/// transfers an item between space containers / ship cargo (verifies depot deliveries in `snap.items`).
pub async fn on_homefront_inventory_event(
    ctx: &ServerContext,
    char_id: i64,
    sys_id_opt: Option<SolarSystemId>,
    source_or_dest_id: i64,
    item_type_id: TypeId,
) {
    on_homefront_inventory_event_sync(ctx, char_id, sys_id_opt, source_or_dest_id, item_type_id);
}

/// Synchronous capacitor transfer / energy neutralizer hook (DreadAssault & StabilizeRift).
/// Reads live ballpark `CombatState` outside the DB lock (`RT-38`, `PVE-092`) when the target ball
/// is present in `SystemHandle`, falling back to bounded delta math only when no live ball exists.
pub fn on_homefront_cap_warfare_event_sync(
    ctx: &ServerContext,
    char_id: i64,
    sys_id_opt: Option<SolarSystemId>,
    target_id: i64,
    amount_gj: f64,
    is_positive_transfer: bool,
) {
    if !amount_gj.is_finite() || amount_gj <= 0.0 {
        return;
    }
    let pre_rec = ctx.db.with_snapshot(|snap| {
        let resolved_sys_opt = sys_id_opt
            .or_else(|| snap.characters.get(&char_id).map(|c| c.solar_system_id));
        snap.dungeon_runtime
            .homefront_runtimes
            .values()
            .find(|rec| {
                rec.started
                    && !rec.completed
                    && !rec.failed
                    && resolved_sys_opt.is_none_or(|sid| rec.solar_system_id == sid)
                    && match &rec.progress {
                        HomefrontProgressRecord::DreadAssault {
                            dread_ball_id,
                            in_siege_mode,
                            ..
                        } => *dread_ball_id == target_id && is_positive_transfer && !*in_siege_mode,
                        HomefrontProgressRecord::StabilizeRift { array_ball_ids, .. } => {
                            !is_positive_transfer && array_ball_ids.contains(&target_id)
                        }
                        _ => false,
                    }
            })
            .cloned()
    });
    let Some(pre_rec) = pre_rec else {
        return;
    };
    let inst_id = pre_rec.instance_id;
    let live_sample = ctx
        .systems
        .get_handle(pre_rec.solar_system_id)
        .map(|h| sample_live_homefront_ballpark_state(&h.view(), &pre_rec));
    let _ = ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
        let resolved_sys_opt = sys_id_opt
            .or_else(|| snap.characters.get(&char_id).map(|c| c.solar_system_id));
        let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&inst_id) else {
            return Ok(());
        };
        if !rec.started
            || rec.completed
            || rec.failed
            || resolved_sys_opt.is_some_and(|sid| rec.solar_system_id != sid)
        {
            return Ok(());
        }
        let char_entered = rec.entered_pilots.contains_key(&char_id);
        match &mut rec.progress {
            HomefrontProgressRecord::DreadAssault {
                dread_ball_id,
                capacitor_gj,
                capacitor_target_gj,
                in_siege_mode,
                siege_remaining_secs,
                ..
            } if *dread_ball_id == target_id && is_positive_transfer && !*in_siege_mode => {
                if let Some(live_cap) = live_sample.as_ref().and_then(|s| s.dread_cap) {
                    *capacitor_gj =
                        sanitize_clamped_f64(live_cap, 0.0, *capacitor_target_gj, *capacitor_gj);
                } else {
                    *capacitor_gj = (*capacitor_gj + amount_gj).clamp(0.0, *capacitor_target_gj);
                }
                if *capacitor_gj >= *capacitor_target_gj {
                    *in_siege_mode = true;
                    *siege_remaining_secs = 90;
                }
                if char_entered {
                    ensure_contribution(rec, char_id).cap_transferred += amount_gj;
                }
            }
            HomefrontProgressRecord::StabilizeRift {
                array_ball_ids,
                arrays_cap_pct,
                ..
            } if !is_positive_transfer => {
                if let Some(idx) = array_ball_ids.iter().position(|&id| id == target_id) {
                    if let Some(live_caps) = live_sample.as_ref().and_then(|s| s.rift_caps) {
                        *arrays_cap_pct = live_caps;
                    } else if idx < 5 {
                        let drain_pct = (amount_gj / HOMEFRONT_RIFT_ARRAY_MAX_CAP_GJ).clamp(0.0, 1.0);
                        arrays_cap_pct[idx] = (arrays_cap_pct[idx] - drain_pct).clamp(0.0, 1.0);
                    }
                    if char_entered {
                        let c = ensure_contribution(rec, char_id);
                        c.cap_transferred += amount_gj;
                        c.objective_actions += 1;
                    }
                }
            }
            _ => {}
        }
        sanitize_homefront_runtime_record_floats(rec);
        Ok(())
    });
}

/// Live capacitor transfer / energy neutralizer hook (DreadAssault & StabilizeRift).
pub async fn on_homefront_cap_warfare_event(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    target_id: i64,
    amount_gj: f64,
    is_positive_transfer: bool,
) {
    on_homefront_cap_warfare_event_sync(
        ctx,
        char_id,
        Some(sys_id),
        target_id,
        amount_gj,
        is_positive_transfer,
    );
}

/// Synchronous Remote Repair hook (EmergencyAid protectee & DreadAssault Dreadnought).
/// Reads live ballpark `CombatState` outside the DB lock (`RT-38`, `PVE-092`) when the target ball
/// is present in `SystemHandle`, falling back to bounded delta math only when no live ball exists.
pub fn on_homefront_remote_repair_event_sync(
    ctx: &ServerContext,
    char_id: i64,
    sys_id_opt: Option<SolarSystemId>,
    target_id: i64,
    repaired_hp: f64,
) {
    if !repaired_hp.is_finite() || repaired_hp <= 0.0 {
        return;
    }
    let pre_rec = ctx.db.with_snapshot(|snap| {
        let resolved_sys_opt = sys_id_opt
            .or_else(|| snap.characters.get(&char_id).map(|c| c.solar_system_id));
        snap.dungeon_runtime
            .homefront_runtimes
            .values()
            .find(|rec| {
                rec.started
                    && !rec.completed
                    && !rec.failed
                    && resolved_sys_opt.is_none_or(|sid| rec.solar_system_id == sid)
                    && match &rec.progress {
                        HomefrontProgressRecord::EmergencyAid {
                            protectee_ball_id, ..
                        } => *protectee_ball_id == target_id,
                        HomefrontProgressRecord::DreadAssault { dread_ball_id, .. } => {
                            *dread_ball_id == target_id && rec.entered_pilots.contains_key(&char_id)
                        }
                        _ => false,
                    }
            })
            .cloned()
    });
    let Some(pre_rec) = pre_rec else {
        return;
    };
    let inst_id = pre_rec.instance_id;
    let live_protectee_hp = ctx
        .systems
        .get_handle(pre_rec.solar_system_id)
        .and_then(|h| sample_live_homefront_ballpark_state(&h.view(), &pre_rec).protectee_hp);
    let _ = ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
        let resolved_sys_opt = sys_id_opt
            .or_else(|| snap.characters.get(&char_id).map(|c| c.solar_system_id));
        let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&inst_id) else {
            return Ok(());
        };
        if !rec.started
            || rec.completed
            || rec.failed
            || resolved_sys_opt.is_some_and(|sid| rec.solar_system_id != sid)
        {
            return Ok(());
        }
        let char_entered = rec.entered_pilots.contains_key(&char_id);
        match &mut rec.progress {
            HomefrontProgressRecord::EmergencyAid {
                protectee_ball_id,
                protectee_hp,
                protectee_max_hp,
                ..
            } if *protectee_ball_id == target_id => {
                if let Some(lhp) = live_protectee_hp {
                    *protectee_hp =
                        sanitize_clamped_f64(lhp, 0.0, *protectee_max_hp, *protectee_hp);
                } else {
                    *protectee_hp = (*protectee_hp + repaired_hp).min(*protectee_max_hp);
                }
                if char_entered {
                    ensure_contribution(rec, char_id).repair_hp += repaired_hp;
                }
            }
            HomefrontProgressRecord::DreadAssault { dread_ball_id, .. }
                if *dread_ball_id == target_id =>
            {
                if char_entered {
                    ensure_contribution(rec, char_id).repair_hp += repaired_hp;
                }
            }
            _ => {}
        }
        sanitize_homefront_runtime_record_floats(rec);
        Ok(())
    });
}

/// Live Remote Repair hook (EmergencyAid protectee & DreadAssault Dreadnought).
pub async fn on_homefront_remote_repair_event(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    target_id: i64,
    repaired_hp: f64,
) {
    on_homefront_remote_repair_event_sync(ctx, char_id, Some(sys_id), target_id, repaired_hp);
}

pub use super::pve_homefront_runtime::{
    tick_homefront_operations_for_system_sync, tick_homefront_operations_on_clock,
    tick_homefront_operations_sync,
};


pub fn handle_get_homefront_site_instances(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    ServerContext::require_character(session)?;

    let sys_id = if let Some(arg0) = args.first().filter(|a| !matches!(a, PyRep::None)) {
        let raw = arg0.as_i64().ok_or_else(|| BridgeRpcError {
            code: "UnknownSolarSystem".into(),
            message: "GetHomefrontSiteInstances requires an integer solarSystemID".into(),
            client_error: None,
        })?;
        u32::try_from(raw)
            .ok()
            .filter(|id| ctx.sde.solar_systems.contains_key(id))
            .ok_or_else(|| BridgeRpcError {
                code: "UnknownSolarSystem".into(),
                message: format!("Unknown solar system ID {raw}"),
                client_error: None,
            })?
    } else {
        session
            .solar_system_id
            .or_else(|| {
                session.character_id.and_then(|cid| {
                    ctx.db
                        .with_snapshot(|s| s.characters.get(&cid).map(|c| c.solar_system_id))
                })
            })
            .ok_or_else(|| BridgeRpcError {
                code: "NotInSpace".into(),
                message: "Action requires an active solar system session".into(),
                client_error: None,
            })?
    };

    let reply = ctx.db.with_snapshot(|snap| {
        let mut entries: Vec<(u32, i64)> = Vec::new();
        if let Some(list) = snap.pve_special_sites.homefront_sites.get(&sys_id) {
            for s in list {
                let rt_closed = snap
                    .dungeon_runtime
                    .homefront_runtimes
                    .get(&s.instance_id)
                    .is_some_and(|r| r.completed || r.failed);
                if !s.completed && !rt_closed {
                    entries.push((s.dungeon_id, s.instance_id));
                }
            }
        } else if HOMEFRONT_SYSTEMS.contains(&sys_id)
            || is_homefront_exordium_system(&ctx.sde, sys_id)
        {
            for s in select_homefront_site_records(&ctx.sde, sys_id) {
                let rt_closed = snap
                    .dungeon_runtime
                    .homefront_runtimes
                    .get(&s.instance_id)
                    .is_some_and(|r| r.completed || r.failed);
                if !s.completed && !rt_closed {
                    entries.push((s.dungeon_id, s.instance_id));
                }
            }
        }
        entries.sort_unstable_by_key(|&(_, instance_id)| instance_id);
        let items: Vec<PyRep> = entries
            .into_iter()
            .map(|(dungeon_id, instance_id)| {
                PyRep::keyval([
                    ("dungeonID", PyRep::Integer(dungeon_id as i64)),
                    ("instanceID", PyRep::Integer(instance_id)),
                    ("solarSystemID", PyRep::Integer(sys_id as i64)),
                ])
            })
            .collect();
        PyRep::Dict(vec![(PyRep::Integer(sys_id as i64), PyRep::List(items))])
    });

    Ok(reply)
}

#[cfg(test)]
#[path = "pve_homefront_sites_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "pve_homefront_sites_edges_tests.rs"]
mod edges_tests;
