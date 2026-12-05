//! Pure runtime-layer ballpark, DB-snapshot, and SDE helpers decoupled from upper `world-sim`
//! services for `system_actor/{cycles,cycles_tackle}` (`#1681` Track 3d-6).
//!
//! Moved downward from `services/{mining_phased_autotarget,insurgency_services,fw_gameplay_insurgency,
//! doomsday_aoe_tick,quasar_space_services}` plus a read-only extended-state view for Upwell
//! active-pilot lookup so `system_actor` runs with zero upward dependencies on those services while
//! the original service modules re-export these items downward for source compatibility.

#![forbid(unsafe_code)]

use super::post_unlock::{
    execute_post_unlock_ops_for_standalone, PostCommitBallparkOp, PostUnlockCommitCallback,
    PostUnlockOps, PostUnlockSnapOp,
};
use super::types::PendingFobStateShadow;
use eve_db::{
    PersistedInsurgencyCampaign, PersistedSuperweaponCycle, PersistedWarpSuppression,
    WorldRepository, WorldStateSnapshot,
};
use eve_destiny::{BallId, Ballpark, DamageVector};
use eve_sde::classification::cat_ids;
use eve_sde::SdeRegistry;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Arc;

// ---------------------------------------------------------------------------
// 1. Auto-Targeting System (`services/mining_phased_autotarget.rs`)
// ---------------------------------------------------------------------------

const NON_HOSTILE_NPC_GROUPS: &[u32] = &[
    99, 180, 182, 297, 298, 301, 306, 319, 323, 335, 446, 925, 952, 1207, 1872, 1927, 1928, 4073,
    4494, 4572, 4576, 4771,
];

const AMARR_CALDARI_FW_NPC_GROUPS: &[u32] = &[
    1167, 1169, 1175, 1176, 1180, 1183, 4431, 4432, 5063, 5064,
];

const GALLENTE_MINMATAR_FW_NPC_GROUPS: &[u32] = &[
    1166, 1168, 1177, 1178, 1179, 1181, 1182, 1184, 1185, 1186, 4433, 4434, 5065, 5066,
];

/// Returns `ship_id` plus all active ship IDs belonging to fleetmates of `ship_id`'s pilot.
pub fn fleet_ship_ids_for_ship(
    db_opt: Option<&Arc<WorldRepository>>,
    ship_id: BallId,
) -> Vec<BallId> {
    db_opt
        .map(|db| {
            db.with_snapshot(|snap| {
                let owner = snap.items.get(&ship_id).map(|i| i.owner_id).unwrap_or(0);
                let mut ships = vec![ship_id];
                if owner != 0 {
                    for fl in snap.fleets.values() {
                        if fl.members.contains(&owner) {
                            for &mem_cid in &fl.members {
                                if let Some(ch) = snap.characters.get(&mem_cid) {
                                    if ch.active_ship_id > 0 && !ships.contains(&ch.active_ship_id) {
                                        ships.push(ch.active_ship_id);
                                    }
                                }
                            }
                        }
                    }
                }
                ships
            })
        })
        .unwrap_or_else(|| vec![ship_id])
}

/// Returns `true` if an `Entity` (`cat_ids::ENTITY`) with `group_id` is a hostile NPC rat/drone,
/// excluding CONCORD, Police, Gate/Station Sentry Guns, Customs Officials, static/non-combatant
/// entities, and friendly Faction Warfare militia entities.
pub fn is_hostile_npc_group(group_id: u32, char_faction_id: Option<i64>) -> bool {
    if NON_HOSTILE_NPC_GROUPS.contains(&group_id) {
        return false;
    }
    if AMARR_CALDARI_FW_NPC_GROUPS.contains(&group_id) {
        return matches!(char_faction_id, Some(500_002 | 500_004));
    }
    if GALLENTE_MINMATAR_FW_NPC_GROUPS.contains(&group_id) {
        return matches!(char_faction_id, Some(500_001 | 500_003));
    }
    true
}

/// Evaluates a repeating Auto-Targeting System cycle tick inside `ballpark`, locking only
/// hostile NPCs (`cat_ids::ENTITY`, excluding CONCORD/sentry/friendly militia) or non-fleet
/// ships with active offensive cycles targeting `ship_id` while obeying normal lock-time rules
/// using target Dogma `signatureRadius` (`CombatState::signature_radius` -> SDE `attr 552` -> `b.radius`).
#[allow(clippy::too_many_arguments)]
pub fn run_auto_targeter_ballpark_tick(
    ballpark: &mut Ballpark,
    sde: Option<&SdeRegistry>,
    char_faction_id: Option<i64>,
    ship_id: BallId,
    max_range: f64,
    max_locks: usize,
    scan_resolution: f64,
    aggressors: &[BallId],
    fleet_ships: &[BallId],
) {
    let Some(ship_pos) = ballpark.balls.get(&ship_id).map(|b| b.position) else {
        return;
    };
    let existing_locks = ballpark.get_target_locks(ship_id);
    let mut lock_count = existing_locks.len();
    let mut candidates: Vec<(BallId, f64, f64)> = ballpark
        .balls
        .values()
        .filter_map(|b| {
            let dist = (b.position - ship_pos).length();
            if b.id == ship_id
                || fleet_ships.contains(&b.id)
                || ballpark.is_static_ball(b.id)
                || dist > max_range
                || existing_locks.iter().any(|l| l.target_id == b.id)
            {
                return None;
            }
            let is_hostile = if aggressors.contains(&b.id) {
                true
            } else {
                match ballpark.ball_slim_meta(b.id) {
                    Some(m) if m.category_id == cat_ids::ENTITY => {
                        is_hostile_npc_group(m.group_id, char_faction_id)
                    }
                    Some(m) if m.category_id == cat_ids::SHIP => false,
                    Some(_) => false,
                    None => sde.and_then(|reg| reg.types.get(&b.type_id)).is_some_and(|t| {
                        t.category_id == cat_ids::ENTITY
                            && is_hostile_npc_group(t.group_id, char_faction_id)
                    }),
                }
            };
            if !is_hostile {
                return None;
            }
            let sig = ballpark
                .combat_states
                .get(&b.id)
                .map(|cs| cs.signature_radius)
                .filter(|&s| s > 0.0)
                .or_else(|| {
                    sde.and_then(|reg| reg.types.get(&b.type_id))
                        .and_then(|t| t.default_attributes.get(&552).copied())
                        .filter(|&s| s > 0.0)
                })
                .unwrap_or(b.radius);
            Some((b.id, dist, sig))
        })
        .collect();
    candidates.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
    let eff_scan_res = scan_resolution.max(1.0);
    for (cand_id, _dist, sig) in candidates {
        if lock_count >= max_locks {
            break;
        }
        let lock_time_ms =
            eve_destiny::combat::compute_lock_time_seconds(eff_scan_res, sig) * 1000.0;
        ballpark.add_target_lock(
            ship_id,
            eve_destiny::TargetLock {
                target_id: cand_id,
                lock_time_ms,
                remaining_lock_ms: lock_time_ms,
                locked: false,
                max_range_m: Some(max_range),
            },
        );
        lock_count += 1;
    }
}

// ---------------------------------------------------------------------------
// 2. Upwell Extended-State Active-Pilot Read-Only View
// ---------------------------------------------------------------------------

const STRUCT_EXT_STATE_KEY: i64 = -7_700_001;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct StructureActivePilotExtView {
    active_pilot_by_structure: HashMap<i64, i64>,
}

/// Read-only runtime projection of `StructureExtendedState::active_pilot_by_structure` for
/// `source_id` without introducing an upward `runtime -> platform/world-sim` dependency.
pub(crate) fn active_pilot_for_structure_in_snap(
    snap: &WorldStateSnapshot,
    structure_id: i64,
) -> Option<i64> {
    snap.item_custom_names
        .get(&STRUCT_EXT_STATE_KEY)
        .and_then(|raw| serde_json::from_str::<StructureActivePilotExtView>(raw).ok())
        .and_then(|view| view.active_pilot_by_structure.get(&structure_id).copied())
}

// ---------------------------------------------------------------------------
// 3. Insurgency Stronghold Invulnerability & Pirate FOB Siege Damage
// ---------------------------------------------------------------------------

pub const PIRATE_STRONGHOLD_GURISTAS_TYPE: u32 = 79172;
pub const PIRATE_STRONGHOLD_ANGEL_TYPE: u32 = 78260;

pub const PHASE_FORECASTING: &str = "Forecasting";
pub const PHASE_ACTIVE: &str = "Active";
pub const PHASE_WINDDOWN: &str = "WindDown";

/// V24 Havoc five-stage Insurgency Corruption / Suppression thresholds (`200..=1_000` normalized
/// scale corresponding to `20% / 40% / 60% / 80% / 100%` stage progress).
pub const INSURGENCY_STAGE_THRESHOLDS: [u64; 5] = [200, 400, 600, 800, 1000];

/// Pirate FOB base armor reinforcement duration (3 hours = `10,800 s`, `± 3,600 s` jitter).
pub const FOB_ARMOR_REINFORCEMENT_BASE_SECS: u64 = 3 * 3_600;
/// Deterministic structure ID base for campaign Pirate FOBs (`1_897_000_000 + campaign_id`).
pub const PIRATE_FOB_STRUCTURE_BASE_ID: i64 = 1_897_000_000;

/// Insurgency stage (0..=5) for corruption / suppression points.
///
/// Five equal 200-point stages (`20%` per stage on the normalized `0..=1,000` scale), mirrored by
/// [`INSURGENCY_STAGE_THRESHOLDS`].
pub fn insurgency_stage(points: i64) -> u8 {
    ((points.max(0) as f64 / 200.0).ceil() as u8).min(5)
}

/// Computes the current campaign phase and end time from server clock.
pub fn get_campaign_phase_and_timer(
    campaign: &PersistedInsurgencyCampaign,
    now: u64,
) -> (&'static str, u64) {
    if now < campaign.forecasting_end_unix {
        (PHASE_FORECASTING, campaign.forecasting_end_unix)
    } else if now < campaign.active_end_unix {
        (PHASE_ACTIVE, campaign.active_end_unix)
    } else {
        (PHASE_WINDDOWN, campaign.winddown_end_unix)
    }
}

/// Returns the unified Pirate FOB entity ID (`PIRATE_FOB_STRUCTURE_BASE_ID + campaign_id`).
#[inline]
pub(crate) fn unified_fob_id(campaign_id: i64) -> i64 {
    PIRATE_FOB_STRUCTURE_BASE_ID + campaign_id
}

fn splitmix64_fob(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Deterministic `[-3600, +3600]` second jitter for Pirate FOB 3h (`± 1h`) armor reinforcement.
pub fn fob_reinforcement_jitter_secs(campaign_id: i64, now_unix: u64) -> i64 {
    let h = splitmix64_fob((campaign_id as u64) ^ (now_unix / 3_600));
    ((h % 7_201) as i64) - 3_600
}

/// Finds the campaign ID owning `ball_id` in `solar_system_id` if it matches the campaign's unified FOB.
pub(crate) fn match_fob_campaign_for_ball_in_snap(
    snap: &WorldStateSnapshot,
    solar_system_id: u32,
    ball_id: i64,
) -> Option<i64> {
    if let Some(st) = snap.structures.get(&ball_id) {
        if st.solar_system_id == solar_system_id
            && matches!(
                st.type_id,
                PIRATE_STRONGHOLD_GURISTAS_TYPE | PIRATE_STRONGHOLD_ANGEL_TYPE
            )
        {
            if let Some(&cid) = snap
                .insurgency_runtime
                .campaigns
                .iter()
                .find(|(&id, c)| {
                    c.fob_solar_system_id == solar_system_id && unified_fob_id(id) == ball_id
                })
                .map(|(id, _)| id)
            {
                return Some(cid);
            }
        }
    }
    for (&cid, camp) in &snap.insurgency_runtime.campaigns {
        if camp.fob_solar_system_id == solar_system_id && ball_id == unified_fob_id(cid) {
            return Some(cid);
        }
    }
    None
}

/// Checks whether a unified Pirate FOB in `camp_id` is currently attackable (Stage-5 Suppression goal
/// met before initial reinforcement, and not inside `ArmorReinforced` timer or non-`Active` phase).
pub(crate) fn is_fob_invulnerable_in_snap(
    snap: &WorldStateSnapshot,
    camp_id: i64,
    ball_id: i64,
    now_unix: u64,
) -> bool {
    let Some(camp) = snap.insurgency_runtime.campaigns.get(&camp_id) else {
        return false;
    };
    let (phase, _) = get_campaign_phase_and_timer(camp, now_unix);
    if phase != PHASE_ACTIVE {
        return true;
    }
    let emp_mod = snap
        .insurgency_runtime
        .empire_ambition_modifier
        .get(&camp.pirate_faction_id)
        .copied()
        .unwrap_or(0)
        .min(5);
    let supp_goal = usize::from(5 + emp_mod);
    let s5 = camp
        .suppression_points
        .values()
        .filter(|&&pts| insurgency_stage(pts) >= 5)
        .count();
    let existing_reinf = snap
        .insurgency_runtime
        .fob_armor_reinforced_until
        .get(&camp_id)
        .copied();
    if existing_reinf.is_none() && s5 < supp_goal {
        return true;
    }
    if let Some(until) = existing_reinf {
        if now_unix < until {
            return true;
        }
    }
    if let Some(st) = snap.structures.get(&ball_id) {
        if st.state == "Destroyed"
            || (st.state == "ArmorReinforced" && now_unix < st.reinforced_until_unix)
        {
            return true;
        }
    }
    false
}

/// Returns true if `ball_id` in `solar_system_id` is an insurgency FOB/stronghold that is currently
/// invulnerable (non-`Active` campaign phase, Stage-5 suppression goal not yet met, or `ArmorReinforced`).
// parity: feat:pve.pirate-strongholds
pub fn is_stronghold_invulnerable_in_db(
    db: &WorldRepository,
    solar_system_id: u32,
    ball_id: i64,
) -> bool {
    let now = db.clock().now_unix_secs();
    db.with_snapshot(|snap| {
        if let Some(camp_id) = match_fob_campaign_for_ball_in_snap(snap, solar_system_id, ball_id)
        {
            return is_fob_invulnerable_in_snap(snap, camp_id, ball_id, now);
        }
        false
    })
}

/// Handles ballpark/weapon damage against a unified Pirate FOB inside `SystemActor`, enforcing
/// Stage-5 Suppression gating and `3h ± 1h` `ArmorReinforced` timers in sync with `UpwellStructureRecord`.
#[derive(Debug, Clone, Copy)]
pub(crate) enum FobBallDamageDbOp {
    ShieldPhase {
        camp_id: i64,
        ball_id: i64,
        new_s: f64,
        new_a: f64,
        hull: f64,
        now_unix: u64,
        became_reinf: bool,
        until: u64,
    },
    ArmorPhase {
        ball_id: i64,
        destroyed: bool,
        new_h: f64,
        now_unix: u64,
    },
}

pub(crate) fn apply_fob_ball_damage_in_snap(
    snap: &mut WorldStateSnapshot,
    op: &FobBallDamageDbOp,
) {
    match op {
        FobBallDamageDbOp::ShieldPhase {
            camp_id,
            ball_id,
            new_s,
            new_a,
            hull,
            now_unix,
            became_reinf,
            until,
        } => {
            let already_past_shield = snap
                .insurgency_runtime
                .fob_armor_reinforced_until
                .contains_key(camp_id)
                || snap.structures.get(ball_id).is_some_and(|st| {
                    matches!(
                        st.state.as_str(),
                        "ArmorReinforced" | "HullVulnerable" | "Destroyed"
                    )
                });
            if already_past_shield {
                return;
            }
            if *became_reinf {
                snap.insurgency_runtime
                    .fob_armor_reinforced_until
                    .insert(*camp_id, *until);
            }
            if let Some(st) = snap.structures.get_mut(ball_id) {
                st.shield_hp = *new_s;
                st.armor_hp = if *became_reinf { 0.0 } else { *new_a };
                st.hull_hp = *hull;
                st.last_damage_unix = *now_unix;
                if *became_reinf {
                    st.state = "ArmorReinforced".into();
                    st.reinforced_until_unix = *until;
                } else if *new_s <= 1e-6 {
                    st.state = "ArmorVulnerable".into();
                }
            }
        }
        FobBallDamageDbOp::ArmorPhase {
            ball_id,
            destroyed,
            new_h,
            now_unix,
        } => {
            let terminal_or_reinforced = snap.structures.get(ball_id).is_some_and(|st| {
                st.state == "Destroyed"
                    || (st.state == "ArmorReinforced" && *now_unix < st.reinforced_until_unix)
            });
            if terminal_or_reinforced {
                return;
            }
            if let Some(st) = snap.structures.get_mut(ball_id) {
                st.shield_hp = 0.0;
                st.armor_hp = 0.0;
                st.last_damage_unix = *now_unix;
                if *destroyed {
                    st.hull_hp = 0.0;
                    st.state = "Destroyed".into();
                } else {
                    st.hull_hp = *new_h;
                    st.state = "HullVulnerable".into();
                }
            }
        }
    }
}

impl PostUnlockSnapOp for FobBallDamageDbOp {
    fn apply_in_snap(
        &self,
        snap: &mut WorldStateSnapshot,
        _sde_opt: Option<&SdeRegistry>,
        _post_commit_bp_ops: &mut Vec<PostCommitBallparkOp>,
        _post_commit_callbacks: &mut Vec<PostUnlockCommitCallback>,
    ) {
        apply_fob_ball_damage_in_snap(snap, self);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_fob_ball_damage_in_actor_collecting(
    db_opt: Option<&WorldRepository>,
    solar_system_id: u32,
    ball_id: i64,
    damage: DamageVector,
    ballpark: &mut Ballpark,
    now_unix: u64,
    mut fob_shadow: Option<(&mut HashMap<i64, PendingFobStateShadow>, u64)>,
    post_unlock: &mut PostUnlockOps,
) -> Option<(f64, bool, Option<eve_destiny::Ball>)> {
    let db = db_opt?;
    let camp_id = db.with_snapshot(|snap| {
        match_fob_campaign_for_ball_in_snap(snap, solar_system_id, ball_id)
    })?;
    let ball_snap = ballpark.balls.get(&ball_id).cloned();
    let grid_id = ballpark.ball_grid_ids.get(&ball_id).copied();

    enum ActorFobOutcome {
        Invulnerable,
        ShieldPhase { shield: f64, armor: f64, hull: f64 },
        ArmorPhase { hull: f64, reinf_until: Option<u64> },
    }

    let shadow_entry = fob_shadow
        .as_ref()
        .and_then(|(sh, _)| sh.get(&ball_id).copied());

    let prep = if let Some(sh) = shadow_entry.filter(|sh| {
        sh.destroyed || sh.reinforced_until_unix.is_some_and(|u| now_unix < u)
    }) {
        let _ = sh;
        ActorFobOutcome::Invulnerable
    } else {
        db.with_snapshot(|snap| {
            if is_fob_invulnerable_in_snap(snap, camp_id, ball_id, now_unix) {
                return ActorFobOutcome::Invulnerable;
            }
            let db_reinf = snap
                .insurgency_runtime
                .fob_armor_reinforced_until
                .get(&camp_id)
                .copied();
            let eff_reinf = shadow_entry
                .and_then(|sh| sh.reinforced_until_unix)
                .or(db_reinf);
            let (s, a, h) = shadow_entry
                .map(|sh| (sh.shield_hp, sh.armor_hp, sh.hull_hp))
                .unwrap_or_else(|| {
                    snap.structures
                        .get(&ball_id)
                        .map(|st| (st.shield_hp, st.armor_hp, st.hull_hp))
                        .unwrap_or((2_500.0, 2_500.0, 3_500.0))
                });
            if eff_reinf.is_none() {
                ActorFobOutcome::ShieldPhase {
                    shield: s,
                    armor: a,
                    hull: h,
                }
            } else {
                ActorFobOutcome::ArmorPhase {
                    hull: h,
                    reinf_until: eff_reinf,
                }
            }
        })
    };

    match prep {
        ActorFobOutcome::Invulnerable => Some((0.0, false, ball_snap)),
        ActorFobOutcome::ShieldPhase {
            shield,
            armor,
            hull,
        } => {
            let (applied, new_s, new_a, s_ratio, a_ratio, h_ratio) = {
                let cs = ballpark.combat_states.entry(ball_id).or_default();
                cs.max_shield_hp = 2_500.0;
                cs.max_armor_hp = 2_500.0;
                cs.max_structure_hp = 3_500.0;
                cs.shield_hp = shield.clamp(0.0, 2_500.0);
                cs.armor_hp = armor.clamp(0.0, 2_500.0);
                let orig_hull = hull.clamp(0.0, 3_500.0);
                // Prevent excess weapon damage in phase 1 from bleeding through armor into hull.
                cs.structure_hp = 1.0e18;
                let (raw_applied, _) = cs.apply_damage(damage);
                cs.structure_hp = orig_hull;
                if cs.armor_hp <= 1e-6 {
                    cs.armor_hp = 0.0;
                }
                let dealt = raw_applied.min(shield + armor);
                let sr = (cs.shield_hp / cs.max_shield_hp).clamp(0.0, 1.0);
                let ar = (cs.armor_hp / cs.max_armor_hp).clamp(0.0, 1.0);
                let hr = (cs.structure_hp / cs.max_structure_hp).clamp(0.0, 1.0);
                (dealt, cs.shield_hp, cs.armor_hp, sr, ar, hr)
            };
            let became_reinf = new_a <= 1e-6;
            let until = if became_reinf {
                let jitter = fob_reinforcement_jitter_secs(camp_id, now_unix);
                let secs = ((FOB_ARMOR_REINFORCEMENT_BASE_SECS as i64) + jitter).max(7_200) as u64;
                now_unix + secs
            } else {
                0
            };
            if let Some((sh, seq)) = fob_shadow.as_mut() {
                sh.insert(
                    ball_id,
                    PendingFobStateShadow {
                        shield_hp: new_s,
                        armor_hp: if became_reinf { 0.0 } else { new_a },
                        hull_hp: hull,
                        reinforced_until_unix: became_reinf.then_some(until),
                        destroyed: false,
                        work_seq: *seq,
                    },
                );
            }
            post_unlock.push_custom_snap_op(FobBallDamageDbOp::ShieldPhase {
                camp_id,
                ball_id,
                new_s,
                new_a,
                hull,
                now_unix,
                became_reinf,
                until,
            });
            ballpark.emit_damage_and_destruction_events(
                ball_id, grid_id, s_ratio, a_ratio, h_ratio, false,
            );
            Some((applied, false, ball_snap))
        }
        ActorFobOutcome::ArmorPhase { hull, reinf_until } => {
            let (applied, destroyed, new_h, s_ratio, a_ratio, h_ratio) = {
                let cs = ballpark.combat_states.entry(ball_id).or_default();
                cs.max_shield_hp = 2_500.0;
                cs.max_armor_hp = 2_500.0;
                cs.max_structure_hp = 3_500.0;
                cs.shield_hp = 0.0;
                cs.armor_hp = 0.0;
                cs.structure_hp = hull.clamp(0.0, 3_500.0);
                let (applied, destroyed) = cs.apply_damage(damage);
                let hr = (cs.structure_hp / cs.max_structure_hp).clamp(0.0, 1.0);
                (applied, destroyed, cs.structure_hp, 0.0, 0.0, hr)
            };
            if let Some((sh, seq)) = fob_shadow.as_mut() {
                sh.insert(
                    ball_id,
                    PendingFobStateShadow {
                        shield_hp: 0.0,
                        armor_hp: 0.0,
                        hull_hp: new_h,
                        reinforced_until_unix: reinf_until,
                        destroyed,
                        work_seq: *seq,
                    },
                );
            }
            post_unlock.push_custom_snap_op(FobBallDamageDbOp::ArmorPhase {
                ball_id,
                destroyed,
                new_h,
                now_unix,
            });
            ballpark.emit_damage_and_destruction_events(
                ball_id, grid_id, s_ratio, a_ratio, h_ratio, destroyed,
            );
            Some((applied, destroyed, ball_snap))
        }
    }
}

// ---------------------------------------------------------------------------
// 4. Bosonic Doomsday / GTFO Warp-Suppression Ballpark Step
// ---------------------------------------------------------------------------

pub(crate) const GTFO_WARP_SUPPRESSION_STRENGTH: i32 = 25;

#[derive(Debug, Clone, Copy)]
pub(crate) struct BosonicDoomsdayRuntimeDbOp {
    pub sys_id: u32,
    pub now_unix: u64,
}

pub(crate) fn apply_bosonic_doomsday_runtime_in_snap(
    snap: &mut WorldStateSnapshot,
    op: &BosonicDoomsdayRuntimeDbOp,
) {
    let rt = &mut snap.superweapon_runtime;
    for cycle in &mut rt.active_cycles {
        if cycle.sys_id == op.sys_id
            && op.now_unix >= cycle.immobilize_until_unix
            && !cycle.mobility_restored
        {
            cycle.mobility_restored = true;
        }
    }
    rt.active_cycles
        .retain(|c| c.sys_id != op.sys_id || !c.mobility_restored || c.ticks_applied < c.total_ticks);
    rt.warp_suppressions
        .retain(|sup| sup.sys_id != op.sys_id || op.now_unix < sup.suppressed_until_unix);
}

impl PostUnlockSnapOp for BosonicDoomsdayRuntimeDbOp {
    fn apply_in_snap(
        &self,
        snap: &mut WorldStateSnapshot,
        _sde_opt: Option<&SdeRegistry>,
        _post_commit_bp_ops: &mut Vec<PostCommitBallparkOp>,
        _post_commit_callbacks: &mut Vec<PostUnlockCommitCallback>,
    ) {
        apply_bosonic_doomsday_runtime_in_snap(snap, self);
    }
}

/// Synchronously reconciles Titan superweapon self-immobility and GTFO 60s warp-drive
/// suppression inside the `system_actor` ballpark tick, collecting runtime DB updates into `post_unlock` (`#1170`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn step_bosonic_doomsday_in_ballpark_collecting(
    ballpark: &mut Ballpark,
    base_scramble_strengths: &mut HashMap<BallId, i32>,
    _sde_opt: Option<&Arc<SdeRegistry>>,
    db_opt: Option<&Arc<WorldRepository>>,
    sys_id: u32,
    now_unix: u64,
    _destroyed_balls: &mut Vec<(i64, Option<i64>)>,
    mut restored_shadow: Option<(
        &mut HashMap<(BallId, u64, u32), u64>,
        &mut HashMap<(BallId, u64), u64>,
        u64,
    )>,
    post_unlock: &mut PostUnlockOps,
) {
    let Some(db) = db_opt else {
        return;
    };
    let (sys_cycles, sys_suppressions, needs_db_prune) = db.with_snapshot(|s| {
        let rt = &s.superweapon_runtime;
        if rt.active_cycles.is_empty() && rt.warp_suppressions.is_empty() {
            return (Vec::new(), Vec::new(), false);
        }
        let cycles: Vec<PersistedSuperweaponCycle> = rt
            .active_cycles
            .iter()
            .filter(|c| c.sys_id == sys_id)
            .cloned()
            .collect();
        let sups: Vec<PersistedWarpSuppression> = rt
            .warp_suppressions
            .iter()
            .filter(|sup| sup.sys_id == sys_id)
            .cloned()
            .collect();
        let dirty = cycles.iter().any(|c| {
            (now_unix >= c.immobilize_until_unix && !c.mobility_restored)
                || (c.mobility_restored && c.ticks_applied >= c.total_ticks)
                || (now_unix >= c.immobilize_until_unix && c.ticks_applied >= c.total_ticks)
        }) || sups.iter().any(|sup| now_unix >= sup.suppressed_until_unix);
        (cycles, sups, dirty)
    });
    if sys_cycles.is_empty() && sys_suppressions.is_empty() {
        return;
    }

    for cycle in &sys_cycles {
        let cycle_key = (cycle.ship_id, cycle.started_at_unix, cycle.mod_type_id);
        let already_restored = restored_shadow
            .as_ref()
            .is_some_and(|(cyc_sh, _, _)| cyc_sh.contains_key(&cycle_key));
        if now_unix >= cycle.immobilize_until_unix && !cycle.mobility_restored {
            if already_restored {
                continue;
            }
            if let Some((cyc_sh, _, seq)) = restored_shadow.as_mut() {
                cyc_sh.insert(cycle_key, *seq);
            }
            base_scramble_strengths.insert(cycle.ship_id, cycle.orig_warp_scramble_strength);
            if let Some(cs) = ballpark.combat_states.get_mut(&cycle.ship_id) {
                cs.warp_scramble_strength = cycle.orig_warp_scramble_strength;
                cs.disallow_assistance = cycle.orig_disallow_assistance;
                if cs.external_velocity_multiplier == Some(0.0) {
                    cs.external_velocity_multiplier = None;
                }
                if cs.base_max_velocity.is_none() && cycle.orig_max_velocity > 0.0 {
                    cs.base_max_velocity = Some(cycle.orig_max_velocity);
                }
            }
            ballpark.recompute_ball_attributes(cycle.ship_id);
            if ballpark
                .combat_states
                .get(&cycle.ship_id)
                .is_none_or(|cs| cs.base_max_velocity.is_none())
            {
                if let Some(titan_ball) = ballpark.balls.get_mut(&cycle.ship_id) {
                    titan_ball.max_velocity = cycle.orig_max_velocity;
                }
            }
        } else if !cycle.mobility_restored && !already_restored {
            base_scramble_strengths.insert(cycle.ship_id, 100);
            if let Some(cs) = ballpark.combat_states.get_mut(&cycle.ship_id) {
                cs.warp_scramble_strength = cs.warp_scramble_strength.max(100);
                cs.disallow_assistance = true;
                cs.is_tethered = false;
                if cs.base_max_velocity.is_none() && cycle.orig_max_velocity > 0.0 {
                    cs.base_max_velocity = Some(cycle.orig_max_velocity);
                }
                cs.external_velocity_multiplier = Some(0.0);
            }
            ballpark.recompute_ball_attributes(cycle.ship_id);
            if let Some(titan_ball) = ballpark.balls.get_mut(&cycle.ship_id) {
                titan_ball.max_velocity = 0.0;
            }
        }
    }

    for sup in &sys_suppressions {
        let sup_key = (sup.ship_id, sup.suppressed_until_unix);
        let already_restored = restored_shadow
            .as_ref()
            .is_some_and(|(_, sup_sh, _)| sup_sh.contains_key(&sup_key));
        if now_unix >= sup.suppressed_until_unix {
            if already_restored {
                continue;
            }
            if let Some((_, sup_sh, seq)) = restored_shadow.as_mut() {
                sup_sh.insert(sup_key, *seq);
            }
            base_scramble_strengths.insert(sup.ship_id, sup.orig_warp_scramble_strength);
            if let Some(cs) = ballpark.combat_states.get_mut(&sup.ship_id) {
                cs.warp_scramble_strength = sup.orig_warp_scramble_strength;
            }
        } else if !already_restored {
            let enforced = sup
                .orig_warp_scramble_strength
                .max(GTFO_WARP_SUPPRESSION_STRENGTH);
            base_scramble_strengths.insert(sup.ship_id, enforced);
            if let Some(cs) = ballpark.combat_states.get_mut(&sup.ship_id) {
                cs.warp_scramble_strength = cs.warp_scramble_strength.max(enforced);
            }
        }
    }

    if needs_db_prune {
        post_unlock.push_custom_snap_op(BosonicDoomsdayRuntimeDbOp { sys_id, now_unix });
    }
}

/// Synchronously reconciles Titan superweapon self-immobility and GTFO 60s warp-drive
/// suppression inside the `system_actor` ballpark tick using persisted `WorldStateSnapshot` state.
/// Standalone/test wrapper that executes collected post-unlock ops immediately (`assert_no_actor_locks_before_db_tx`).
pub fn step_bosonic_doomsday_in_ballpark(
    ballpark: &mut Ballpark,
    base_scramble_strengths: &mut HashMap<BallId, i32>,
    _sde_opt: Option<&Arc<SdeRegistry>>,
    db_opt: Option<&Arc<WorldRepository>>,
    sys_id: u32,
    now_unix: u64,
    _destroyed_balls: &mut Vec<(i64, Option<i64>)>,
) {
    let mut ops = PostUnlockOps::default();
    step_bosonic_doomsday_in_ballpark_collecting(
        ballpark,
        base_scramble_strengths,
        _sde_opt,
        db_opt,
        sys_id,
        now_unix,
        _destroyed_balls,
        None,
        &mut ops,
    );
    execute_post_unlock_ops_for_standalone(
        db_opt.map(|d| &**d),
        db_opt,
        None,
        ops,
        Some(ballpark),
        None,
    );
}
