//! Background cluster scheduler (`plan:SP-7`), ballpark object reload (`feat:lifecycle.world-restart-space-objects`,
//! `feat:lifecycle.wreck-restart`, `feat:lifecycle.structure-restart`, `feat:lifecycle.mobile_warp_disruptor-lifecycle`),
//! server-driven self-destruct (`feat:lifecycle.self-destruct-server-timer`), Abyssal disconnect collapse
//! (`feat:lifecycle.abyssal-disconnect`), and daily downtime wreck/mission maintenance
//! (`feat:lifecycle.wreck-downtime`, `feat:lifecycle.mission-downtime-respawn`).

#![forbid(unsafe_code)]

use super::{
    load_sp6_state_from_snap, safe_logoff_blocking_space_conditions,
    sde_mobile_warp_disruptor_decay_secs, sde_ship_physics, unix_to_filetime, with_mut_sp6_state,
    AbyssalPersistedSession, DisconnectedShipEntry, DueSelfDestructEntry, SafeLogoffEntry,
    Sp6PersistedState, JETCAN_DECAY_LIFETIME_SECS, WRECK_DECAY_LIFETIME_SECS,
};

pub const PLANETARY_LAUNCH_DECAY_SECS: u64 = 5 * 86_400; // 5d (432,000s)
use crate::router::{NotificationTarget, ServerContext};
use crate::system_actor::PendingAnchoringDisruptor;
use eve_db::{InventoryFlag, InventoryItemRecord, WorldRepository, WorldStateSnapshot};
use eve_destiny::{Ball, Ballpark, CombatState, MovementMode, SlimItemMeta, WarpPhase, AU_METERS};
use eve_dogma::{FitRev, PersistedFitInputs, ShipFittingEngine};
use eve_sde::{SdeRegistry, SolarSystemId};
use glam::DVec3;
use std::collections::HashMap;
use std::sync::Arc;

/// Economy runtime hook port inverted from `economy` (`quasar_economy_planetary_industry`) into
/// `world-sim` (`sp6_lifecycle::cluster_tick`) via [`register_cluster_tick_economy_hooks`]
/// (`#1682`).
#[derive(Clone, Copy)]
pub struct ClusterTickEconomyHooks {
    pub tick_all_colonies_background: fn(&ServerContext, u64),
}

/// Registers economy background-tick hooks onto `sde` during `ServerContext` initialization.
pub fn register_cluster_tick_economy_hooks(
    sde: &SdeRegistry,
    hooks: ClusterTickEconomyHooks,
) {
    sde.set_runtime_hook(hooks);
}

fn try_cluster_tick_economy_hooks(sde: &SdeRegistry) -> Option<Arc<ClusterTickEconomyHooks>> {
    sde.get_runtime_hook::<ClusterTickEconomyHooks>()
}

fn default_combat_state_for_type(sde: &SdeRegistry, type_id: u32) -> CombatState {
    let a = sde.types.get(&type_id).map(|t| &t.default_attributes);
    let shield = a
        .and_then(|m| m.get(&eve_sde::attr_ids::SHIELD_CAPACITY).copied())
        .unwrap_or(100.0);
    let armor = a
        .and_then(|m| m.get(&eve_sde::attr_ids::ARMOR_HP).copied())
        .unwrap_or(100.0);
    let hull = a
        .and_then(|m| m.get(&eve_sde::attr_ids::HP_STRUCT).copied())
        .unwrap_or(500.0);
    CombatState {
        shield_hp: shield,
        max_shield_hp: shield,
        armor_hp: armor,
        max_armor_hp: armor,
        structure_hp: hull,
        max_structure_hp: hull,
        ..CombatState::default()
    }
}

/// Evaluates Dogma-bonused ship HP, resonances, capacitor, and flight physics directly from
/// a persisted [`WorldStateSnapshot`] so restart hydration preserves skill/implant/module
/// maximums instead of clamping down to raw SDE defaults (`#1453`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_bonused_ship_state_from_snap(
    snap: &WorldStateSnapshot,
    sp6: &Sp6PersistedState,
    sde: &SdeRegistry,
    now_unix: u64,
    char_id: Option<i64>,
    ship_id: i64,
    ship_type_id: u32,
    fallback_mass: f64,
    fallback_max_vel: f64,
    fallback_inertia: f64,
    fallback_warp_au_s: f64,
) -> (CombatState, f64, f64, f64, f64) {
    let fallback_cs = default_combat_state_for_type(sde, ship_type_id);
    let mut cs = if let Some(ship_type) = sde.types.get(&ship_type_id) {
        let mut skills: HashMap<u32, u8> = HashMap::new();
        let mut implants: Vec<u32> = Vec::new();
        let mut boosters: Vec<u32> = Vec::new();
        if let Some(cid) = char_id {
            let (is_alpha, race_id) = snap
                .characters
                .get(&cid)
                .map(|c| (c.clone_grade <= 1, c.race_id))
                .unwrap_or((false, 1));
            if let Some(char_skills) = snap.skills.get(&cid) {
                for (&tid, rec) in char_skills {
                    let lvl = if is_alpha {
                        rec.level.min(
                            crate::services::jump_clone_names::alpha_skill_cap_for_character(
                                sde, race_id, tid,
                            ),
                        )
                    } else {
                        rec.level
                    };
                    skills.insert(tid, lvl);
                }
            }
            let now_ft = unix_to_filetime(now_unix);
            for (tid, lvl) in
                crate::services::jump_clone_names::get_active_expert_system_skills(
                    snap, cid, now_ft,
                )
            {
                let entry = skills.entry(tid).or_insert(0);
                if lvl > *entry {
                    *entry = lvl;
                }
            }
            if let Some(imp) = snap.active_implants.get(&cid) {
                implants = imp.clone();
            }
            for it in snap
                .items
                .items_in_location_with_flag(cid, InventoryFlag::Booster)
            {
                let not_expired = it
                    .dynamic_attributes
                    .get(&crate::services::implant_plugging::DYN_ATTR_BOOSTER_EXPIRY_UNIX)
                    .is_none_or(|&exp| exp > 0.0 && (exp as u64) > now_unix);
                if not_expired {
                    boosters.push(it.type_id);
                }
            }
        }

        let mut fit = ShipFittingEngine::from_sde(ship_id, ship_type_id, sde)
            .with_character_skills(skills)
            .with_implants(implants)
            .with_boosters(boosters);

        let mut slot_charges: HashMap<u16, (u32, u32)> = HashMap::new();
        let mut fittable_items: Vec<&InventoryItemRecord> = Vec::new();
        for item in snap.items.items_in_location(ship_id) {
            let flag_u16 = item.flag as u16;
            if !matches!(flag_u16, 11..=34 | 92..=94 | 125..=129) {
                continue;
            }
            if sde.types.get(&item.type_id).is_some_and(|t| t.category_id == 8) {
                slot_charges.insert(flag_u16, (item.type_id, item.quantity.max(1) as u32));
            } else {
                fittable_items.push(item);
            }
        }
        fittable_items.sort_by_key(|item| {
            let f = item.flag as u16;
            let tier = match f {
                125..=129 => 0u8,
                92..=94 => 1u8,
                _ => 2u8,
            };
            (tier, f, item.item_id)
        });

        let mut want_online_ids: Vec<i64> = Vec::new();
        for item in fittable_items {
            let flag_u16 = item.flag as u16;
            let fit_res = if item.dynamic_attributes.is_empty() {
                fit.fit_module_with_state(item.item_id, item.type_id, flag_u16, false, sde)
            } else {
                fit.fit_module_with_dynamic_attributes(
                    item.item_id,
                    item.type_id,
                    flag_u16,
                    false,
                    item.dynamic_attributes.clone(),
                    sde,
                )
            };
            if fit_res.is_err() {
                continue;
            }
            if let Some(m) = fit.modules.get_mut(&item.item_id) {
                if let Some(&dmg) = item.dynamic_attributes.get(&eve_sde::attr_ids::DAMAGE) {
                    m.damage_hp = dmg;
                }
            }
            if let Some(&(ctid, cqty)) = slot_charges.get(&flag_u16) {
                let _ = fit.load_charge(item.item_id, ctid, cqty.max(1), sde);
            } else if let Some(&act_tid) = snap.module_active_charges.get(&item.item_id) {
                let _ = fit.load_charge(item.item_id, act_tid, 1, sde);
            }
            let want_online = snap.module_online_states.get(&item.item_id).copied().unwrap_or(true);
            if !eve_dogma::is_toggleable_module_slot_flag(flag_u16) {
                if want_online {
                    let check_skills = char_id.is_some()
                        && matches!(
                            eve_sde::classification::classify_slot_flag(flag_u16),
                            eve_sde::classification::SlotKind::Subsystem
                        );
                    let _ = fit.online_fitted_slot_for_fit_or_rebuild(
                        item.item_id,
                        check_skills,
                        sde,
                    );
                }
            } else if want_online {
                want_online_ids.push(item.item_id);
            }
        }

        for item_id in want_online_ids {
            let onlined = if char_id.is_some() {
                fit.online_fitted_slot_for_fit_or_rebuild(item_id, true, sde)
                    .or_else(|_| fit.online_fitted_slot_for_fit_or_rebuild(item_id, false, sde))
                    .is_ok()
            } else {
                fit.online_fitted_slot_for_fit_or_rebuild(item_id, false, sde)
                    .is_ok()
            };
            if onlined && snap.module_active_states.contains(&item_id) {
                let _ = fit.activate_module(item_id, false, sde);
            }
        }

        if let Some(pfi) = snap.ship_fit_inputs.get(&ship_id) {
            fit.apply_persisted_inputs(
                &PersistedFitInputs {
                    active_stance_type_id: pfi.active_stance_type_id,
                    last_stance_switch_ms: pfi.last_stance_switch_ms,
                    overloaded_modules: pfi.overloaded_modules.clone(),
                },
                sde,
            );
        }

        fit.recalculate_stats(sde);
        let b = fit.to_projection(FitRev(0), sde).baseline;

        let max_shield_hp = if b.max_shield_hp > 0.0
            || ship_type
                .default_attributes
                .contains_key(&eve_sde::attr_ids::SHIELD_CAPACITY)
        {
            b.max_shield_hp.max(0.0)
        } else {
            fallback_cs.max_shield_hp
        };
        let max_armor_hp = if b.max_armor_hp > 0.0
            || ship_type
                .default_attributes
                .contains_key(&eve_sde::attr_ids::ARMOR_HP)
        {
            b.max_armor_hp.max(0.0)
        } else {
            fallback_cs.max_armor_hp
        };
        let max_structure_hp = if b.max_structure_hp > 0.0
            || ship_type
                .default_attributes
                .contains_key(&eve_sde::attr_ids::HP_STRUCT)
        {
            b.max_structure_hp.max(0.0)
        } else {
            fallback_cs.max_structure_hp
        };
        let max_capacitor = if b.max_capacitor > 0.0 {
            b.max_capacitor
        } else {
            250.0
        };
        let max_vel = if b.max_velocity > 0.0 {
            b.max_velocity
        } else {
            fallback_max_vel
        };
        let inertia = if b.agility > 0.0 {
            b.agility.max(0.001)
        } else {
            fallback_inertia
        };
        let mass = if b.mass > 0.0 { b.mass } else { fallback_mass };
        let warp_speed_au_s = if b.warp_speed_au_s > 0.0 {
            b.warp_speed_au_s.clamp(1.5, 12.0)
        } else {
            fallback_warp_au_s
        };

        let mut built = CombatState {
            shield_hp: max_shield_hp,
            max_shield_hp,
            armor_hp: max_armor_hp,
            max_armor_hp,
            structure_hp: max_structure_hp,
            max_structure_hp,
            capacitor: max_capacitor,
            max_capacitor,
            signature_radius: b.signature_radius.max(0.0),
            base_signature_radius: Some(b.signature_radius.max(0.0)),
            shield_recharge_time_ms: b.shield_recharge_time_ms.max(1.0),
            capacitor_recharge_time_ms: b.capacitor_recharge_time_ms.max(1.0),
            shield_resonance: b.shield_resonance,
            armor_resonance: b.armor_resonance,
            structure_resonance: b.structure_resonance,
            base_max_velocity: (max_vel > 0.0).then_some(max_vel),
            base_mass: (mass > 0.0).then_some(mass),
            base_inertia: (inertia > 0.0).then_some(inertia),
            base_shield_resonance: Some(b.shield_resonance),
            base_armor_resonance: Some(b.armor_resonance),
            base_structure_resonance: Some(b.structure_resonance),
            base_max_shield_hp: Some(max_shield_hp),
            base_max_armor_hp: Some(max_armor_hp),
            base_max_structure_hp: Some(max_structure_hp),
            base_max_capacitor: Some(max_capacitor),
            base_capacitor_recharge_time_ms: Some(b.capacitor_recharge_time_ms.max(1.0)),
            rng_state: CombatState::seed_rng_from_u64(
                (ship_id as u64)
                    ^ (char_id.unwrap_or(0) as u64).rotate_left(17)
                    ^ (u64::from(ship_type_id) << 32),
            ),
            ..CombatState::default()
        };

        if let Some(hp) = sp6.ship_combat_hp.get(&ship_id) {
            built.shield_hp = hp.shield_hp.clamp(0.0, built.max_shield_hp);
            built.armor_hp = hp.armor_hp.clamp(0.0, built.max_armor_hp);
            if hp.hull_hp > 0.0 {
                built.structure_hp = hp.hull_hp.clamp(0.0, built.max_structure_hp);
            }
        } else if let Some(it) = snap.items.get(&ship_id) {
            if let Some(&ad) = it.dynamic_attributes.get(&eve_sde::attr_ids::ARMOR_DAMAGE) {
                if ad > 0.0 {
                    built.armor_hp = (built.max_armor_hp - ad).clamp(0.0, built.max_armor_hp);
                }
            }
            if let Some(&hd) = it.dynamic_attributes.get(&eve_sde::attr_ids::DAMAGE) {
                if hd > 0.0 {
                    built.structure_hp =
                        (built.max_structure_hp - hd).clamp(0.0, built.max_structure_hp);
                }
            }
        }
        if let Some(cap_meta) = sp6.ship_combat_hp.get(&(-ship_id)) {
            if cap_meta.shield_hp >= 1.0 {
                built.capacitor = (cap_meta.shield_hp - 1.0).clamp(0.0, built.max_capacitor);
            }
        }
        return (built, max_vel, inertia, mass, warp_speed_au_s);
    } else {
        fallback_cs
    };

    if let Some(hp) = sp6.ship_combat_hp.get(&ship_id) {
        cs.shield_hp = hp.shield_hp.clamp(0.0, cs.max_shield_hp);
        cs.armor_hp = hp.armor_hp.clamp(0.0, cs.max_armor_hp);
        if hp.hull_hp > 0.0 {
            cs.structure_hp = hp.hull_hp.clamp(0.0, cs.max_structure_hp);
        }
    }
    (
        cs,
        fallback_max_vel,
        fallback_inertia,
        fallback_mass,
        fallback_warp_au_s,
    )
}

/// Computes the `MovementMode::Warp` phase label matching `eve_destiny::physics::step_warp_ball`
/// at post-tick `elapsed_warp_time`.
fn warp_phase_for_elapsed(elapsed: f64, t_accel_end: f64, t_cruise_dur: f64) -> WarpPhase {
    if elapsed <= t_accel_end {
        WarpPhase::Accelerating
    } else if elapsed - t_accel_end < t_cruise_dur {
        WarpPhase::Cruising
    } else {
        WarpPhase::Decelerating
    }
}

/// Reconstructs in-flight warp phase, synthetic origin, elapsed time, and velocity from persisted
/// `(position, emergency_warp_dest, last_velocity)` so server restarts mid-warp do not reset an
/// active warp back to `WarpPhase::Aligning` (`#1454`).
pub(super) fn reconstruct_persisted_warp_kinematics(
    pos: DVec3,
    dest: DVec3,
    warp_speed_au_s: f64,
    max_vel: f64,
    last_velocity: [f64; 3],
) -> (MovementMode, DVec3, f64) {
    let saved_vel = DVec3::from_array(last_velocity);
    let delta = dest - pos;
    let rem_dist = delta.length();
    if rem_dist <= 1.0 || !saved_vel.is_finite() || !pos.is_finite() || !dest.is_finite() {
        return (
            MovementMode::new_warp(pos, dest, warp_speed_au_s),
            DVec3::ZERO,
            0.0,
        );
    }

    let dir = delta / rem_dist;
    let saved_dir_speed = saved_vel.dot(dir).max(0.0);
    let k_a = warp_speed_au_s.max(1e-4);
    let k_d = (k_a / 3.0).min(2.0);
    let v_cruise = warp_speed_au_s * AU_METERS;
    let rem_plus_1 = rem_dist + 1.0;
    let stop_thresh = (0.5 * max_vel.max(0.0)).min(100.0).max(1.0);
    let in_final_decel = rem_plus_1 * k_d <= max_vel.max(0.0)
        && rem_plus_1 * k_d >= stop_thresh
        && saved_dir_speed >= (rem_plus_1 * k_d) * 0.85;

    if !in_final_decel && saved_dir_speed < (max_vel * 0.75).max(1.0) {
        return (
            MovementMode::new_warp(pos, dest, warp_speed_au_s),
            DVec3::ZERO,
            0.0,
        );
    }

    if rem_plus_1 * k_d <= v_cruise && saved_dir_speed >= (rem_plus_1 * k_d) * 0.85 {
        let eff_total = (rem_plus_1 * (k_a + k_d) / k_a * 1.05).max(rem_plus_1 + 10.0);
        let raw_dist = eff_total - 1.0;
        let origin = dest - dir * raw_dist;
        let v_peak = v_cruise.min(eff_total * k_a * k_d / (k_a + k_d));
        let s_decel_start = v_peak / k_d;
        let t_accel_end = if v_peak > k_a {
            (v_peak / k_a).ln() / k_a
        } else {
            0.0
        };
        let t_cruise_dur = (eff_total / v_peak - 1.0 / k_a - 1.0 / k_d).max(0.0);
        let t_decel = (s_decel_start / rem_plus_1).max(1.0).ln() / k_d;
        // `step_warp_ball` evaluates at `elapsed_warp_time` before adding `dt`, so restored warps
        // advance by `+1.0` s on the next tick instead of dwelling at the saved position for one tick.
        let elapsed_warp_time = t_accel_end + t_cruise_dur + t_decel + 1.0;
        let speed = rem_plus_1 * k_d;
        return (
            MovementMode::Warp {
                origin,
                destination: dest,
                warp_speed_au_s,
                total_distance: raw_dist,
                phase: WarpPhase::Decelerating,
                elapsed_warp_time,
            },
            dir * speed,
            1.0,
        );
    }

    if rem_plus_1 > v_cruise / k_d && saved_dir_speed >= v_cruise * 0.99 {
        let raw_dist = rem_dist + v_cruise / k_a;
        let eff_total = raw_dist + 1.0;
        let origin = dest - dir * raw_dist;
        let t_accel_end = (v_cruise / k_a).ln() / k_a;
        let t_cruise_dur = (eff_total / v_cruise - 1.0 / k_a - 1.0 / k_d).max(0.0);
        let elapsed_warp_time = t_accel_end + 1.0;
        return (
            MovementMode::Warp {
                origin,
                destination: dest,
                warp_speed_au_s,
                total_distance: raw_dist,
                phase: warp_phase_for_elapsed(elapsed_warp_time, t_accel_end, t_cruise_dur),
                elapsed_warp_time,
            },
            dir * v_cruise,
            1.0,
        );
    }

    let traveled = (saved_dir_speed / k_a).clamp(1.0, v_cruise / k_a);
    let raw_dist = rem_dist + traveled;
    let eff_total = raw_dist + 1.0;
    let origin = dest - dir * raw_dist;
    let v_peak = v_cruise.min(eff_total * k_a * k_d / (k_a + k_d));
    let t_accel_end = if v_peak > k_a {
        (v_peak / k_a).ln() / k_a
    } else {
        0.0
    };
    let t_cruise_dur = (eff_total / v_peak - 1.0 / k_a - 1.0 / k_d).max(0.0);
    let elapsed_warp_time = traveled.ln() / k_a + 1.0;
    let speed = k_a * traveled;
    (
        MovementMode::Warp {
            origin,
            destination: dest,
            warp_speed_au_s,
            total_distance: raw_dist,
            phase: warp_phase_for_elapsed(elapsed_warp_time, t_accel_end, t_cruise_dur),
            elapsed_warp_time,
        },
        dir * speed,
        1.0,
    )
}

fn sde_slim_meta_for_ball(sde: &SdeRegistry, ball: &Ball) -> SlimItemMeta {
    let (group_id, category_id, name) = sde
        .types
        .get(&ball.type_id)
        .map(|t| {
            (
                t.group_id,
                t.category_id,
                (!t.name.is_empty()).then(|| t.name.clone()),
            )
        })
        .unwrap_or_else(|| {
            let fallback = eve_destiny::wire::resolve_slim_item_meta(None, ball);
            (fallback.group_id, fallback.category_id, None)
        });
    SlimItemMeta {
        group_id,
        category_id,
        owner_id: 1,
        char_id: None,
        corp_id: -1,
        alliance_id: -1,
        security_status: 0.0,
        is_cloaked: false,
        name,
        ..Default::default()
    }
}

fn insert_activation_combat_balls(
    ballpark: &mut Ballpark,
    sde: &SdeRegistry,
    balls: Vec<(Ball, CombatState)>,
) {
    for (ball, cs) in balls {
        if ballpark.balls.contains_key(&ball.id) {
            continue;
        }
        let bid = ball.id;
        let meta = sde_slim_meta_for_ball(sde, &ball);
        ballpark.set_ball_slim_meta(bid, meta);
        ballpark.add_ball(ball);
        ballpark.combat_states.insert(bid, cs);
    }
}

/// Re-materializes persisted in-space objects into `ballpark` when `SystemRegistry::get_or_spawn(solar_system_id)`
/// initializes a solar system actor (`feat:lifecycle.world-restart-space-objects`, `feat:lifecycle.wreck-restart`,
/// `feat:lifecycle.structure-restart`, `feat:lifecycle.mobile_warp_disruptor-lifecycle`,
/// `feat:lifecycle.drones-in-space-persist-restart`, `plan:SP-6`, `plan:SP-7`).
// parity: feat:lifecycle.world-restart-space-objects, feat:lifecycle.wreck-restart, feat:lifecycle.structure-restart, feat:lifecycle.mobile_warp_disruptor-lifecycle, feat:lifecycle.drones-in-space-persist-restart
pub fn populate_persisted_space_objects(
    ballpark: &mut Ballpark,
    solar_system_id: SolarSystemId,
    sde: &SdeRegistry,
    db: &Arc<WorldRepository>,
) -> Vec<PendingAnchoringDisruptor> {
    let mut ignored_warp_state = crate::system_actor::ActorWarpState::default();
    populate_persisted_space_objects_with_warps(
        ballpark,
        solar_system_id,
        sde,
        db,
        &mut ignored_warp_state,
    )
}

/// Resolves a space item's wire display name from `item_custom_names` (when its inventory record
/// still matches `type_id`) or falls back to the non-empty SDE type name.
pub(crate) fn resolve_space_item_display_name(
    snap: &eve_db::WorldStateSnapshot,
    sde: &SdeRegistry,
    item_id: i64,
    type_id: u32,
) -> Option<String> {
    snap.item_custom_names
        .get(&item_id)
        .filter(|n| {
            !n.is_empty()
                && snap
                    .items
                    .get(&item_id)
                    .is_some_and(|i| i.type_id == type_id)
        })
        .cloned()
        .or_else(|| {
            sde.types
                .get(&type_id)
                .map(|t| t.name.clone())
                .filter(|n| !n.is_empty())
        })
}

/// Re-materializes persisted in-space objects into `ballpark` and restores authoritative
/// per-system mid-warp tracking into `warp_state` when initializing a solar system actor (`#1541`).
pub(crate) fn populate_persisted_space_objects_with_warps(
    ballpark: &mut Ballpark,
    solar_system_id: SolarSystemId,
    sde: &SdeRegistry,
    db: &Arc<WorldRepository>,
    warp_state: &mut crate::system_actor::ActorWarpState,
) -> Vec<PendingAnchoringDisruptor> {
    let now_unix = db.clock().now_unix_secs();
    let mut pending_disruptors = Vec::new();
    let mut expired_item_ids: Vec<i64> = Vec::new();
    let mut expired_disconnected_chars: Vec<(i64, i64, [f64; 3])> = Vec::new();

    db.with_snapshot(|snap| {
        let sp6 = load_sp6_state_from_snap(snap);

        // 1. Upwell Structures (`feat:lifecycle.structure-restart`)
        for st in snap.structures.values() {
            if st.solar_system_id == solar_system_id
                && crate::services::station_structure::structure_lifecycle::is_in_space_structure_state(&st.state)
            {
                if ballpark.balls.contains_key(&st.structure_id) {
                    continue;
                }
                let st_type = sde.types.get(&st.type_id);
                let (group_id, category_id, radius, mass) = st_type
                    .map(|t| {
                        (
                            t.group_id,
                            t.category_id,
                            t.radius.max(1_000.0),
                            t.mass.max(1_000_000_000.0),
                        )
                    })
                    .unwrap_or((1657, 65, 10_000.0, 100_000_000_000.0));
                let pos = DVec3::from_array(st.position);
                ballpark.add_static_ball_with_meta(
                    Ball {
                        id: st.structure_id,
                        type_id: st.type_id,
                        position: pos,
                        velocity: DVec3::ZERO,
                        max_velocity: 0.0,
                        inertia: 0.0,
                        mass,
                        radius,
                        speed_fraction: 0.0,
                        mode: MovementMode::Rigid,
                    },
                    SlimItemMeta {
                        group_id,
                        category_id,
                        owner_id: st.owner_corp_id,
                        char_id: None,
                        corp_id: st.owner_corp_id,
                        alliance_id: -1,
                        security_status: 0.0,
                        is_cloaked: false,
                        name: (!st.name.is_empty()).then(|| st.name.clone()),
                        ..Default::default()
                    },
                );
                let sde_cs = default_combat_state_for_type(sde, st.type_id);
                let max_sh = sde_cs.max_shield_hp.max(st.shield_hp).max(1.0);
                let max_ar = sde_cs.max_armor_hp.max(st.armor_hp).max(1.0);
                let max_hu = sde_cs.max_structure_hp.max(st.hull_hp).max(1.0);
                ballpark.combat_states.insert(
                    st.structure_id,
                    CombatState {
                        shield_hp: st.shield_hp.clamp(0.0, max_sh),
                        max_shield_hp: max_sh,
                        armor_hp: st.armor_hp.clamp(0.0, max_ar),
                        max_armor_hp: max_ar,
                        structure_hp: st.hull_hp.clamp(1.0, max_hu),
                        max_structure_hp: max_hu,
                        ..CombatState::default()
                    },
                );
            }
        }

        // 2. Persisted space items: wrecks, jetcans, corpses, anchored deployables, Mobile Warp Disruptors, abandoned drones
        let deployable_state = crate::services::mobile_deployables::read_deployable_state_snap(snap);
        for item in snap.items.items_in_location(solar_system_id as i64) {
            if snap.characters.character_by_active_ship(item.item_id).is_some() {
                continue;
            }
            let (group_id, category_id, mass, radius, max_vel, type_name) = sde
                .types
                .get(&item.type_id)
                .map(|t| {
                    let mv = t.default_attributes.get(&37).copied().unwrap_or(0.0);
                    let name = (!t.name.is_empty()).then(|| t.name.clone());
                    (
                        t.group_id,
                        t.category_id,
                        t.mass.max(100.0),
                        t.radius.max(10.0),
                        mv,
                        name,
                    )
                })
                .unwrap_or_else(|| {
                    if item.type_id == 26557 {
                        (186, 2, 10_000.0, 30.0, 0.0, None)
                    } else if item.type_id == 23 {
                        (12, 2, 1_000.0, 20.0, 0.0, None)
                    } else if item.type_id == 25 {
                        (14, 2, 80.0, 5.0, 0.0, None)
                    } else {
                        (0, 0, 1_000.0, 25.0, 0.0, None)
                    }
                });

            // Ignore non-space ships (handled in step 3) and asteroids (handled by SpawnAsteroid / PopulateAsteroids)
            if category_id == 6 || category_id == 25 || snap.asteroids.contains_key(&item.item_id) {
                continue;
            }

            let obj_meta = sp6.space_object_meta.get(&item.item_id);
            let is_wreck = item.type_id == 26557 || group_id == 186;
            let is_jetcan = item.type_id == 23;
            let is_corpse = item.type_id == 25;
            let is_mwd_bubble = group_id == 361;
            let is_drone = category_id == 18 || category_id == 87;
            let is_deployable_or_container = category_id == 22
                || sde.types.get(&item.type_id).is_some_and(|t| t.effect_ids.contains(&649))
                || obj_meta.and_then(|m| m.anchor_start_unix).is_some()
                || snap.item_positions.contains_key(&item.item_id);

            if !is_wreck
                && !is_jetcan
                && !is_corpse
                && !is_mwd_bubble
                && !is_drone
                && !is_deployable_or_container
            {
                continue;
            }

            // Check decay lifetimes before spawning (`feat:lifecycle.wreck-restart`, `feat:lifecycle.mobile_warp_disruptor-lifecycle`, `feat:lifecycle.pi-launch-canister`)
            let is_active_homefront_obj =
                crate::services::pve_homefront_runtime::is_active_homefront_space_object_in_snap(
                    snap,
                    item.item_id,
                );
            if is_active_homefront_obj {
                // Active Homefront depots, dropped Raid crates, and salvage wrecks must survive
                // downtime / TiDi without aging out under jetcan or wreck timers, and are spawned
                // with full Homefront CombatState/claims by RT-36 pocket reconciliation (`#1196`).
                continue;
            } else if obj_meta.and_then(|m| m.planet_id).is_some() {
                if let Some(created) = obj_meta.and_then(|m| m.created_unix) {
                    if now_unix >= created.saturating_add(PLANETARY_LAUNCH_DECAY_SECS) {
                        expired_item_ids.push(item.item_id);
                        continue;
                    }
                }
            } else if is_wreck || is_corpse {
                if let Some(created) = obj_meta.and_then(|m| m.created_unix) {
                    if now_unix >= created.saturating_add(WRECK_DECAY_LIFETIME_SECS) {
                        expired_item_ids.push(item.item_id);
                        continue;
                    }
                }
            } else if is_jetcan {
                if let Some(created) = obj_meta.and_then(|m| m.created_unix) {
                    if now_unix >= created.saturating_add(JETCAN_DECAY_LIFETIME_SECS) {
                        expired_item_ids.push(item.item_id);
                        continue;
                    }
                }
            } else if is_mwd_bubble {
                if let Some(anchor_start) =
                    obj_meta.and_then(|m| m.anchor_start_unix.or(m.created_unix))
                {
                    let decay_secs = sde_mobile_warp_disruptor_decay_secs(sde, item.type_id);
                    if now_unix >= anchor_start.saturating_add(decay_secs) {
                        expired_item_ids.push(item.item_id);
                        continue;
                    }
                }
            } else if let Some(rec) = deployable_state.deployables.get(&item.item_id) {
                if now_unix >= rec.expires_at_unix {
                    expired_item_ids.push(item.item_id);
                    continue;
                }
            } else if sde.types.get(&item.type_id).is_some_and(|t| t.effect_ids.contains(&649) && t.capacity > 0.0)
                && !crate::services::mobile_deployables::is_mobile_structure(sde, item.type_id)
            {
                if let Some(anchor_start) =
                    obj_meta.and_then(|m| m.anchor_start_unix.or(m.created_unix))
                {
                    if now_unix >= anchor_start.saturating_add(super::SECURE_CONTAINER_DECAY_SECS) {
                        expired_item_ids.push(item.item_id);
                        continue;
                    }
                }
            }

            let ball_id = if is_drone {
                obj_meta
                    .and_then(|m| m.drone_ball_id)
                    .unwrap_or(item.item_id)
            } else {
                item.item_id
            };
            if ballpark.balls.contains_key(&ball_id) {
                continue;
            }

            let pos_arr = snap
                .item_positions
                .get(&item.item_id)
                .or_else(|| snap.item_positions.get(&ball_id))
                .copied()
                .unwrap_or([0.0, 0.0, 0.0]);
            let pos = DVec3::from_array(pos_arr);
            let display_name = snap
                .item_custom_names
                .get(&item.item_id)
                .filter(|n| !n.is_empty())
                .cloned()
                .or(type_name);
            let meta = SlimItemMeta {
                group_id,
                category_id,
                owner_id: item.owner_id,
                char_id: None,
                corp_id: -1,
                alliance_id: -1,
                security_status: 0.0,
                is_cloaked: false,
                name: display_name,
                ..Default::default()
            };
            let is_sov_command_node = snap.sov_runtime.command_nodes.contains_key(&item.item_id);
            let static_mass_radius = if is_sov_command_node {
                Some((5.0e7, 250.0))
            } else {
                crate::services::insurgency_complex_ops::persisted_static_space_object_spec(
                    sde,
                    item.type_id,
                )
            };
            if let Some((static_mass, static_radius)) = static_mass_radius {
                ballpark.add_static_ball_with_meta(
                    Ball {
                        id: ball_id,
                        type_id: item.type_id,
                        position: pos,
                        velocity: DVec3::ZERO,
                        max_velocity: 0.0,
                        inertia: 0.0,
                        mass: static_mass,
                        radius: static_radius,
                        speed_fraction: 0.0,
                        mode: MovementMode::Rigid,
                    },
                    meta,
                );
            } else {
                ballpark.set_ball_slim_meta(ball_id, meta);
                if !is_drone {
                    ballpark.mark_ball_non_free(ball_id, false);
                }
                ballpark.add_ball(Ball {
                    id: ball_id,
                    type_id: item.type_id,
                    position: pos,
                    velocity: DVec3::ZERO,
                    max_velocity: if is_drone { max_vel } else { 0.0 },
                    inertia: 1.0,
                    mass,
                    radius,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                });
            }
            let mut cs = default_combat_state_for_type(sde, item.type_id);
            if let Some(hp) = sp6
                .ship_combat_hp
                .get(&item.item_id)
                .or_else(|| sp6.ship_combat_hp.get(&ball_id))
            {
                cs.shield_hp = hp.shield_hp.clamp(0.0, cs.max_shield_hp);
                cs.armor_hp = hp.armor_hp.clamp(0.0, cs.max_armor_hp);
                if hp.hull_hp > 0.0 {
                    cs.structure_hp = hp.hull_hp.clamp(0.0, cs.max_structure_hp);
                }
            }
            ballpark.combat_states.insert(ball_id, cs);

            if is_mwd_bubble {
                let bubble_radius = obj_meta
                    .and_then(|m| m.bubble_radius_m)
                    .or_else(|| {
                        sde.types
                            .get(&item.type_id)
                            .and_then(|t| t.default_attributes.get(&104).copied())
                    })
                    .unwrap_or(20_000.0);
                let anchor_start = obj_meta.and_then(|m| m.anchor_start_unix).unwrap_or(0);
                let anchor_delay = obj_meta.map(|m| m.anchoring_delay_secs).unwrap_or(0.0);
                let completed_at = anchor_start.saturating_add(anchor_delay.ceil() as u64);
                ballpark.set_ball_free(ball_id, false);
                ballpark.set_ball_radius(ball_id, bubble_radius);
                ballpark.set_ball_harmonic(ball_id, 1);
                if obj_meta.is_some_and(|m| m.anchor_completed) || now_unix >= completed_at {
                    ballpark.add_mobile_warp_disruptor(ball_id, pos, bubble_radius);
                } else {
                    let rem_s = (completed_at.saturating_sub(now_unix) as f64).max(1.0);
                    pending_disruptors.push(PendingAnchoringDisruptor {
                        id: ball_id,
                        type_id: item.type_id,
                        position: pos,
                        radius: bubble_radius,
                        remaining_s: rem_s,
                    });
                }
            }
        }

        // 3. Disconnected player ships still within their log-off window (`plan:SP-6`)
        for disc in sp6.disconnected_ships.values() {
            if disc.solar_system_id != solar_system_id || disc.removed_from_space {
                continue;
            }
            if now_unix >= disc.remove_at_unix {
                let final_pos = disc.emergency_warp_dest.unwrap_or(disc.last_position);
                expired_disconnected_chars.push((disc.char_id, disc.ship_id, final_pos));
                continue;
            }
            if ballpark.balls.contains_key(&disc.ship_id) {
                continue;
            }
            let pos = DVec3::from_array(disc.last_position);
            let (group_id, category_id, base_mass, radius, base_max_vel, base_inertia, base_warp_speed_au_s) =
                sde_ship_physics(sde, disc.ship_type_id);
            let (mut cs, max_vel, inertia, mass, warp_speed_au_s) =
                build_bonused_ship_state_from_snap(
                    snap,
                    &sp6,
                    sde,
                    now_unix,
                    Some(disc.char_id),
                    disc.ship_id,
                    disc.ship_type_id,
                    base_mass,
                    base_max_vel,
                    base_inertia,
                    base_warp_speed_au_s,
                );
            cs.is_emergency_warping =
                disc.emergency_warp_dest.is_some() && disc.pre_warp_position.is_some();
            let (corp_id, alliance_id, sec_status) = snap
                .characters
                .get(&disc.char_id)
                .map(|c| {
                    (
                        c.corporation_id,
                        c.alliance_id.unwrap_or(-1),
                        c.security_status,
                    )
                })
                .unwrap_or((1_000_009, -1, 0.0));
            let (mode, velocity, speed_fraction) = if let Some(dest_arr) = disc.emergency_warp_dest
            {
                reconstruct_persisted_warp_kinematics(
                    pos,
                    DVec3::from_array(dest_arr),
                    warp_speed_au_s,
                    max_vel,
                    disc.last_velocity,
                )
            } else {
                (MovementMode::Stop, DVec3::ZERO, 0.0)
            };
            let restored_in_warp = matches!(mode, MovementMode::Warp { .. });
            let ship_name =
                resolve_space_item_display_name(snap, sde, disc.ship_id, disc.ship_type_id);
            ballpark.set_ball_slim_meta(
                disc.ship_id,
                SlimItemMeta {
                    group_id,
                    category_id,
                    owner_id: disc.char_id,
                    char_id: Some(disc.char_id),
                    corp_id,
                    alliance_id,
                    security_status: sec_status,
                    is_cloaked: false,
                    name: ship_name,
                    ..Default::default()
                },
            );
            ballpark.add_ball(Ball {
                id: disc.ship_id,
                type_id: disc.ship_type_id,
                position: pos,
                velocity,
                max_velocity: max_vel,
                inertia,
                mass,
                radius,
                speed_fraction,
                mode,
            });
            ballpark.combat_states.insert(disc.ship_id, cs);
            if restored_in_warp {
                if disc.pre_warp_position.is_some() {
                    warp_state.clear_ball(disc.ship_id, true);
                    warp_state.provenance.insert(
                        disc.ship_id,
                        crate::system_actor::WarpProvenance::DisconnectedEmergencyWarp,
                    );
                } else {
                    warp_state.track_player_or_fleet_warp(disc.ship_id, disc.char_id);
                }
            }
        }

        // 3b. Abandoned / unpiloted ships in space (`#918`, `#835`)
        for item in snap.items.items_in_location(solar_system_id as i64) {
            if !snap.characters.contains_key(&item.owner_id)
                || snap.characters.character_by_active_ship(item.item_id).is_some()
                || ballpark.balls.contains_key(&item.item_id)
                || sp6
                    .disconnected_ships
                    .values()
                    .any(|d| d.ship_id == item.item_id)
            {
                continue;
            }
            let is_ship = sde
                .types
                .get(&item.type_id)
                .is_some_and(|t| t.category_id == 6 && t.type_id != 670);
            if !is_ship {
                continue;
            }
            let Some(&pos_arr) = snap.item_positions.get(&item.item_id) else {
                continue;
            };
            let pos = DVec3::from_array(pos_arr);
            let (
                group_id,
                category_id,
                base_mass,
                radius,
                base_max_vel,
                base_inertia,
                base_warp_speed_au_s,
            ) = sde_ship_physics(sde, item.type_id);
            let (cs, max_vel, inertia, mass, _warp_speed_au_s) =
                build_bonused_ship_state_from_snap(
                    snap,
                    &sp6,
                    sde,
                    now_unix,
                    None,
                    item.item_id,
                    item.type_id,
                    base_mass,
                    base_max_vel,
                    base_inertia,
                    base_warp_speed_au_s,
                );
            let (corp_id, alliance_id, sec_status) = snap
                .characters
                .get(&item.owner_id)
                .map(|c| {
                    (
                        c.corporation_id,
                        c.alliance_id.unwrap_or(-1),
                        c.security_status,
                    )
                })
                .unwrap_or((1_000_009, -1, 0.0));
            let ship_name = resolve_space_item_display_name(snap, sde, item.item_id, item.type_id);
            ballpark.set_ball_slim_meta(
                item.item_id,
                SlimItemMeta {
                    group_id,
                    category_id,
                    owner_id: item.owner_id,
                    char_id: None,
                    corp_id,
                    alliance_id,
                    security_status: sec_status,
                    is_cloaked: false,
                    name: ship_name,
                    ..Default::default()
                },
            );
            ballpark.add_ball(Ball {
                id: item.item_id,
                type_id: item.type_id,
                position: pos,
                velocity: DVec3::ZERO,
                max_velocity: max_vel,
                inertia,
                mass,
                radius,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            });
            ballpark.combat_states.insert(item.item_id, cs);
        }

        // 4. Persisted scanner probes in space (`#543`)
        for p in sp6.active_scanner_probes.values() {
            if p.solar_system_id != solar_system_id || p.state < 0 {
                continue;
            }
            if ballpark.balls.contains_key(&p.probe_id) {
                continue;
            }
            let (group_id, category_id, mass, radius, probe_name) = sde
                .types
                .get(&p.probe_type_id)
                .map(|t| {
                    (
                        t.group_id,
                        t.category_id,
                        t.mass.max(1.0),
                        t.radius.max(1.0),
                        (!t.name.is_empty()).then(|| t.name.clone()),
                    )
                })
                .unwrap_or((479, 8, 50.0, 5.0, None));
            let (corp_id, alliance_id, sec_status) = snap
                .characters
                .get(&p.owner_char_id)
                .map(|c| {
                    (
                        c.corporation_id,
                        c.alliance_id.unwrap_or(-1),
                        c.security_status,
                    )
                })
                .unwrap_or((1_000_009, -1, 0.0));
            ballpark.set_ball_slim_meta(
                p.probe_id,
                SlimItemMeta {
                    group_id,
                    category_id,
                    owner_id: p.owner_char_id,
                    char_id: Some(p.owner_char_id),
                    corp_id,
                    alliance_id,
                    security_status: sec_status,
                    is_cloaked: false,
                    name: probe_name,
                    ..Default::default()
                },
            );
            ballpark.add_ball(Ball {
                id: p.probe_id,
                type_id: p.probe_type_id,
                position: DVec3::from_array(p.position),
                velocity: DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 1.0,
                mass,
                radius,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            });
            ballpark
                .combat_states
                .insert(p.probe_id, default_combat_state_for_type(sde, p.probe_type_id));
        }

        // 5. Persisted PvE Expedition wave NPCs, Incursion sites/Mothership, and FOB raiders / Observatories (#1542)
        let exp_balls = crate::services::pve_expeditions::collect_activation_expedition_balls(
            snap,
            sde,
            solar_system_id,
            now_unix,
        );
        insert_activation_combat_balls(ballpark, sde, exp_balls);

        let inc_balls = crate::services::pve_incursion_sites::collect_activation_incursion_balls(
            snap,
            sde,
            solar_system_id,
        );
        insert_activation_combat_balls(ballpark, sde, inc_balls);

        let (fob_obs_static, fob_obs_combat) =
            crate::services::pve_fob_observatory::collect_activation_fob_and_observatory_balls(
                snap,
                sde,
                solar_system_id,
            );
        for static_ball in fob_obs_static {
            if ballpark.balls.contains_key(&static_ball.id) {
                continue;
            }
            let meta = sde_slim_meta_for_ball(sde, &static_ball);
            ballpark.add_static_ball_with_meta(static_ball, meta);
        }
        insert_activation_combat_balls(ballpark, sde, fob_obs_combat);
    });

    if !expired_item_ids.is_empty() || !expired_disconnected_chars.is_empty() {
        db.with_mut_snapshot(|snap| {
            let needs_sp6_mut = !expired_disconnected_chars.is_empty()
                || expired_item_ids.iter().any(|iid| {
                    snap.sp6_lifecycle.space_object_meta.contains_key(iid)
                        || snap.sp6_lifecycle.ship_combat_hp.contains_key(iid)
                });
            for iid in &expired_item_ids {
                snap.items.remove(iid);
                snap.item_positions.remove(iid);
            }
            if needs_sp6_mut {
                let st = snap.sp6_lifecycle.as_inner_mut();
                for iid in &expired_item_ids {
                    st.space_object_meta.remove(iid);
                    st.ship_combat_hp.remove(iid);
                }
                for (cid, sid, final_pos) in expired_disconnected_chars {
                    snap.item_positions.insert(sid, final_pos);
                    if let Some(d) = st.disconnected_ships.get_mut(&cid) {
                        d.last_position = final_pos;
                        d.removed_from_space = true;
                    }
                }
            }
            if !expired_item_ids.is_empty() {
                remove_direct_children_of_expired_items(snap, expired_item_ids.iter().copied());
            }
        });
    }

    // Ensure a freshly booted ballpark's `current_tick` sits strictly ahead of the highest
    // restored active `elapsed_warp_time` so `WARP_Struct.effectStamp = stamp - elapsed.round()`
    // never clamps to `0` on reconnect `SetState` (`#1454`).
    let max_active_elapsed = ballpark
        .balls
        .values()
        .filter_map(|b| match b.mode {
            MovementMode::Warp {
                phase,
                elapsed_warp_time,
                ..
            } if phase != WarpPhase::Aligning && elapsed_warp_time.is_finite() => {
                Some(elapsed_warp_time)
            }
            _ => None,
        })
        .fold(0.0_f64, f64::max);
    if max_active_elapsed > 0.0 {
        let min_tick = (max_active_elapsed.ceil() as u64).saturating_add(2);
        if ballpark.current_tick < min_tick {
            ballpark.current_tick = min_tick;
        }
    }

    pending_disruptors
}

/// Removes all direct child inventory items located directly inside `parent_ids`
/// using the snapshot location index rather than scanning `snap.items`.
fn remove_direct_children_of_expired_items(
    snap: &mut eve_db::WorldStateSnapshot,
    parent_ids: impl IntoIterator<Item = i64>,
) {
    let mut child_ids = Vec::new();
    for parent_id in parent_ids {
        child_ids.extend(snap.items.ids_in_location(parent_id));
    }
    for child_id in child_ids {
        snap.remove_system_cleanup_item(child_id);
    }
}

#[cfg(test)]
pub(super) use super::drone_return::seed_persisted_abandoned_drones;

/// Synchronously executes server-driven self-destruct when `now_unix >= detonate_at_unix`
/// (`feat:lifecycle.self-destruct-server-timer`).
fn execute_due_self_destruct_sync(
    ctx: &ServerContext,
    due: &DueSelfDestructEntry,
    now_unix: u64,
) {
    let sys_id = due.entry.solar_system_id;
    let char_id = due.entry.char_id;
    let ship_id = due.entry.ship_id;
    let pos = ctx
        .systems
        .get_handle(sys_id)
        .and_then(|h| h.get_ball_position_sync(ship_id))
        .or_else(|| {
            ctx.db.with_snapshot(|snap| {
                snap.item_positions
                    .get(&ship_id)
                    .copied()
                    .map(DVec3::from_array)
            })
        })
        .unwrap_or(DVec3::ZERO);

    let _ = crate::combat::death_pipeline::execute_guarded_self_destruct_sync(
        ctx,
        sys_id,
        char_id,
        ship_id,
        pos,
        now_unix,
        Some(due.expected_generation),
        true,
    );
}

/// Collapses a character's Abyssal session if they are stranded in an Abyssal system (`32_000_000..=32_999_999`)
/// with an expired or missing `abyssal_sessions` entry (`feat:lifecycle.abyssal-disconnect`, `plan:SP-7`).
pub(crate) fn collapse_stranded_abyssal_if_needed_sync(
    ctx: &ServerContext,
    char_id: i64,
    now_unix: u64,
) {
    let due_opt = ctx.db.with_mut_snapshot(|snap| {
        if let Some(ab) = snap.sp6_lifecycle.abyssal_sessions.get(&char_id) {
            if now_unix >= ab.collapse_at_unix {
                snap.sp6_lifecycle.disconnected_ships.remove(&char_id);
                snap.sp6_lifecycle.safe_logoffs.remove(&char_id);
                return snap.sp6_lifecycle.abyssal_sessions.remove(&char_id);
            }
            return None;
        }
        let ch = snap.characters.get(&char_id)?;
        if (32_000_000..=32_999_999).contains(&ch.solar_system_id) {
            snap.sp6_lifecycle.disconnected_ships.remove(&char_id);
            snap.sp6_lifecycle.safe_logoffs.remove(&char_id);
            let origin_sys = crate::services::pve_special_sites_abyssal::resolve_character_home_station_and_system(
                snap,
                &ctx.sde,
                char_id,
            )
            .1;
            let default_lifetime_secs =
                if ch.solar_system_id == crate::services::abyssal_void_mgr::VOID_SPACE_SYSTEM_ID {
                    crate::services::abyssal_void_mgr::VOID_SPACE_ENCOUNTER_LIFE_TIME_SECS
                } else {
                    1_200
                };
            return Some(AbyssalPersistedSession {
                char_id,
                ship_id: ch.active_ship_id,
                pocket_system_id: ch.solar_system_id,
                origin_system_id: origin_sys,
                entered_unix: now_unix.saturating_sub(default_lifetime_secs),
                collapse_at_unix: now_unix,
            });
        }
        None
    });
    if let Some(ab) = due_opt {
        execute_due_abyssal_collapse_sync(ctx, &ab, now_unix);
    }
}

/// Synchronously executes Abyssal pocket collapse at 20m (`1200s`), destroying both the active ship
/// and the capsule, writing both ship and capsule killmails, clearing active implants, and respawning
/// the pilot at `home_station_id` in a rookie corvette (`606`) (`feat:lifecycle.abyssal-disconnect`).
fn execute_due_abyssal_collapse_sync(
    ctx: &ServerContext,
    sess: &AbyssalPersistedSession,
    now_unix: u64,
) {
    if sess.pocket_system_id == crate::services::abyssal_void_mgr::VOID_SPACE_SYSTEM_ID {
        let vs = crate::services::pve_special_sites_abyssal::with_abyssal_state(ctx, |st| {
            st.void_space_sessions.remove(&sess.char_id)
        })
        .unwrap_or(crate::services::pve_special_sites::VoidSpaceSessionRecord {
            char_id: sess.char_id,
            ship_id: sess.ship_id,
            origin_solar_system_id: sess.origin_system_id,
            origin_position: [0.0, 0.0, 0.0],
            target_id: 0,
            entered_unix: sess.entered_unix,
            expires_at_sec: sess.collapse_at_unix,
            nebula_graphic_id: None,
        });
        crate::services::pve_abyssal_lifecycle::evacuate_void_space_session_sync(
            ctx,
            sess.char_id,
            &vs,
            now_unix,
        );
        return;
    }
    crate::services::pve_special_sites_abyssal::collapse_abyssal_pocket_and_pod_pilot_at(
        ctx,
        sess.char_id,
        sess.ship_id,
        sess.pocket_system_id,
        now_unix,
    );
}

/// Runs all time-driven SP-6 / SP-7 lifecycle progressions when server time advances from `prev_unix`
/// by `secs` seconds.
pub fn on_advance_secs(ctx: &ServerContext, prev_unix: u64, secs: u64) {
    on_advance_secs_with_sim_clock_rebase(ctx, prev_unix, secs, true);
}

/// Variant of [`on_advance_secs`] allowing callers like `timeControl.AdvanceClock` to advance
/// server time without pushing `DoSimClockRebase` onto live clients whose local `blue.os` clock
/// cannot be warped cleanly by `AdjustTimes`.
pub fn on_advance_secs_with_sim_clock_rebase(
    ctx: &ServerContext,
    prev_unix: u64,
    secs: u64,
    emit_sim_clock_rebase: bool,
) {
    on_advance_secs_internal(ctx, prev_unix, secs, emit_sim_clock_rebase, true);
}

pub fn on_advance_secs_internal(
    ctx: &ServerContext,
    prev_unix: u64,
    secs: u64,
    emit_sim_clock_rebase: bool,
    step_active_npc_ai_sync: bool,
) {
    if emit_sim_clock_rebase {
        crate::services::notify_emitters_tournaments_anomalies::emit_sim_clock_rebase_if_advanced(ctx, prev_unix, secs);
    }
    crate::services::space_destiny::space_probe_scanning::tick_probe_warp_end(ctx);
    let now_unix = ctx.now_unix();

    // 0. Sweep expired market orders, season transitions, and online expired season challenges across cluster ticks.
    crate::services::notify_emitters_seasons_tactical::check_and_emit_season_transitions(ctx);
    crate::services::season_manager::sweep_expired_online_challenges(ctx);
    let swept = if ctx
        .db
        .with_snapshot(|s| crate::world_seeder::has_expired_orders(s, now_unix))
    {
        ctx.db.with_mut_snapshot(|s| {
            crate::world_seeder::sweep_expired_orders(s, now_unix)
        })
    } else {
        Vec::new()
    };
    if !swept.is_empty() {
        crate::services::serverops_cluster::emit_expired_order_notifications(ctx, &swept);
    }

    let pilot_states: Vec<(i64, crate::combat::CharacterCrimeWatchState)> =
        ctx.db.with_snapshot(|s| {
            let mut cw_pilots: std::collections::BTreeSet<i64> = s
                .combat_crimewatch_state
                .disapproval_flags
                .keys()
                .copied()
                .collect();
            cw_pilots.extend(s.combat_crimewatch_state.crimewatch_timer_states.keys().copied());
            cw_pilots.extend(s.combat_crimewatch_state.npc_timers.keys().copied());
            for (&cid, st) in &s.crimewatch_states {
                if st.weapon_timer_until_unix > 0
                    || st.pvp_timer_until_unix > 0
                    || st.suspect_flag_until_unix > 0
                    || st.criminal_flag_until_unix > 0
                {
                    cw_pilots.insert(cid);
                }
            }
            cw_pilots
                .into_iter()
                .map(|pid| (pid, s.crimewatch_states.get(&pid).cloned().unwrap_or_default()))
                .collect()
        });
    for (pid, st) in pilot_states {
        crate::services::combat_crimewatch::crimewatch_timers::emit_crimewatch_timer_notifications_with_state(ctx, pid, &st, now_unix);
    }

    // Sweep expired CrimeWatch timers and runtime maps (`#736`).
    let has_expired_cw = ctx.db.with_snapshot(|s| {
        s.crimewatch_states.values().any(|st| {
            (st.weapon_timer_until_unix > 0 && now_unix >= st.weapon_timer_until_unix)
                || (st.pvp_timer_until_unix > 0 && now_unix >= st.pvp_timer_until_unix)
                || (st.suspect_flag_until_unix > 0 && now_unix >= st.suspect_flag_until_unix)
                || (st.criminal_flag_until_unix > 0 && now_unix >= st.criminal_flag_until_unix)
        }) || s.crimewatch_aggressions.values().any(|r| r.expires_unix <= now_unix)
    });
    if has_expired_cw {
        ctx.crimewatch.with_mut_crimewatch(|cw| {
            cw.states.retain(|_, st| {
                if st.weapon_timer_until_unix > 0 && now_unix >= st.weapon_timer_until_unix {
                    st.weapon_timer_until_unix = 0;
                }
                if st.pvp_timer_until_unix > 0 && now_unix >= st.pvp_timer_until_unix {
                    st.pvp_timer_until_unix = 0;
                }
                if st.suspect_flag_until_unix > 0 && now_unix >= st.suspect_flag_until_unix {
                    st.suspect_flag_until_unix = 0;
                }
                if st.criminal_flag_until_unix > 0 && now_unix >= st.criminal_flag_until_unix {
                    st.criminal_flag_until_unix = 0;
                }
                st.weapon_timer_until_unix > 0
                    || st.pvp_timer_until_unix > 0
                    || st.suspect_flag_until_unix > 0
                    || st.criminal_flag_until_unix > 0
                    || st.pending_concord_arrival.is_some()
            });
            cw.aggression_mgr.records.retain(|_, r| r.expires_unix > now_unix);
        });
    }
    let has_expired_db_cw = ctx.db.with_snapshot(|snap| {
        let cw = &snap.combat_crimewatch_state;
        cw.kill_right_expires_unix
            .values()
            .any(|&exp| now_unix >= exp)
            || cw.npc_timers.values().any(|&exp| now_unix >= exp)
            || cw.disapproval_flags.values().any(|&exp| now_unix >= exp)
            || cw.duel_challenges.values().any(|&exp| now_unix >= exp)
            || cw
                .limited_engagements
                .values()
                .any(|m| m.values().any(|&exp| now_unix >= exp))
    });
    if has_expired_db_cw {
        ctx.db.with_mut_snapshot(|snap| {
            let mut expired_kr_ids: Vec<i64> = Vec::new();
            let cw = snap.combat_crimewatch_state.as_inner_mut();
            cw.kill_right_expires_unix.retain(|&kr_id, &mut exp| {
                if now_unix >= exp {
                    expired_kr_ids.push(kr_id);
                    false
                } else {
                    true
                }
            });
            for &kr_id in &expired_kr_ids {
                cw.kill_right_restricted_to.remove(&kr_id);
            }
            cw.npc_timers.retain(|_, &mut exp| now_unix < exp);
            cw.disapproval_flags.retain(|_, &mut exp| now_unix < exp);
            cw.duel_challenges.retain(|_, &mut exp| now_unix < exp);
            for m in cw.limited_engagements.values_mut() {
                m.retain(|_, &mut exp| now_unix < exp);
            }
            cw.limited_engagements.retain(|_, m| !m.is_empty());
            for &kr_id in &expired_kr_ids {
                snap.kill_rights.remove(&kr_id);
            }
        });
    }

    let (mut completed_safe_logoffs, mut aborted_safe_logoffs) = (Vec::<SafeLogoffEntry>::new(), Vec::<(i64, &'static str)>::new());
    let mut due_self_destructs = Vec::<DueSelfDestructEntry>::new();
    let (mut due_abyssal, mut active_warping_disconnected) = (Vec::<AbyssalPersistedSession>::new(), Vec::<DisconnectedShipEntry>::new());

    // Evaluate blocking space conditions outside `with_mut_sp6_state` so we never re-enter `ctx.db`
    let pending_safe_entries: Vec<SafeLogoffEntry> = super::with_sp6_state(&ctx.db, |st| {
        st.safe_logoffs
            .values()
            .filter(|e| !e.completed)
            .cloned()
            .collect()
    });
    let blocked_safe_char_ids: std::collections::HashSet<i64> = pending_safe_entries
        .into_iter()
        .filter(|entry| {
            let (weap_until, npc_until, pvp_until, crim_until) =
                super::active_timers_for_char(ctx, entry.char_id, now_unix);
            let has_timer = weap_until > now_unix
                || npc_until > now_unix
                || pvp_until > now_unix
                || crim_until > now_unix;
            let sd_active = super::with_sp6_state(&ctx.db, |st| {
                st.self_destructs
                    .get(&entry.ship_id)
                    .is_some_and(|cd| now_unix < cd.detonate_at_unix)
            });
            has_timer
                || sd_active
                || !safe_logoff_blocking_space_conditions(
                    ctx,
                    entry.char_id,
                    entry.ship_id,
                    entry.solar_system_id,
                )
                .is_empty()
                || ctx
                    .systems
                    .is_ball_scrambled_sync(entry.solar_system_id, entry.ship_id)
        })
        .map(|entry| entry.char_id)
        .collect();

    let needs_sp6_lifecycle_sync = super::with_sp6_state(&ctx.db, |st| {
        !st.disconnected_ships.is_empty()
            || !st.safe_logoffs.is_empty()
            || !st.self_destructs.is_empty()
            || !st.abyssal_sessions.is_empty()
    });

    if needs_sp6_lifecycle_sync {
        // Pre-evaluate system-actor tackle & committed-warp predicates outside `with_mut_sp6_state`
        // so the world DB write lock is never held while reading ballpark/system-actor state (`#831`).
        let disc_candidates: Vec<(u32, i64)> = super::with_sp6_state(&ctx.db, |st| {
            st.disconnected_ships
                .values()
                .filter(|d| !d.removed_from_space)
                .map(|d| (d.solar_system_id, d.ship_id))
                .collect()
        });
        let scrambled_uncommitted_disc_ships: std::collections::HashSet<i64> = disc_candidates
            .into_iter()
            .filter(|&(sys_id, ship_id)| {
                ctx.systems.is_ball_scrambled_sync(sys_id, ship_id)
                    && !ctx.systems.is_ball_in_committed_warp_sync(sys_id, ship_id)
            })
            .map(|(_, ship_id)| ship_id)
            .collect();

        // Prune stale or reconnected `disconnected_ships` entries before taking `npc_runtime`
        // so checking runtime `online_sessions` (`auth_runtime`, rank 60) keeps rank order below
        // `WorldRepository` (rank 40). Snapshot pre-logoff holds beforehand; in-flight
        // reconnect holds are checked post-read via the leaf `TRANSITION_DISCONNECT_GRACE` lock (`BF-R6-02`).
        let prelogoff_holds = ctx.snapshot_prelogoff_hold_sessions();
        let mut pruned_hold_chars = Vec::new();
        let has_pending_sync_mutations = |snap: &eve_db::WorldStateSnapshot, online_check: Option<&ServerContext>| -> (bool, bool, bool, bool) {
            let st = &*snap.sp6_lifecycle;
            let has_invalid_disc = st.disconnected_ships.iter().any(|(&cid, disc)| {
                !super::disconnect_hold::is_disconnected_ship_valid(
                    snap.items.contains_key(&disc.ship_id),
                    snap.characters.get(&cid),
                    &*snap.sessions,
                    online_check,
                    prelogoff_holds.get(&cid).copied(),
                    None,
                    Some(ctx),
                    cid,
                    disc,
                )
            });
            let has_safe_mut = st.safe_logoffs.values().any(|entry| {
                !entry.completed
                    && (blocked_safe_char_ids.contains(&entry.char_id)
                        || now_unix >= entry.complete_at_unix)
            });
            let has_disc_warp_clear = st.disconnected_ships.values().any(|disc| {
                !disc.removed_from_space
                    && disc.emergency_warp_dest.is_some()
                    && scrambled_uncommitted_disc_ships.contains(&disc.ship_id)
            });
            let has_due_abyssal = st
                .abyssal_sessions
                .values()
                .any(|ab| now_unix >= ab.collapse_at_unix);
            (has_invalid_disc, has_safe_mut, has_disc_warp_clear, has_due_abyssal)
        };

        // Read-first pre-check (`RT-97`): avoid `with_mut_snapshot` and CoW cloning of `Sp6PersistedState`
        // unless at least one disconnected hold, safe logoff, warp clear, or abyssal session requires mutation.
        let needs_mut = ctx.db.with_snapshot(|snap| {
            let (inv_d, safe_m, warp_m, ab_m) = has_pending_sync_mutations(snap, Some(ctx));
            if inv_d || safe_m || warp_m || ab_m {
                return true;
            }
            for disc in snap.sp6_lifecycle.disconnected_ships.values() {
                if !disc.removed_from_space && disc.emergency_warp_dest.is_some() {
                    active_warping_disconnected.push(disc.clone());
                }
            }
            due_self_destructs = super::collect_due_self_destructs_in_tx(snap, None, now_unix);
            false
        });

        if needs_mut {
            ctx.db.with_mut_snapshot(|snap| {
                let (inv_d, safe_m, warp_m, ab_m) = has_pending_sync_mutations(snap, Some(ctx));
                if inv_d || safe_m || warp_m || ab_m {
                    let st = snap.sp6_lifecycle.as_inner_mut();
                    if inv_d {
                        st.disconnected_ships.retain(|&cid, disc| {
                            let keep = super::disconnect_hold::is_disconnected_ship_valid(
                                snap.items.contains_key(&disc.ship_id),
                                snap.characters.get(&cid),
                                &*snap.sessions,
                                Some(ctx),
                                prelogoff_holds.get(&cid).copied(),
                                None,
                                Some(ctx),
                                cid,
                                disc,
                            );
                            if !keep {
                                pruned_hold_chars.push(cid);
                            }
                            keep
                        });
                    }
                    if safe_m {
                        let safe_keys: Vec<i64> = st.safe_logoffs.keys().copied().collect();
                        for cid in safe_keys {
                            let Some(entry) = st.safe_logoffs.get(&cid).cloned() else {
                                continue;
                            };
                            if entry.completed {
                                continue;
                            }
                            if blocked_safe_char_ids.contains(&cid) {
                                st.safe_logoffs.remove(&cid);
                                aborted_safe_logoffs.push((cid, "SAFE_LOGOFF_ABORT_MODULE"));
                                continue;
                            }
                            if now_unix >= entry.complete_at_unix {
                                if let Some(e) = st.safe_logoffs.get_mut(&cid) {
                                    e.completed = true;
                                }
                                completed_safe_logoffs.push(entry);
                            }
                        }
                    }
                    if warp_m {
                        for disc in st.disconnected_ships.values_mut() {
                            if !disc.removed_from_space
                                && scrambled_uncommitted_disc_ships.contains(&disc.ship_id)
                            {
                                disc.emergency_warp_dest = None;
                            }
                        }
                    }
                    if ab_m {
                        let ab_keys: Vec<i64> = st
                            .abyssal_sessions
                            .iter()
                            .filter(|(_, ab)| now_unix >= ab.collapse_at_unix)
                            .map(|(&cid, _)| cid)
                            .collect();
                        for cid in ab_keys {
                            if let Some(ab) = st.abyssal_sessions.remove(&cid) {
                                due_abyssal.push(ab);
                            }
                        }
                    }
                }
                for disc in snap.sp6_lifecycle.disconnected_ships.values() {
                    if !disc.removed_from_space && disc.emergency_warp_dest.is_some() {
                        active_warping_disconnected.push(disc.clone());
                    }
                }
                due_self_destructs =
                    super::collect_due_self_destructs_in_tx(snap, None, now_unix);
            });
        }
        for cid in pruned_hold_chars {
            if let Some(pair) = prelogoff_holds.get(&cid).copied() {
                ctx.clear_prelogoff_hold_session_if_matches(cid, pair);
            }
        }
    }

    for (cid, reason) in aborted_safe_logoffs {
        ctx.emit_typed(
            NotificationTarget::Character(cid),
            crate::router::notify_registry::OnSafeLogoffAborted {
                reason_code: reason.to_string(),
            },
        );
    }

    // 2. Step disconnected emergency warps through the shared `Ballpark` (`R50-P1-1`, `BF-SP6-SYNTH-WARP-BALLPARK`)
    //    and advance NPC AI on active solar systems (`R50-P1-4`)
    let step_iters = if secs == 0 { 0 } else { secs.min(45) };
    let mut active_systems: std::collections::BTreeMap<u32, crate::system_actor::SystemHandle> =
        std::collections::BTreeMap::new();
    let mut disconnected_systems: std::collections::BTreeMap<u32, crate::system_actor::SystemHandle> =
        std::collections::BTreeMap::new();
    if step_iters > 0 {
        active_systems = ctx.systems.active_system_handles().into_iter().collect();
        for disc in &active_warping_disconnected {
            let handle = if let Some(h) = disconnected_systems.get(&disc.solar_system_id) {
                h.clone()
            } else if let Ok(Some(h)) = ctx.systems.try_wake_if_runtime(
                disc.solar_system_id,
                crate::system_actor::SystemWakeReason::ClusterTick(
                    crate::system_actor::ClusterTickWakeReason::DisconnectedShip,
                ),
            ) {
                disconnected_systems.insert(disc.solar_system_id, h.clone());
                h
            } else {
                continue;
            };
            let Some(dest_arr) = disc.emergency_warp_dest else {
                continue;
            };
            if !handle.is_ball_scrambled_sync(disc.ship_id) || handle.is_ball_warping_sync(disc.ship_id) {
                let (_, _, _, _, _, _, warp_speed_au_s) =
                    sde_ship_physics(&ctx.sde, disc.ship_type_id);
                let cur_pos = handle
                    .get_ball_position_sync(disc.ship_id)
                    .unwrap_or_else(|| DVec3::from_array(disc.last_position));
                handle.prepare_disconnected_warp_sync(
                    disc.ship_id,
                    warp_speed_au_s,
                    cur_pos,
                    DVec3::from_array(dest_arr),
                );
            }
        }
    }

    for disc in super::disconnect_hold::collect_expired_disconnected_ships_filtered(
        ctx, now_unix, true,
    ) {
        super::disconnect_hold::finalize_expired_disconnected_ship(ctx, disc);
    }

    if step_iters > 0 {
        let dedicated_physics_active = ctx
            .dedicated_physics_ticker_active
            .load(std::sync::atomic::Ordering::Acquire);
        let mut finished_warps: std::collections::HashSet<i64> = std::collections::HashSet::new();
        for _ in 0..step_iters {
            if step_active_npc_ai_sync && !dedicated_physics_active {
                for (&sys_id, handle) in &active_systems {
                    let sync_start = std::time::Instant::now();
                    crate::services::combat_crimewatch::combat_npc_ai::step_extended_npc_ai_sync(ctx, sys_id);
                    let has_spawns = !handle.view().npc_spawn_entity_ids.is_empty();
                    if has_spawns {
                        let tick = handle.view().current_tick;
                        crate::combat::npc_ai::step_system_npc_spawns_ai_sync(ctx, sys_id, tick, 1.0);
                    }
                    super::cluster_tick_downtime::warn_sync_deadline_overrun(
                        "catch-up synchronous NPC AI/spawns step",
                        Some(sys_id),
                        None,
                        sync_start.elapsed(),
                        SYSTEM_STEP_ASK_TIMEOUT,
                    );
                }
            }
            for (&sys_id, handle) in &disconnected_systems {
                if !dedicated_physics_active {
                    let _tick = handle.try_step_full_tick(1.0);
                }
                for disc in active_warping_disconnected
                    .iter()
                    .filter(|d| d.solar_system_id == sys_id)
                {
                    if finished_warps.contains(&disc.char_id) {
                        continue;
                    }
                    let Some(dest_arr) = disc.emergency_warp_dest else {
                        continue;
                    };
                    let (_pos, arrived) =
                        handle.reconcile_disconnected_warp_sync(disc.ship_id, DVec3::from_array(dest_arr));
                    if arrived {
                        finished_warps.insert(disc.char_id);
                    }
                }
            }
        }
        if !dedicated_physics_active {
            for handle in disconnected_systems.values() {
                handle.set_last_auto_stepped_unix(now_unix);
            }
        }

        if !active_warping_disconnected.is_empty() {
            let mut warp_updates: Vec<(i64, i64, [f64; 3], bool)> = Vec::new();
            for disc in active_warping_disconnected {
                let Some(handle) = disconnected_systems
                    .get(&disc.solar_system_id)
                    .cloned()
                    .or_else(|| ctx.systems.get_handle(disc.solar_system_id))
                else {
                    continue;
                };
                let cur_pos = handle
                    .get_ball_position_sync(disc.ship_id)
                    .unwrap_or_else(|| DVec3::from_array(disc.last_position));
                let finished = finished_warps.contains(&disc.char_id)
                    || disc.emergency_warp_dest.is_some_and(|dest_arr| {
                        handle.is_ball_scrambled_sync(disc.ship_id)
                            || cur_pos.distance(DVec3::from_array(dest_arr)) <= 2_500.0
                    });
                warp_updates.push((
                    disc.char_id,
                    disc.ship_id,
                    [cur_pos.x, cur_pos.y, cur_pos.z],
                    finished,
                ));
            }
            if !warp_updates.is_empty() {
                let any_pos_or_warp_change = ctx.db.with_snapshot(|snap| {
                    warp_updates.iter().any(|(cid, sid, pos_arr, finished)| {
                        snap.item_positions.get(sid) != Some(pos_arr)
                            || snap.sp6_lifecycle.disconnected_ships.get(cid).is_some_and(|d| {
                                d.last_position != *pos_arr
                                    || (*finished && d.emergency_warp_dest.is_some())
                            })
                    })
                });
                if any_pos_or_warp_change {
                    ctx.db.with_mut_snapshot(|snap| {
                        let any_disc_change = warp_updates.iter().any(|(cid, _, pos_arr, finished)| {
                            snap.sp6_lifecycle.disconnected_ships.get(cid).is_some_and(|d| {
                                d.last_position != *pos_arr
                                    || (*finished && d.emergency_warp_dest.is_some())
                            })
                        });
                        for &(_, sid, pos_arr, _) in &warp_updates {
                            if snap.item_positions.get(&sid) != Some(&pos_arr) {
                                snap.item_positions.insert(sid, pos_arr);
                            }
                        }
                        if any_disc_change {
                            let st = snap.sp6_lifecycle.as_inner_mut();
                            for (cid, _, pos_arr, finished) in warp_updates {
                                if let Some(d) = st.disconnected_ships.get_mut(&cid) {
                                    d.last_position = pos_arr;
                                    if finished {
                                        d.emergency_warp_dest = None;
                                    }
                                }
                            }
                        }
                    });
                }
            }
        }
    }

    let expired_disconnected =
        super::disconnect_hold::collect_expired_disconnected_ships(ctx, now_unix);

    // 3. Finalize completed 30s Safe Logoffs (`plan:SP-6`, `feat:character.safe-logoff`)
    // parity: feat:character.safe-logoff
    for entry in completed_safe_logoffs {
        super::abandon_drones_and_fighters_for_ship_sync(
            ctx,
            entry.char_id,
            entry.ship_id,
            entry.solar_system_id,
        );
        let handle_opt = ctx.systems.get_handle(entry.solar_system_id);
        if let Some(pos) = handle_opt
            .as_ref()
            .and_then(|h| h.get_ball_position_sync(entry.ship_id))
        {
            let _ = ctx.db.try_with_mut_snapshot(|snap| -> Result<(), String> {
                snap.item_positions
                    .insert(entry.ship_id, [pos.x, pos.y, pos.z]);
                Ok(())
            });
        }
        super::disconnect_hold::cleanup_ship_modules_and_cyno_on_despawn(
            ctx,
            entry.char_id,
            entry.ship_id,
        );
        crate::router::clear_ship_cloak_and_warp_settle_for_ship(
            ctx,
            entry.solar_system_id,
            entry.ship_id,
        );
        super::cluster_tick_downtime::finalize_safe_logoff_sessions_with_hook(
            ctx,
            entry.char_id,
            |emit_activation| {
                if let Some(ref handle) = handle_opt {
                    handle.try_remove_ball(entry.ship_id);
                }
                if emit_activation {
                    crate::router::notify_registry::emit_typed_char_with_db(
                        &ctx.db,
                        Some(&*ctx.pending_notifications),
                        Some(&ctx.notify_tx),
                        entry.char_id,
                        crate::router::notify_registry::OnSafeLogoffActivated,
                    );
                }
            },
        );
    }

    // 4. Finalize expired ungraceful logoff / disconnect ship removal timers (`plan:SP-6`)
    for disc in expired_disconnected {
        super::disconnect_hold::finalize_expired_disconnected_ship(ctx, disc);
    }

    // 5. Detonate due server-driven self-destructs (`feat:lifecycle.self-destruct-server-timer`)
    for due in due_self_destructs {
        execute_due_self_destruct_sync(ctx, &due, now_unix);
    }

    // 6. Collapse expired Abyssal pockets (`feat:lifecycle.abyssal-disconnect`)
    for ab in due_abyssal {
        with_mut_sp6_state(&ctx.db, |st| {
            st.disconnected_ships.remove(&ab.char_id);
            st.safe_logoffs.remove(&ab.char_id);
        });
        execute_due_abyssal_collapse_sync(ctx, &ab, now_unix);
    }

    // 6b. Sweep expired Void Space sessions, despawn expired un-entered Abyssal trace balls, and clear expired Zarzakh gate locks.
    crate::services::pve_abyssal_lifecycle::sweep_expired_void_space_sessions_sync(ctx, now_unix);
    let expired_traces: Vec<(u32, i64)> = if crate::services::pve_special_sites_abyssal::read_abyssal_state(
        ctx,
        |st| st.traces.values().any(|t| t.expires_at_sec > 0 && now_unix >= t.expires_at_sec),
    ) {
        crate::services::pve_special_sites_abyssal::with_abyssal_state(ctx, |st| {
            let mut out = Vec::new();
            st.traces.retain(|&tid, t| {
                if t.expires_at_sec > 0 && now_unix >= t.expires_at_sec {
                    out.push((t.origin_solar_system_id, tid));
                    false
                } else {
                    true
                }
            });
            out
        })
    } else {
        Vec::new()
    };
    for (origin_sys, tid) in expired_traces {
        if let Some(h) = ctx.systems.get_handle(origin_sys) {
            h.try_remove_ball(tid);
        }
    }
    let expired_zarzakh_locks: Vec<(i64, i64)> = if ctx
        .db
        .with_snapshot(|snap| snap.zarzakh_gate_locks.values().any(|&(_, exp)| now_unix >= exp))
    {
        ctx.db.with_mut_snapshot(|snap| {
            let mut out = Vec::new();
            snap.zarzakh_gate_locks.retain(|&cid, &mut (gate_id, exp)| {
                if now_unix >= exp {
                    out.push((cid, gate_id));
                    false
                } else {
                    true
                }
            });
            out
        })
    } else {
        Vec::new()
    };
    for (cid, gate_id) in expired_zarzakh_locks {
        crate::services::quasar_sov_services::publish_stargate_lock_deactivated_notice(
            &ctx.quasar_gateway,
            cid,
            30_100_000,
            gate_id,
            now_unix,
        );
    }

    crate::services::notify_emitters_skills_trade_godma::sweep_due_login_milestones_and_alpha_injectors(
        ctx,
        now_unix,
    );
    crate::services::pve_dungeon_runtime::expire_due_dungeon_loot_grace_sync(ctx);

    // 7. Decay expired wrecks (2h = 7200s), corpses (2h = 7200s), jetcans (1h = 3600s),
    //    and Mobile Warp Disruptors (SDE decay = 48h), and complete anchoring Mobile Warp Disruptors
    //    (`feat:lifecycle.wreck-restart`, `feat:lifecycle.mobile_warp_disruptor-lifecycle`)
    let mut balls_to_remove: Vec<(u32, i64, bool)> = Vec::new();
    let (expired_ids, newly_anchored_ids, bubbles_to_activate): (
        Vec<(i64, u32, bool)>,
        Vec<i64>,
        Vec<(u32, i64, DVec3, f64)>,
    ) = ctx.db.with_snapshot(|snap| {
        let st = &snap.sp6_lifecycle;
        let mut expired_ids: Vec<(i64, u32, bool)> = Vec::new();
        let mut newly_anchored_ids: Vec<i64> = Vec::new();
        let mut bubbles_to_activate: Vec<(u32, i64, DVec3, f64)> = Vec::new();
        let deployable_state = crate::services::mobile_deployables::read_deployable_state_snap(snap);
        let candidate_ids: std::collections::BTreeSet<i64> = st
            .space_object_meta
            .keys()
            .chain(deployable_state.deployables.keys())
            .copied()
            .collect();

        for item_id in candidate_ids {
            let Some(item) = snap.items.get(&item_id) else {
                continue;
            };
            if !(30_000_000..=34_000_000).contains(&item.location_id) {
                continue;
            }
            if crate::services::pve_homefront_runtime::is_active_homefront_space_object_in_snap(
                snap,
                item.item_id,
            ) {
                continue;
            }
            let sys_id = item.location_id as u32;
            let group_id = ctx
                .sde
                .types
                .get(&item.type_id)
                .map(|t| t.group_id)
                .unwrap_or(0);
            let is_wreck = item.type_id == 26557 || group_id == 186;
            let is_corpse = item.type_id == 25;
            let is_jetcan = item.type_id == 23;
            let is_mwd_bubble = group_id == 361;
            let obj_meta = st.space_object_meta.get(&item.item_id);

            if obj_meta.and_then(|m| m.planet_id).is_some() {
                if let Some(created) = obj_meta.and_then(|m| m.created_unix) {
                    if now_unix >= created.saturating_add(PLANETARY_LAUNCH_DECAY_SECS) {
                        expired_ids.push((item.item_id, sys_id, false));
                    }
                }
            } else if is_wreck || is_corpse {
                if let Some(created) = obj_meta.and_then(|m| m.created_unix) {
                    if now_unix >= created.saturating_add(WRECK_DECAY_LIFETIME_SECS) {
                        expired_ids.push((item.item_id, sys_id, false));
                    }
                }
            } else if is_jetcan {
                if let Some(created) = obj_meta.and_then(|m| m.created_unix) {
                    if now_unix >= created.saturating_add(JETCAN_DECAY_LIFETIME_SECS) {
                        expired_ids.push((item.item_id, sys_id, false));
                    }
                }
            } else if is_mwd_bubble {
                if let Some(start_u) =
                    obj_meta.and_then(|m| m.anchor_start_unix.or(m.created_unix))
                {
                    let decay_secs =
                        sde_mobile_warp_disruptor_decay_secs(&ctx.sde, item.type_id);
                    if now_unix >= start_u.saturating_add(decay_secs) {
                        expired_ids.push((item.item_id, sys_id, true));
                    } else {
                        let delay_s = obj_meta.map(|m| m.anchoring_delay_secs).unwrap_or(0.0);
                        let already_done = obj_meta.is_some_and(|m| m.anchor_completed);
                        if !already_done && now_unix >= start_u.saturating_add(delay_s.ceil() as u64)
                        {
                            let pos_arr = snap.item_positions.get(&item.item_id).copied().unwrap_or([0.0, 0.0, 0.0]);
                            let radius = obj_meta.and_then(|m| m.bubble_radius_m).unwrap_or(20_000.0);
                            newly_anchored_ids.push(item.item_id);
                            bubbles_to_activate.push((sys_id, item.item_id, DVec3::from_array(pos_arr), radius));
                        }
                    }
                }
            } else if let Some(rec) = deployable_state.deployables.get(&item.item_id) {
                if now_unix >= rec.expires_at_unix {
                    expired_ids.push((item.item_id, sys_id, false));
                } else {
                    let delay_s = obj_meta.map(|m| m.anchoring_delay_secs).unwrap_or(0.0);
                    let already_done = obj_meta.is_some_and(|m| m.anchor_completed);
                    if !already_done && !rec.is_unanchored && now_unix >= rec.anchor_start_unix.saturating_add(delay_s.ceil() as u64) {
                        newly_anchored_ids.push(item.item_id);
                    }
                }
            } else if (matches!(group_id, 12 | 340 | 448)
                || ctx.sde.types.get(&item.type_id).is_some_and(|t| t.effect_ids.contains(&649) && t.capacity > 0.0))
                && !crate::services::mobile_deployables::is_mobile_structure(&ctx.sde, item.type_id)
            {
                if let Some(start_u) = obj_meta.and_then(|m| m.anchor_start_unix) {
                    if now_unix >= start_u.saturating_add(super::SECURE_CONTAINER_DECAY_SECS) {
                        expired_ids.push((item.item_id, sys_id, false));
                    } else {
                        let delay_s = obj_meta.map(|m| m.anchoring_delay_secs).unwrap_or(0.0);
                        let already_done = obj_meta.is_some_and(|m| m.anchor_completed);
                        if !already_done && now_unix >= start_u.saturating_add(delay_s.ceil() as u64) {
                            newly_anchored_ids.push(item.item_id);
                        }
                    }
                } else if let Some(created_u) = obj_meta.and_then(|m| m.created_unix) {
                    if now_unix >= created_u.saturating_add(WRECK_DECAY_LIFETIME_SECS) {
                        expired_ids.push((item.item_id, sys_id, false));
                    }
                }
            }
        }
        (expired_ids, newly_anchored_ids, bubbles_to_activate)
    });

    if !expired_ids.is_empty() || !newly_anchored_ids.is_empty() {
        ctx.db.with_mut_snapshot(|snap| {
            for iid in newly_anchored_ids {
                snap.sp6_lifecycle
                    .space_object_meta
                    .entry(iid)
                    .or_default()
                    .anchor_completed = true;
            }

            if !expired_ids.is_empty() {
                for (iid, sys_id, is_bubble) in &expired_ids {
                    snap.items.remove(iid);
                    snap.item_positions.remove(iid);
                    snap.sp6_lifecycle.space_object_meta.remove(iid);
                    snap.sp6_lifecycle.ship_combat_hp.remove(iid);
                    snap.combat_crimewatch_state
                        .as_inner_mut()
                        .container_lifetimes
                        .remove(iid);
                    balls_to_remove.push((*sys_id, *iid, *is_bubble));
                }
                remove_direct_children_of_expired_items(
                    snap,
                    expired_ids.iter().map(|(iid, _, _)| *iid),
                );
                crate::services::mobile_deployables::write_deployable_state_snap(snap, |dst| {
                    for (iid, _, _) in &expired_ids {
                        dst.deployables.remove(iid);
                    }
                });
            }
        });
    }

    for (sys_id, iid, is_bubble) in balls_to_remove {
        if let Some(handle) = ctx.systems.get_handle(sys_id) {
            if is_bubble {
                handle.try_remove_warp_bubble(iid);
            }
            handle.try_remove_ball(iid);
        }
    }
    for (sys_id, iid, pos, radius) in bubbles_to_activate {
        if let Some(handle) = ctx.systems.get_handle(sys_id) {
            handle.try_add_mobile_warp_disruptor(iid, pos, radius);
        }
    }
}

/// Production 1 Hz background cluster tick (`#735`).
/// Honors `ctx.is_clock_paused()` and `ctx.time_acceleration_multiplier()`, running the unified
/// synchronous subsystem pipeline (`run_clock_advanced_sync_pipeline`) alongside async cluster tasks.
pub async fn tick_background_cluster(ctx: &ServerContext) {
    tick_background_cluster_with_step(ctx, ctx.time_acceleration_multiplier()).await;
}

/// Runs one background cluster tick where the server clock advanced by `explicit_step_secs` (`>= 1`).
/// IceBelt anomalies are permanent system anomalies respawned by `tick_all_ice_belt_respawns_sync`
/// 4 hours after depletion, so they must not be deleted by generic combat-anomaly lifetime pruning.
pub(crate) fn sweep_expired_cosmic_anomalies_and_signatures(ctx: &ServerContext, now_unix: u64) {
    let has_expired_cosmic = ctx.db.with_snapshot(|snap| {
        snap.cosmic_anomalies.values().any(|anoms| {
            anoms.iter().any(|a| {
                !matches!(a.anomaly_type.as_str(), "IceBelt" | "OreAnomaly")
                    && a.lifetime_seconds > 0
                    && now_unix >= a.created_unix.saturating_add(a.lifetime_seconds)
            })
        }) || snap.cosmic_signatures.values().any(|sigs| {
            sigs.iter().any(|s| {
                !s.sig_group.eq_ignore_ascii_case("wormhole")
                    && !matches!(s.sig_group.as_str(), "IceBelt" | "OreAnomaly" | "Ore" | "Gas")
                    && s.lifetime_seconds > 0
                    && now_unix >= s.created_unix.saturating_add(s.lifetime_seconds)
            })
        })
    });
    if has_expired_cosmic {
        let mut expired_anoms_by_sys: Vec<(u32, Vec<String>)> = Vec::new();
        let mut expired_sigs_by_sys: Vec<(u32, Vec<String>)> = Vec::new();
        ctx.db.with_mut_snapshot(|snap| {
            for (&sys_id, anoms) in snap.cosmic_anomalies.iter_mut() {
                let mut removed = Vec::new();
                anoms.retain(|a| {
                    let keep = matches!(a.anomaly_type.as_str(), "IceBelt" | "OreAnomaly")
                        || a.lifetime_seconds == 0
                        || now_unix < a.created_unix.saturating_add(a.lifetime_seconds);
                    if !keep && !a.cleared {
                        removed.push(a.anomaly_id.clone());
                    }
                    keep
                });
                if !removed.is_empty() {
                    expired_anoms_by_sys.push((sys_id, removed));
                }
            }
            for (&sys_id, sigs) in snap.cosmic_signatures.iter_mut() {
                let mut removed = Vec::new();
                sigs.retain(|s| {
                    let keep = s.sig_group.eq_ignore_ascii_case("wormhole")
                        || matches!(s.sig_group.as_str(), "IceBelt" | "OreAnomaly" | "Ore" | "Gas")
                        || s.lifetime_seconds == 0
                        || now_unix < s.created_unix.saturating_add(s.lifetime_seconds);
                    if !keep && !s.collapsed {
                        removed.push(s.signature_id.clone());
                    }
                    keep
                });
                if !removed.is_empty() {
                    expired_sigs_by_sys.push((sys_id, removed));
                }
            }
        });
        for (sys_id, removed_ids) in expired_anoms_by_sys {
            crate::services::fleet_social::fleet_social_scanning::emit_signal_tracker_anomaly_delta(
                ctx,
                sys_id,
                &[],
                &removed_ids,
            );
        }
        for (sys_id, removed_ids) in expired_sigs_by_sys {
            crate::services::fleet_social::fleet_social_scanning::emit_signal_tracker_signature_delta(
                ctx,
                sys_id,
                &[],
                &removed_ids,
            );
        }
    }
}

pub async fn tick_background_cluster_with_step(ctx: &ServerContext, explicit_step_secs: u64) {
    Box::pin(tick_background_cluster_with_step_inner(ctx, explicit_step_secs)).await;
}

async fn tick_background_cluster_with_step_inner(ctx: &ServerContext, explicit_step_secs: u64) {
    if explicit_step_secs == 0 {
        return;
    }
    let now_unix = ctx.now_unix();
    if crate::services::serverops_cluster::is_scheduled_downtime_enabled(ctx) {
        let _ = crate::services::serverops_cluster::step_downtime_countdown_warnings(ctx, now_unix);
    }
    if crate::services::serverops_cluster::is_auto_cluster_tidi_enabled(ctx) {
        let _ = crate::services::serverops_cluster::rebalance_overloaded_worker_nodes(ctx);
        let _ = crate::services::serverops_cluster::recompute_cluster_node_tidi(ctx);
    }
    let dt_sec = ctx.systems.downtime_utc_secs_of_day();
    let sec_of_day = now_unix % 86_400;
    let in_downtime_window = sec_of_day >= dt_sec && sec_of_day < dt_sec.saturating_add(900);
    let now_day_idx = now_unix.saturating_sub(dt_sec) / 86_400;
    let last_dt_day_idx = super::with_sp6_state(&ctx.db, |st| st.last_downtime_day_idx);
    let action = match last_dt_day_idx {
        Some(last_idx) if now_day_idx > last_idx => with_mut_sp6_state(&ctx.db, |st| {
            st.last_downtime_day_idx = Some(now_day_idx);
            if in_downtime_window { 2 } else { 1 }
        }),
        None => with_mut_sp6_state(&ctx.db, |st| {
            st.last_downtime_day_idx = Some(now_day_idx);
            0
        }),
        _ => 0,
    };
    if action == 2 && crate::services::serverops_cluster::is_scheduled_downtime_enabled(ctx) {
        let _ = crate::services::serverops_cluster::start_daily_downtime_window(ctx);
    } else if action > 0 {
        let _ = crate::services::serverops_cluster::execute_daily_maintenance_jobs(ctx);
    } else {
        let _ = crate::services::serverops_cluster::maybe_complete_scheduled_downtime_restart(ctx, now_unix);
    }

    let cached_prev = ctx
        .cluster_tick_last_unix
        .load(std::sync::atomic::Ordering::Acquire);
    let db_prev = if cached_prev == 0 {
        ctx.db.with_snapshot(|snap| {
            snap.service_state_blobs
                .get("cluster_tick_last_unix")
                .and_then(|s| s.parse::<u64>().ok())
        })
    } else {
        Some(cached_prev)
    };
    let (prev, tick_secs) = match db_prev {
        Some(prior) if now_unix <= prior => {
            // Tick overrun (`now_unix == prior`) or backward wall-clock step (`now_unix < prior`):
            // never move `cluster_tick_last_unix` backward and return a 0-second delta (`#863`).
            ctx.cluster_tick_last_unix
                .fetch_max(prior, std::sync::atomic::Ordering::AcqRel);
            (prior, 0)
        }
        Some(prior) => {
            let mut cur = cached_prev;
            let claimed_prev = loop {
                if cur >= now_unix {
                    break None;
                }
                match ctx.cluster_tick_last_unix.compare_exchange_weak(
                    cur,
                    now_unix,
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Acquire,
                ) {
                    Ok(old) => break Some(if old == 0 { prior } else { old }),
                    Err(actual) => cur = actual,
                }
            };
            match claimed_prev {
                Some(p) if now_unix > p => (p, now_unix.saturating_sub(p)),
                Some(p) => (p, 0),
                None => (now_unix, 0),
            }
        }
        None => {
            let initial_prev = now_unix.saturating_sub(explicit_step_secs.max(1));
            let claimed_prev = match ctx.cluster_tick_last_unix.compare_exchange(
                0,
                now_unix,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            ) {
                Ok(_) => Some(initial_prev),
                Err(actual) if actual < now_unix => {
                    let mut cur = actual;
                    loop {
                        if cur >= now_unix {
                            break None;
                        }
                        match ctx.cluster_tick_last_unix.compare_exchange_weak(
                            cur,
                            now_unix,
                            std::sync::atomic::Ordering::AcqRel,
                            std::sync::atomic::Ordering::Acquire,
                        ) {
                            Ok(old) => break Some(old),
                            Err(next) => cur = next,
                        }
                    }
                }
                Err(_) => None,
            };
            match claimed_prev {
                Some(p) => (p, now_unix.saturating_sub(p)),
                None => (now_unix, 0),
            }
        }
    };
    let persisted = {
        let cur = ctx
            .cluster_tick_persisted_unix
            .load(std::sync::atomic::Ordering::Relaxed);
        if cur == 0 {
            if let Some(ts) = db_prev {
                ctx.cluster_tick_persisted_unix
                    .store(ts, std::sync::atomic::Ordering::Relaxed);
                ts
            } else {
                0
            }
        } else {
            cur
        }
    };
    let should_persist_tick = db_prev.is_none()
        || (now_unix >= persisted.saturating_add(60)
            && ctx.db.with_snapshot(|s| s.pve_special_sites.initialized));
    if should_persist_tick {
        let offset_secs = ctx.clock().offset_secs();
        let _ = ctx.db.tx("cluster_tick_persist", |wtx| {
            wtx.snap
                .service_state_blobs
                .insert("cluster_tick_last_unix".into(), now_unix.to_string());
            wtx.snap
                .service_state_blobs
                .insert("__server_now_unix".into(), now_unix.to_string());
            wtx.set_clock_offset_secs(offset_secs);
            Ok::<_, eve_db::TxError>(())
        });
        ctx.cluster_tick_persisted_unix
            .store(now_unix, std::sync::atomic::Ordering::Relaxed);
    }

    // Execute the unified synchronous per-tick pipeline (`#735`):
    // - `on_advance_secs_internal(ctx, prev, tick_secs, false, false)` (including disconnected warp reconciliation)
    // - `pve_special_sites::on_server_clock_advanced`
    // - `tick_all_metenox_moon_drills`
    // - `purge_expired_boosters_all`
    // - `advance_skill_queues`
    // - `tick_fleet_lifecycle`
    // - `tick_all_ice_belt_respawns_sync`
    // - `sweep_expired_bookmarks_and_notify`
    // - jetcan & moon extraction natural decay
    // - `active_moon_probes` survey arrival notifications
    // - `sync_all_alliance_timers`
    // - `sync_all_structures`
    if tick_secs > 0 {
        let pipeline_start = std::time::Instant::now();
        ctx.run_clock_advanced_sync_pipeline(prev, tick_secs, false, false);
        super::cluster_tick_downtime::warn_sync_deadline_overrun(
            "cluster tick synchronous clock-advance pipeline",
            None,
            Some(tick_secs),
            pipeline_start.elapsed(),
            SYSTEM_STEP_ASK_TIMEOUT,
        );
    }
    if let Some(hooks) = try_cluster_tick_economy_hooks(&ctx.sde) {
        (hooks.tick_all_colonies_background)(ctx, now_unix);
    }

    crate::services::mining_advanced::tick_all_moon_extractions(ctx).await;
    crate::services::mining_phased_autotarget::tick_phased_asteroid_fields(ctx, now_unix).await;
    crate::services::quasar_payment_store_types::process_due_payment_schedules(&ctx.db, &ctx.quasar_gateway.pending_notices, now_unix);
    let pending_gw_notices: Vec<_> = ctx
        .quasar_gateway
        .pending_notices
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .drain(..)
        .collect();
    for (scope, payload) in pending_gw_notices {
        let _ = ctx.quasar_gateway.publish_notice(scope, payload, now_unix);
    }
    crate::services::quasar_cosmetics_skinr::settle_completed_skinr_jobs_with_notices(
        &ctx.db,
        &ctx.quasar_gateway.queued_notices,
        now_unix,
    );
    for (scope, payload, ts) in ctx.quasar_gateway.drain_queued_notices() {
        let _ = ctx.quasar_gateway.publish_notice(scope, payload, ts);
    }

    sweep_expired_cosmic_anomalies_and_signatures(ctx, now_unix);
    crate::services::space_destiny::expire_and_respawn_wormholes_in_cluster(ctx, now_unix).await;
    crate::services::space_destiny::expire_all_overdue_probes(ctx, now_unix).await;
    crate::services::sov_gameplay::tick_sov_gameplay(ctx, now_unix).await;
    crate::services::fw_gameplay::tick_fw_gameplay(ctx, now_unix).await;
    crate::services::combat_npc_encounters::tick_overdue_npc_bounty_payouts(ctx, now_unix);
    let _ = crate::services::pve_ess_reserve_banks::tick_ess_main_bank_autopayout(ctx, now_unix);
    let _ = crate::services::pve_ess_reserve_banks::tick_ess_reserve_bank_links(ctx, now_unix).await;

    let due_bounty_ticks: Vec<(u32, i64)> = ctx.db.with_mut_snapshot(|snap| {
        let cw = &snap.combat_crimewatch_state;
        if !cw.pending_bounty_ticks.values().any(|&pending| pending > 0.0) {
            return Vec::new();
        }
        let mut due = Vec::new();
        let mut missing_flush = Vec::new();
        for (&(sys_id, char_id), &pending) in &cw.pending_bounty_ticks {
            if pending <= 0.0 {
                continue;
            }
            match cw.bounty_tick_next_flush_unix.get(&(sys_id, char_id)).copied() {
                Some(next_flush) if now_unix >= next_flush => due.push((sys_id, char_id)),
                Some(_) => {}
                None => missing_flush.push((sys_id, char_id)),
            }
        }
        if !due.is_empty() || !missing_flush.is_empty() {
            let cw_mut = &mut snap.combat_crimewatch_state;
            for key in &due {
                cw_mut.bounty_tick_next_flush_unix.remove(key);
            }
            let scheduled = now_unix.saturating_add(1_200);
            for key in missing_flush {
                cw_mut
                    .bounty_tick_next_flush_unix
                    .entry(key)
                    .or_insert(scheduled);
            }
        }
        due
    });
    for (sys_id, char_id) in due_bounty_ticks {
        let _ = crate::services::combat_npc_encounters::flush_npc_bounty_tick(
            ctx,
            sys_id,
            char_id,
            0.0,
        );
    }

    crate::combat::crimewatch::tick_concord_responses(ctx, now_unix).await;

    let _ = crate::services::mining_cycle::process_mining_cycles(ctx).await;
    let _ = crate::sp6_lifecycle::step_repeating_drone_mining(ctx, now_unix).await;
    let _ = crate::sp6_lifecycle::step_returning_drones(ctx).await;
    let active_handles = ctx.systems.active_system_handles();
    let active_sys_set: std::collections::HashSet<u32> =
        active_handles.iter().map(|&(sys_id, _)| sys_id).collect();
    let (chars_in_system, piloted_ships_by_sys): (
        std::collections::HashSet<u32>,
        std::collections::HashMap<u32, i64>,
    ) = if active_handles.is_empty() {
        (
            std::collections::HashSet::new(),
            std::collections::HashMap::new(),
        )
    } else {
        ctx.db.with_snapshot(|snap| {
            let mut chars_sys = std::collections::HashSet::new();
            let mut piloted_map = std::collections::HashMap::new();
            for c in snap.characters.values() {
                if active_sys_set.contains(&c.solar_system_id) {
                    chars_sys.insert(c.solar_system_id);
                    if c.station_id.is_none()
                        && c.structure_id.is_none()
                        && c.active_ship_id > 0
                    {
                        piloted_map
                            .entry(c.solar_system_id)
                            .or_insert(c.active_ship_id);
                    }
                }
            }
            (chars_sys, piloted_map)
        })
    };
    for &(sys_id, _) in &active_handles {
        if (30_000_000..31_000_000).contains(&sys_id) {
            let has_piloted_ship_in_space = piloted_ships_by_sys.contains_key(&sys_id);
            if has_piloted_ship_in_space {
                let has_belt = ctx
                    .sde
                    .celestials_in_system(sys_id)
                    .iter()
                    .any(|c| c.group_id == 9);
                let has_station = ctx
                    .sde
                    .solar_systems
                    .get(&sys_id)
                    .is_some_and(|s| !s.stations.is_empty());
                if has_belt && has_station {
                    let _ = ctx.living_world.ensure_system_mining_op(sys_id, &ctx.sde);
                }
                if ctx
                    .sde
                    .stargates()
                    .values()
                    .any(|g| g.from_solar_system_id == sys_id)
                {
                    let _ = ctx.living_world.ensure_system_hauler_convoy(sys_id, &ctx.sde);
                    let _ = ctx
                        .living_world
                        .materialize_system_lod2(sys_id, &ctx.systems, &ctx.sde)
                        .await;
                }
            }
        }
    }
    let _ = ctx
        .living_world
        .step_all_hauler_convoys(&ctx.systems, &ctx.db, &ctx.sde)
        .await;
    let _ = ctx
        .living_world
        .step_all_mining_ops(&ctx.systems, &ctx.db, &ctx.sde)
        .await;
    crate::services::pve_fob_observatory::step_living_world_fob_and_observatory_spawns(ctx).await;

    for &(sys_id, ref handle) in &active_handles {
        if handle.is_hibernated() && !chars_in_system.contains(&sys_id) && handle.idle_ticks() > 0 {
            continue;
        }
        let _ = crate::services::combat_npc_police::check_and_spawn_faction_police(ctx, sys_id).await;
    }
    if !active_handles.is_empty() {
        let cs_cooldowns = ctx.db.with_snapshot(|snap| {
            snap.combat_crimewatch_state
                .clone_soldier_cooldown_until
                .clone()
        });
        let (
            navy_present,
            drifter_present,
            cs_alive_set,
            mordu_alive_set,
            officer_alive_set,
        ) = {
            let mut navy_present = std::collections::HashSet::new();
            let mut drifter_present = std::collections::HashSet::new();
            let mut cs_alive = std::collections::HashSet::new();
            let mut mordu_alive = std::collections::HashSet::new();
            let mut officer_alive = std::collections::HashSet::new();
            ctx.systems.visit_all_npc_runtime_partitions(|sys_id, part| {
                    if !active_sys_set.contains(&sys_id) {
                        return;
                    }
                    for n in part.npc_entities.values() {
                        if n.archetype == "Navy" || n.archetype.ends_with("Navy") {
                            navy_present.insert(n.solar_system_id);
                        } else if n.archetype == "Drifter" {
                            drifter_present.insert(n.solar_system_id);
                        } else if n.archetype == "CloneSoldier" {
                            cs_alive.insert(n.solar_system_id);
                        } else if n.archetype == "MorduCommander" {
                            mordu_alive.insert(n.solar_system_id);
                        } else if ctx
                            .sde
                            .types
                            .get(&n.type_id)
                            .is_some_and(|t| matches!(t.group_id, 553 | 559 | 564 | 569 | 574))
                        {
                            officer_alive.insert(n.solar_system_id);
                        }
                    }
                },
            );
            (
                navy_present,
                drifter_present,
                cs_alive,
                mordu_alive,
                officer_alive,
            )
        };
        let mut navy_plans = Vec::new();
        for &(sys_id, ref handle) in &active_handles {
            if handle.is_hibernated()
                && !chars_in_system.contains(&sys_id)
                && handle.idle_ticks() > 0
            {
                continue;
            }
            if let Some(plan) =
                crate::services::combat_npc_police::plan_empire_navy_patrol_with_preloaded(
                    ctx,
                    sys_id,
                    navy_present.contains(&sys_id),
                    piloted_ships_by_sys.get(&sys_id).copied(),
                )
                .await
            {
                navy_plans.push(plan);
            }
        }
        // Plan belt rats inside each live system actor without blocking or holding cross-system locks (`#869`, `#1541`).
        let mut belt_plans = Vec::new();
        let mut belt_id_total: i64 = 0;
        for &(sys_id, ref handle) in &active_handles {
            let skip_if_hibernated_no_due_timer = handle.is_hibernated()
                && !chars_in_system.contains(&sys_id)
                && handle.idle_ticks() > 0;
            let Some((planned_groups, special_specs)) = handle
                .npc_spawns_plan_belt_rats(
                    now_unix,
                    skip_if_hibernated_no_due_timer,
                    drifter_present.contains(&sys_id),
                    cs_cooldowns.get(&sys_id).copied(),
                    cs_alive_set.contains(&sys_id),
                    mordu_alive_set.contains(&sys_id),
                    officer_alive_set.contains(&sys_id),
                )
                .await
            else {
                continue;
            };
            let group_npcs: i64 = planned_groups
                .iter()
                .map(|(_, sg, _)| sg.npc_type_ids.len() as i64)
                .sum();
            let count = group_npcs + special_specs.len() as i64;
            if count > 0 {
                belt_id_total += count;
                belt_plans.push((sys_id, planned_groups, special_specs, count));
            }
        }
        let navy_id_total: i64 = navy_plans.iter().map(|p| p.specs.len() as i64).sum();
        let total_new_ids = navy_id_total + belt_id_total;
        if total_new_ids > 0 {
            let mut next_start_id = ctx.db.with_mut_snapshot(|snap| {
                let start = snap.next_entity_id + 1;
                snap.next_entity_id += total_new_ids;
                start
            });
            let mut built_specialized = Vec::new();
            let mut spawned_belt_entities_by_sys = Vec::new();
            for plan in navy_plans {
                let count = plan.specs.len() as i64;
                let _ = crate::services::combat_npc_police::execute_navy_patrol_plan_with_start_id(
                    ctx,
                    plan,
                    next_start_id,
                    &mut built_specialized,
                )
                .await;
                next_start_id += count;
            }
            for (sys_id, planned_groups, special_specs, count) in belt_plans {
                let (_spawned_ids, entities) =
                    crate::combat::npc_ai::NpcSpawnManager::execute_belt_rat_plan_detached_with_start_id(
                        ctx,
                        sys_id,
                        planned_groups,
                        special_specs,
                        next_start_id,
                        &mut built_specialized,
                    )
                    .await;
                if !entities.is_empty() {
                    spawned_belt_entities_by_sys.push((sys_id, entities));
                }
                next_start_id += count;
            }
            if !spawned_belt_entities_by_sys.is_empty() {
                for (sys_id, entities) in spawned_belt_entities_by_sys {
                    if let Some(handle) = ctx.systems.get_handle(sys_id) {
                        let _ = handle.npc_spawns_commit_entities(entities).await;
                    }
                }
            }
            if !built_specialized.is_empty() {
                let mut by_sys: std::collections::BTreeMap<
                    u32,
                    Vec<crate::services::combat_crimewatch::ExtendedNpcEntity>,
                > = std::collections::BTreeMap::new();
                for (_ball_id, entity) in built_specialized {
                    by_sys.entry(entity.solar_system_id).or_default().push(entity);
                }
                for (sys_id, entities) in by_sys {
                    crate::services::combat_crimewatch::insert_extended_npcs(
                        ctx, sys_id, entities,
                    );
                }
            }
        }
    }

    let mut has_long_idle_candidate = false;
    for (sys_id, handle) in active_handles {
        let is_hibernated_empty = handle.is_hibernated() && !chars_in_system.contains(&sys_id);
        if is_hibernated_empty {
            let idle_count = handle.record_idle_tick();
            // Refcounts: SystemManager registry (1) + actor task (1) + this loop's `handle` (1) = 3.
            if idle_count >= 60 && handle.strong_handle_count() <= 3 {
                has_long_idle_candidate = true;
            }
        } else if !ctx
            .dedicated_physics_ticker_active
            .load(std::sync::atomic::Ordering::Acquire)
        {
            let phys_steps = explicit_step_secs.clamp(1, 60);
            for step_idx in 0..phys_steps {
                if step_idx == 0 && handle.take_auto_stepped_at(now_unix) {
                    continue;
                }
                step_single_system_physics_step(ctx, sys_id, &handle).await;
            }
        }
        if (32_000_000..=32_999_999).contains(&sys_id) {
            crate::services::pve_special_sites_abyssal::prune_out_of_bounds_abyssal_probes(ctx, sys_id);
            crate::services::notify_emitters_tournaments_anomalies::sync_deathzone_state_notifications(ctx, sys_id);
        }
        if !is_hibernated_empty {
            let _ = crate::services::insurgency_services::step_system_insurgency_tick(ctx, sys_id).await;
            let _ = crate::services::combat_crimewatch::combat_wrecks_killmails::step_wreck_and_jetcan_decay(
                ctx, sys_id, now_unix,
            )
            .await;
        }
    }
    if has_long_idle_candidate {
        let _ = ctx.systems.evict_idle_systems_with_min_ticks(300, 60).await;
    }
    crate::services::pve_dungeon_runtime::tick_background_dungeon_runtime(ctx).await;
}

/// Maximum physics steps replayed per ticker wake when the runtime falls behind (`#870`).
pub const MAX_PHYSICS_BACKLOG_STEPS: u64 = 3;
/// Per-system physics step ask timeout so a wedged actor never hangs the ticker (`#841`).
pub const SYSTEM_STEP_ASK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
/// Per-tick wait budget for the dedicated physics ticker so one stalled system cannot delay healthy systems past the 1 Hz boundary (`#1208`).
pub const PHYSICS_TICK_STEP_BUDGET: std::time::Duration = std::time::Duration::from_millis(850);

/// Clamps wall-clock physics ticker elapsed seconds to `1..=MAX_PHYSICS_BACKLOG_STEPS` (`#870`).
pub fn clamp_physics_ticker_backlog(raw_elapsed_secs: u64) -> u64 {
    raw_elapsed_secs.clamp(1, MAX_PHYSICS_BACKLOG_STEPS)
}

/// Accumulates wall-clock ticker elapsed time while preserving sub-second remainders across
/// all wakes (both sub-1 s wakeups and multi-second overruns) (`#1207`, `#1169`), returning
/// `(raw_full_secs, next_remainder)`. Callers that forward directly to
/// [`step_active_systems_physics_tick_with_budget`] pass `raw_full_secs` unclamped because the
/// step runner itself clamps executed steps to [`MAX_PHYSICS_BACKLOG_STEPS`] while using the
/// skipped overrun seconds for `DoSimClockRebase` sim-clock reconciliation.
pub fn accumulate_physics_ticker_elapsed_secs(
    raw_elapsed: std::time::Duration,
    subsec_remainder: std::time::Duration,
) -> (u64, std::time::Duration) {
    let total = raw_elapsed.saturating_add(subsec_remainder);
    let full_secs = total.as_secs();
    let next_remainder = total.saturating_sub(std::time::Duration::from_secs(full_secs));
    (full_secs, next_remainder)
}

/// Accumulates wall-clock ticker elapsed time while preserving sub-second remainders across
/// all wakes (both sub-1 s wakeups and multi-second overruns) (`#1207`, `#1169`), returning
/// `(clamped_steps, next_remainder)`. Returns `0` steps when `< 1 s` total has elapsed so the
/// caller waits for a full simulated second while retaining the fractional remainder.
pub fn accumulate_physics_ticker_steps(
    raw_elapsed: std::time::Duration,
    subsec_remainder: std::time::Duration,
) -> (u64, std::time::Duration) {
    let (full_secs, next_remainder) =
        accumulate_physics_ticker_elapsed_secs(raw_elapsed, subsec_remainder);
    (full_secs.min(MAX_PHYSICS_BACKLOG_STEPS), next_remainder)
}

/// Computes effective TiDi autoscaler lateness (ms overrun past the 1,000 ms tick window) from
/// ticker cadence lateness and per-system step duration (`#1207`).
pub fn compute_physics_step_lateness_ms(
    cadence_lateness_ms: f64,
    step_ms: f64,
    ticker_active: bool,
) -> f64 {
    let step_overrun_ms = if ticker_active {
        (step_ms - crate::system_actor::TIDI_TARGET_WINDOW_MS).max(0.0)
    } else {
        0.0
    };
    cadence_lateness_ms.max(0.0).max(step_overrun_ms)
}

struct CatchUnwindBoxFuture<F>(std::pin::Pin<Box<F>>);

impl<F: std::future::Future> std::future::Future for CatchUnwindBoxFuture<F> {
    type Output = std::thread::Result<F::Output>;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let inner = &mut self.0;
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| inner.as_mut().poll(cx)))?
            .map(Ok)
    }
}

/// Runs `fut` inside `catch_unwind` across every poll so panics inside ticker futures are logged
/// and counted rather than killing the background ticker task (`#841`).
pub async fn catch_unwind_future<F: std::future::Future>(fut: F) -> Result<F::Output, String> {
    CatchUnwindBoxFuture(Box::pin(fut)).await.map_err(|payload| {
        payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "non-string panic payload".to_string())
    })
}

async fn step_single_system_physics_step(
    ctx: &ServerContext,
    sys_id: u32,
    handle: &crate::system_actor::SystemHandle,
) {
    step_single_system_physics_step_with_lateness(ctx, sys_id, handle, 0.0).await;
}

async fn step_single_system_physics_step_with_lateness(
    ctx: &ServerContext,
    sys_id: u32,
    handle: &crate::system_actor::SystemHandle,
    cadence_lateness_ms: f64,
) {
    let step_start = std::time::Instant::now();
    let step_res = Box::pin(catch_unwind_future(async {
        let step_output =
            match tokio::time::timeout(SYSTEM_STEP_ASK_TIMEOUT, handle.ask_step_tick_only(1.0)).await
            {
                Ok(Ok(output)) => output,
                Ok(Err(err)) => {
                    tracing::warn!(
                        solar_system_id = sys_id,
                        error = %err,
                        "SystemActor step_manual_tick_only returned error"
                    );
                    return;
                }
                Err(_) => {
                    tracing::warn!(
                        solar_system_id = sys_id,
                        timeout_ms = SYSTEM_STEP_ASK_TIMEOUT.as_millis() as u64,
                        "SystemActor step_manual_tick_only timed out; skipping stuck system step"
                    );
                    return;
                }
            };
        // Commit `StepOutput` (including `on_ball_destroyed_sync` wrecks/killmails/capsules)
        // outside `SYSTEM_STEP_ASK_TIMEOUT` so contested DB writes complete without discarding
        // actor-produced ball deaths.
        handle.apply_step_output(&step_output).await;
        let stepped_tick = step_output.tick;
        // Run synchronous NPC AI / deployables off the Tokio async worker pool under timeout so
        // heavy systems neither starve async RPC/actor tasks nor defeat `SYSTEM_STEP_ASK_TIMEOUT` (`#1208`).
        super::cluster_tick_downtime::step_system_ai_and_combat_bounded(
            ctx,
            handle,
            sys_id,
            SYSTEM_STEP_ASK_TIMEOUT,
        )
        .await;
        let ticker_active = ctx
            .dedicated_physics_ticker_active
            .load(std::sync::atomic::Ordering::Acquire);
        if ticker_active || cadence_lateness_ms > 0.0 {
            let step_ms = if ticker_active {
                step_start.elapsed().as_secs_f64() * 1_000.0
            } else {
                0.0
            };
            let total_lateness_ms =
                compute_physics_step_lateness_ms(cadence_lateness_ms, step_ms, ticker_active);
            crate::services::serverops_cluster::evaluate_system_tidi_autoscaler_window(
                ctx,
                sys_id,
                total_lateness_ms,
                None,
                ctx.now_unix() as f64,
                stepped_tick,
            );
        }
    }))
    .await;
    if let Err(panic_msg) = step_res {
        tracing::error!(
            solar_system_id = sys_id,
            panic = %panic_msg,
            "Per-system driver caught panic during physics step (#919)"
        );
    }
}

/// Steps 1 Hz Destiny physics and NPC AI across all active solar systems.
/// Runs on a dedicated wall-clock ticker in production so slow mining or
/// SQLite persistence in `tick_background_cluster` cannot delay warp completion.
/// Capped at [`MAX_PHYSICS_BACKLOG_STEPS`] (`3`) steps per wake (`#870`).
/// Hibernated empty systems perform zero per-tick work, and active systems are driven
/// concurrently under per-system supervision (`#919`, `#866`).
pub async fn step_active_systems_physics_tick(ctx: &ServerContext, elapsed_secs: u64) {
    step_active_systems_physics_tick_with_lateness(ctx, elapsed_secs, 0.0).await;
}

/// Variant of [`step_active_systems_physics_tick`] that feeds physics ticker cadence lateness
/// into per-system TiDi autoscalers (`#1081`).
pub async fn step_active_systems_physics_tick_with_lateness(
    ctx: &ServerContext,
    elapsed_secs: u64,
    cadence_lateness_ms: f64,
) {
    step_active_systems_physics_tick_inner(ctx, elapsed_secs, cadence_lateness_ms, None).await;
}

/// Variant of [`step_active_systems_physics_tick_with_lateness`] that bounds how long the caller
/// waits for slow/stalled systems so one wedged system cannot hold up healthy systems' 1 Hz cadence (`#1208`).
pub async fn step_active_systems_physics_tick_with_budget(
    ctx: &ServerContext,
    elapsed_secs: u64,
    cadence_lateness_ms: f64,
    wait_budget: std::time::Duration,
) {
    step_active_systems_physics_tick_inner(
        ctx,
        elapsed_secs,
        cadence_lateness_ms,
        Some(wait_budget),
    )
    .await;
}

const FILETIME_TICKS_PER_SEC: i64 = 10_000_000;

/// Reconciles multi-second physics ticker overruns (`raw_steps > MAX_PHYSICS_BACKLOG_STEPS`) by
/// shifting system sim-clock anchors backward by the skipped simulation time and emitting
/// `DoSimClockRebase` to online in-space pilots so client clocks do not run ahead of `Ballpark`
/// stamps (`#1169`, `#1149`).
fn reconcile_physics_overrun_sim_clock(
    ctx: &ServerContext,
    stepped_systems: &[(SolarSystemId, crate::system_actor::SystemHandle)],
    skipped_wall_secs: u64,
) {
    if skipped_wall_secs == 0 || stepped_systems.is_empty() {
        return;
    }
    let system_tidi: std::collections::HashMap<SolarSystemId, f64> = stepped_systems
        .iter()
        .map(|(sys_id, handle)| (*sys_id, handle.tidi_factor().clamp(0.10, 1.0)))
        .collect();

    let online_char_pairs: Vec<(i64, u64)> = ctx
        .db
        .online_sessions_snapshot()
        .into_iter()
        .filter_map(|(user_id, _)| {
            ctx.db
                .get_online_session(user_id)
                .and_then(|os| os.character_id.map(|char_id| (char_id, user_id)))
        })
        .collect();
    if online_char_pairs.is_empty() {
        return;
    }
    let mut online_chars_by_sys: std::collections::HashMap<SolarSystemId, Vec<i64>> =
        std::collections::HashMap::new();
    ctx.db.with_snapshot(|snap| {
        for (char_id, user_id) in online_char_pairs {
            if let Some(c) = snap.characters.get(&char_id) {
                if c.user_id == user_id
                    && system_tidi.contains_key(&c.solar_system_id)
                    && c.station_id.is_none()
                    && c.structure_id.is_none()
                {
                    online_chars_by_sys
                        .entry(c.solar_system_id)
                        .or_default()
                        .push(c.character_id);
                }
            }
        }
    });
    if online_chars_by_sys.is_empty() {
        return;
    }
    for chars in online_chars_by_sys.values_mut() {
        chars.sort_unstable();
        chars.dedup();
    }

    let now_wall_ft = ctx.now_machonet_wallclock_filetime_ticks();
    let mut rebases_to_emit: Vec<(i64, i64, i64)> = Vec::new();
    {
        let mut cn = ctx
            .systems
            .cluster_nodes
            .write()
            .unwrap_or_else(|e| e.into_inner());
        for (sys_id, chars) in online_chars_by_sys {
            let tidi = system_tidi.get(&sys_id).copied().unwrap_or(1.0);
            let (old_ft, new_ft, eff_factor) =
                if let Some(&(anchor_wall_ft, anchor_sim_ft, prev_factor)) =
                    cn.sim_clock_anchoring.get(&sys_id)
                {
                    let elapsed_wall_ft = now_wall_ft.saturating_sub(anchor_wall_ft).max(0);
                    let eff = prev_factor.clamp(0.10, 1.0);
                    let dilated_elapsed_ft = ((elapsed_wall_ft as f64) * eff).round() as i64;
                    let skipped_sim_ft =
                        ((skipped_wall_secs as f64) * (FILETIME_TICKS_PER_SEC as f64) * eff)
                            .round() as i64;
                    let old_ft = anchor_sim_ft.saturating_add(elapsed_wall_ft);
                    let new_ft = anchor_sim_ft
                        .saturating_add(dilated_elapsed_ft)
                        .saturating_sub(skipped_sim_ft)
                        .min(old_ft);
                    (old_ft, new_ft, eff)
                } else {
                    let skipped_sim_ft =
                        ((skipped_wall_secs as f64) * (FILETIME_TICKS_PER_SEC as f64) * tidi)
                            .round() as i64;
                    (now_wall_ft, now_wall_ft.saturating_sub(skipped_sim_ft), tidi)
                };
            if new_ft >= old_ft {
                continue;
            }
            cn.sim_clock_anchoring
                .insert(sys_id, (now_wall_ft, new_ft, eff_factor));
            cn.tidi_history_systems.insert(sys_id);
            let gen = cn.rebase_generation_by_system.entry(sys_id).or_insert(0);
            *gen = gen.saturating_add(1);
            let gen_val = *gen;
            let prev_act = cn
                .last_sim_activation_ft_by_system
                .get(&sys_id)
                .copied()
                .unwrap_or(0);
            cn.last_sim_activation_ft_by_system
                .insert(sys_id, new_ft.max(prev_act));
            for char_id in chars {
                cn.char_rebased_system_gen.insert(char_id, (sys_id, gen_val));
                rebases_to_emit.push((char_id, old_ft, new_ft));
            }
        }
    }

    for (char_id, old_ft, new_ft) in rebases_to_emit {
        ctx.emit_typed_with_id_type(
            NotificationTarget::Character(char_id),
            "solarsystemid2",
            crate::router::notify_registry::DoSimClockRebase {
                times: (
                    eve_db::clock::SimFileTime::from_ticks(old_ft),
                    eve_db::clock::SimFileTime::from_ticks(new_ft),
                ),
            },
        );
    }
}

async fn step_active_systems_physics_tick_inner(
    ctx: &ServerContext,
    elapsed_secs: u64,
    cadence_lateness_ms: f64,
    wait_budget: Option<std::time::Duration>,
) {
    if elapsed_secs == 0 {
        return;
    }
    let now_unix = ctx.now_unix();
    let mult = ctx.time_acceleration_multiplier();
    let raw_steps = elapsed_secs.saturating_mul(mult);
    let steps = raw_steps.clamp(1, MAX_PHYSICS_BACKLOG_STEPS);
    let skipped_steps = raw_steps.saturating_sub(MAX_PHYSICS_BACKLOG_STEPS);
    let active_handles = ctx.systems.active_system_handles();
    if active_handles.is_empty() {
        return;
    }
    let chars_in_system: std::collections::HashSet<u32> = ctx.db.with_snapshot(|snap| {
        snap.characters
            .values()
            .map(|c| c.solar_system_id)
            .collect()
    });
    let mut active_to_step = Vec::with_capacity(active_handles.len());
    for (sys_id, handle) in active_handles {
        if handle.is_hibernated() && !chars_in_system.contains(&sys_id) {
            handle.record_idle_tick();
            continue;
        }
        active_to_step.push((sys_id, handle));
    }
    if active_to_step.is_empty() {
        return;
    }
    let stepped_systems = active_to_step.clone();
    if active_to_step.len() <= 1 && wait_budget.is_none() {
        for (sys_id, handle) in active_to_step {
            let Some(_step_guard) = ctx.systems.try_begin_physics_step(sys_id) else {
                continue;
            };
            for step_idx in 0..steps {
                if step_idx == 0 && handle.take_auto_stepped_at(now_unix) {
                    continue;
                }
                let step_lateness_ms = if step_idx == 0 {
                    cadence_lateness_ms
                } else {
                    0.0
                };
                step_single_system_physics_step_with_lateness(
                    ctx,
                    sys_id,
                    &handle,
                    step_lateness_ms,
                )
                .await;
            }
        }
    } else {
        let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let mut launched = 0usize;
        for (sys_id, handle) in active_to_step {
            let Some(step_guard) = ctx.systems.try_begin_physics_step(sys_id) else {
                continue;
            };
            let ctx_cloned = ctx.clone();
            let tx = done_tx.clone();
            launched += 1;
            tokio::spawn(async move {
                let _step_guard = step_guard;
                for step_idx in 0..steps {
                    if step_idx == 0 && handle.take_auto_stepped_at(now_unix) {
                        continue;
                    }
                    let step_lateness_ms = if step_idx == 0 {
                        cadence_lateness_ms
                    } else {
                        0.0
                    };
                    step_single_system_physics_step_with_lateness(
                        &ctx_cloned,
                        sys_id,
                        &handle,
                        step_lateness_ms,
                    )
                    .await;
                }
                let _ = tx.send(());
            });
        }
        drop(done_tx);
        if launched > 0 {
            let wait_all = async {
                let mut remaining = launched;
                while remaining > 0 {
                    if done_rx.recv().await.is_none() {
                        break;
                    }
                    remaining -= 1;
                }
            };
            if let Some(budget) = wait_budget {
                if tokio::time::timeout(budget, wait_all).await.is_err() {
                    tracing::debug!(
                        budget_ms = budget.as_millis() as u64,
                        "Physics tick wait budget reached; slow systems continue in background (#1208)"
                    );
                }
            } else {
                wait_all.await;
            }
        }
    }
    if skipped_steps > 0 {
        let skipped_wall_secs = skipped_steps / mult.max(1);
        reconcile_physics_overrun_sim_clock(ctx, &stepped_systems, skipped_wall_secs);
    }
}

#[cfg(test)] #[path = "cluster_lifecycle_tests.rs"] mod cluster_lifecycle_tests;
#[cfg(test)] #[path = "cluster_tick_unit_tests.rs"] mod cluster_tick_unit_tests;
#[cfg(test)] #[path = "cluster_tick_deep_extra_unit_tests.rs"] mod cluster_tick_deep_extra_unit_tests;

