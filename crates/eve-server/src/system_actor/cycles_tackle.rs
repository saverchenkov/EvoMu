//! Module cycle addition and tackle/bubble reconciliation for `system_actor`.

#![forbid(unsafe_code)]

#[path = "cycles_runtime_ops.rs"]
pub(crate) mod cycles_runtime_ops;

use super::*;
use eve_destiny::{BallId, Ballpark, CombatState, DamageVector, MovementMode};
use glam::DVec3;
use std::collections::HashMap;
use std::sync::Arc;

/// Returns true when `target_id` is a Sleeper or Drifter NPC immune to capacitor warfare (`#369`).
#[inline]
pub(crate) fn is_sleeper_or_drifter_capacitor_immune(
    ballpark: &Ballpark,
    target_id: BallId,
    sde_opt: &Option<Arc<eve_sde::SdeRegistry>>,
) -> bool {
    let Some(b) = ballpark.balls.get(&target_id) else {
        return false;
    };
    if matches!(b.type_id, 30185..=30500 | 37472) {
        return true;
    }
    sde_opt
        .as_deref()
        .and_then(|sde| sde.types.get(&b.type_id))
        .is_some_and(|t| {
            matches!(
                t.group_id,
                959 | 960 | 961 | 982..=987 | 1306 | 1307 | 1529 | 4036
            )
        })
}

fn parse_minion_cycle_ids(prefix: &str, effect_name: &str) -> Option<(BallId, i64)> {
    let rest = effect_name.strip_prefix(prefix)?;
    let (parent_s, item_s) = rest.split_once(':')?;
    Some((parent_s.parse().ok()?, item_s.parse().ok()?))
}

pub(crate) fn parse_siren_tackle_ids(effect_name: &str) -> Option<(BallId, i64)> {
    parse_minion_cycle_ids("siren_tackle:", effect_name)
}

pub(crate) fn parse_drone_web_ids(effect_name: &str) -> Option<(BallId, i64)> {
    parse_minion_cycle_ids("drone_web:", effect_name)
}

pub(crate) fn parse_minion_cycle_parent(effect_name: &str) -> Option<BallId> {
    parse_siren_tackle_ids(effect_name)
        .or_else(|| parse_drone_web_ids(effect_name))
        .map(|(parent_id, _)| parent_id)
}

pub(crate) fn active_tackle_and_core_deltas(
    ball_id: BallId,
    cs: &CombatState,
    active_module_cycles: &[ActiveModuleCycle],
) -> (i32, i32) {
    let mod_scram: i32 = active_module_cycles
        .iter()
        .filter(|c| c.target_id == Some(ball_id))
        .map(|c| c.warp_scramble_points)
        .sum::<i32>()
        + active_module_cycles
            .iter()
            .filter(|c| c.ship_id == ball_id && (c.immobilize_self || c.self_disallow_assistance))
            .map(|_| 100)
            .sum::<i32>();
    let mod_core: i32 = active_module_cycles
        .iter()
        .filter(|c| c.ship_id == ball_id)
        .map(|c| c.warp_core_stab_bonus)
        .sum();
    let lance_scram = if cs.lance_disrupted_remaining_s > 0.0 && !cs.blocks_area_effect() {
        100
    } else {
        0
    };
    (mod_scram + lance_scram, mod_core)
}

pub(crate) fn snapshot_active_tackle_totals(
    ballpark: &Ballpark,
    active_module_cycles: &[ActiveModuleCycle],
    last_active_totals: &mut HashMap<BallId, (Option<i32>, Option<i32>)>,
) {
    for (&bid, cs) in &ballpark.combat_states {
        let (scram_d, core_d) = active_tackle_and_core_deltas(bid, cs, active_module_cycles);
        if scram_d != 0 || core_d != 0 {
            let entry = last_active_totals.entry(bid).or_insert((None, None));
            if scram_d != 0 {
                entry.0 = Some(cs.warp_scramble_strength);
            }
            if core_d != 0 {
                entry.1 = Some(cs.warp_core_strength);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_ball_with_combat_in_actor_collecting(
    solar_system_id: SolarSystemId, ballpark: &mut Ballpark,
    active_module_cycles: &mut Vec<ActiveModuleCycle>,
    base_scramble_strengths: &mut HashMap<BallId, i32>,
    base_core_strengths: &mut HashMap<BallId, i32>,
    baseline_provenance: &mut HashMap<BallId, super::CombatBaselineProvenance>,
    sde_opt: &Option<Arc<eve_sde::SdeRegistry>>,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    deactivation_hook: Option<&ModuleDeactivationHook>,
    ball: Ball,
    combat_state: CombatState,
    slim_meta_opt: Option<SlimItemMeta>,
    post_unlock: &mut super::post_unlock::PostUnlockOps,
) -> u64 {
    let ball_id = ball.id;
    let had_prev_cs = ballpark.combat_states.contains_key(&ball_id);
    let existing_meta = ballpark.ball_slim_meta.get(&ball_id).cloned();
    if ballpark.balls.contains_key(&ball_id) {
        let _ = ballpark.remove_ball(ball_id);
    }
    super::activation_ops::init_provenance_for_spawn_combat_state(
        baseline_provenance,
        ball_id,
        &combat_state,
    );
    if let Some(meta) = slim_meta_opt.or(existing_meta) {
        ballpark.set_ball_slim_meta(ball_id, meta);
    } else {
        ensure_default_slim_meta(ballpark, &ball, sde_opt);
    }
    let (scram_delta, core_delta) = if had_prev_cs {
        active_tackle_and_core_deltas(ball_id, &combat_state, active_module_cycles)
    } else {
        (0, 0)
    };
    base_scramble_strengths.insert(ball_id, (combat_state.warp_scramble_strength - scram_delta).max(0));
    base_core_strengths.insert(ball_id, combat_state.warp_core_strength - core_delta);
    let mut cs = combat_state;
    // If a caller mutated HP/cap/sig stats after `build_ship_combat_state` / `build_type_combat_state`
    // (before spawning with no active runtime multipliers), align baselines to those values (`#584`).
    if cs.env_max_shield_multiplier.is_none()
        && cs.base_max_shield_hp.is_some_and(|b| (cs.max_shield_hp - b).abs() > 1e-6)
    {
        cs.base_max_shield_hp = Some(cs.max_shield_hp);
    }
    if cs.env_max_armor_multiplier.is_none()
        && cs.base_max_armor_hp.is_some_and(|b| (cs.max_armor_hp - b).abs() > 1e-6)
    {
        cs.base_max_armor_hp = Some(cs.max_armor_hp);
    }
    if cs.base_max_structure_hp.is_some_and(|b| (cs.max_structure_hp - b).abs() > 1e-6) {
        cs.base_max_structure_hp = Some(cs.max_structure_hp);
    }
    if cs.env_max_cap_multiplier.is_none()
        && cs.base_max_capacitor.is_some_and(|b| (cs.max_capacitor - b).abs() > 1e-6)
    {
        cs.base_max_capacitor = Some(cs.max_capacitor);
    }
    if cs.cloud_cap_recharge_multiplier.is_none()
        && cs
            .base_capacitor_recharge_time_ms
            .is_some_and(|b| (cs.capacitor_recharge_time_ms - b).abs() > 1e-6)
    {
        cs.base_capacitor_recharge_time_ms = Some(cs.capacitor_recharge_time_ms);
    }
    if cs.base_signature_radius.is_none() {
        let base = if cs.signature_radius > 0.0 {
            cs.signature_radius
        } else {
            sde_opt
                .as_ref()
                .and_then(|s| s.types.get(&ball.type_id)?.default_attributes.get(&552).copied())
                .unwrap_or(ball.radius.max(35.0))
        };
        cs.base_signature_radius = Some(base);
    } else if cs.signature_radius > 0.0
        && (cs.module_sig_multiplier - 1.0).abs() <= 1e-6
        && cs.mjfg_sig_multiplier.is_none()
        && cs.tp_sig_multiplier.is_none()
        && cs.external_sig_multiplier.is_none()
        && cs.cloud_sig_multiplier.is_none()
        && cs.env_sig_multiplier.is_none()
        && cs
            .base_signature_radius
            .is_some_and(|b| (cs.signature_radius - b).abs() > 1e-6)
    {
        cs.base_signature_radius = Some(cs.signature_radius);
    }
    cs.capture_missing_baselines(&ball);
    if sde_opt
        .as_ref()
        .and_then(|s| s.types.get(&ball.type_id)?.default_attributes.get(&1538).copied())
        .unwrap_or(0.0)
        >= 1.0
    {
        cs.is_interdiction_nullified = true;
    }
    let mut ball = ball;
    if !cs.module_immobilized
        && cs.external_velocity_multiplier.is_none()
        && cs.cloud_velocity_multiplier.is_none()
        && cs.cloak_velocity_multiplier.is_none()
        && (cs.prop_velocity_multiplier - 1.0).abs() <= 1e-9
        && (cs.hic_velocity_multiplier - 1.0).abs() <= 1e-9
        && (cs.web_velocity_multiplier - 1.0).abs() <= 1e-9
    {
        if let Some(base_v) = cs.base_max_velocity.filter(|&v| v > 0.0) {
            ball.max_velocity = base_v;
        }
    }
    if matches!(ball.mode, MovementMode::Rigid) {
        ball.velocity = DVec3::ZERO;
        ball.max_velocity = 0.0;
        ball.speed_fraction = 0.0;
        let meta = ballpark
            .ball_slim_meta
            .get(&ball_id)
            .cloned()
            .unwrap_or_default();
        ballpark.add_static_ball_with_meta(ball.clone(), meta);
        ballpark.combat_states.insert(ball_id, cs);
        ballpark
            .pending_events
            .push(eve_destiny::DestinyEvent::AddBall { ball: ball.clone() });
        ballpark.queue_event_for_all_grid_observers(
            Some(ball_id),
            &eve_destiny::DestinyEvent::AddBalls2 { balls: vec![ball] },
        );
    } else {
        if super::should_pin_stationary_ball(&ball, ballpark.ball_slim_meta.get(&ball_id)) {
            ballpark.mark_ball_non_free(ball_id, false);
        }
        ballpark.combat_states.insert(ball_id, cs);
        ballpark.add_ball(ball);
    }
    if !active_module_cycles.is_empty() {
        reconcile_tackle_and_bubbles_collecting(
            solar_system_id, ballpark,
            active_module_cycles,
            base_scramble_strengths,
            base_core_strengths,
            db_opt,
            deactivation_hook,
            post_unlock,
        );
    }
    ballpark.current_tick
}

fn realign_scaled_field(
    scaled: f64,
    base: &mut Option<f64>,
    mult: f64,
    has_mult: bool,
    floor: f64,
    recompute_floor: f64,
    zero_stays_zero: bool,
    in_place_mutation: bool,
    prev: Option<(f64, Option<f64>, f64)>,
) {
    let Some(cur_base) = *base else {
        return;
    };
    let expected_cur =
        super::activation_ops::scaled_combat_floor(cur_base, mult, recompute_floor, zero_stays_zero);
    let target = (scaled / mult.max(1e-6)).max(floor);
    match prev {
        None => {
            if !has_mult && (scaled - expected_cur).abs() > 1e-6 && (scaled - cur_base).abs() > 1e-6
            {
                *base = Some(scaled.max(floor));
            }
        }
        Some((prev_scaled, prev_base, prev_mult)) => {
            let base_unchanged = prev_base.is_some_and(|pb| (pb - cur_base).abs() <= 1e-6);
            let prev_had_mult = (prev_mult - 1.0).abs() > 1e-9;
            if !base_unchanged {
                // Full-struct `SetCombatState` callers commonly reuse an older snapshot after
                // mutating scaled fields without re-syncing `base_*`. In-place `ModifyCombatState`
                // closures mutate `prev_cs` directly, so a changed `base_*` is always intentional.
                if !in_place_mutation
                    && !has_mult
                    && !prev_had_mult
                    && (scaled - expected_cur).abs() > 1e-6
                    && (scaled - cur_base).abs() > 1e-6
                {
                    *base = Some(scaled.max(floor));
                }
                return;
            }
            if (scaled - prev_scaled).abs() > 1e-6 {
                if (scaled - expected_cur).abs() > 1e-6 && (cur_base - target).abs() > 1e-6 {
                    *base = Some(target);
                }
            } else if !has_mult
                && !prev_had_mult
                && (scaled - expected_cur).abs() > 1e-6
                && (scaled - cur_base).abs() > 1e-6
            {
                *base = Some(scaled.max(floor));
            }
        }
    }
}

fn sig_mult_total(cs: &CombatState) -> (bool, f64) {
    let has_sig_mults = (cs.module_sig_multiplier - 1.0).abs() > 1e-6
        || cs.mjfg_sig_multiplier.is_some()
        || cs.tp_sig_multiplier.is_some()
        || cs.external_sig_multiplier.is_some()
        || cs.cloud_sig_multiplier.is_some()
        || cs.env_sig_multiplier.is_some();
    let mult = (cs.module_sig_multiplier
        * cs.mjfg_sig_multiplier.unwrap_or(1.0)
        * cs.tp_sig_multiplier.unwrap_or(1.0)
        * cs.external_sig_multiplier.unwrap_or(1.0)
        * cs.cloud_sig_multiplier.unwrap_or(1.0)
        * cs.env_sig_multiplier.unwrap_or(1.0))
    .max(1e-6);
    (has_sig_mults, mult)
}

/// Realigns `cs.base_*` when a new unmultiplied state supplies `scaled != base_*`, or when an
/// update mutates a scaled field directly with `base_*` untouched and no pending recompute (`#584`, `RT-44`).
pub(in crate::system_actor) fn realign_scaled_combat_baselines(
    prev_opt: Option<&CombatState>,
    cs: &mut CombatState,
    recompute_attrs: bool,
    in_place_mutation: bool,
) {
    if prev_opt.is_some() && recompute_attrs {
        return;
    }
    let shield_m = cs.env_max_shield_multiplier.unwrap_or(1.0);
    realign_scaled_field(
        cs.max_shield_hp,
        &mut cs.base_max_shield_hp,
        shield_m,
        cs.env_max_shield_multiplier.is_some(),
        0.0,
        0.0,
        true,
        in_place_mutation,
        prev_opt.map(|p| {
            (
                p.max_shield_hp,
                p.base_max_shield_hp,
                p.env_max_shield_multiplier.unwrap_or(1.0),
            )
        }),
    );
    let armor_m = cs.env_max_armor_multiplier.unwrap_or(1.0);
    realign_scaled_field(
        cs.max_armor_hp,
        &mut cs.base_max_armor_hp,
        armor_m,
        cs.env_max_armor_multiplier.is_some(),
        0.0,
        0.0,
        true,
        in_place_mutation,
        prev_opt.map(|p| {
            (
                p.max_armor_hp,
                p.base_max_armor_hp,
                p.env_max_armor_multiplier.unwrap_or(1.0),
            )
        }),
    );
    realign_scaled_field(
        cs.max_structure_hp,
        &mut cs.base_max_structure_hp,
        1.0,
        false,
        0.0,
        0.0,
        true,
        in_place_mutation,
        prev_opt.map(|p| (p.max_structure_hp, p.base_max_structure_hp, 1.0)),
    );
    let cap_m = cs.env_max_cap_multiplier.unwrap_or(1.0);
    realign_scaled_field(
        cs.max_capacitor,
        &mut cs.base_max_capacitor,
        cap_m,
        cs.env_max_cap_multiplier.is_some(),
        0.0,
        0.0,
        true,
        in_place_mutation,
        prev_opt.map(|p| {
            (
                p.max_capacitor,
                p.base_max_capacitor,
                p.env_max_cap_multiplier.unwrap_or(1.0),
            )
        }),
    );
    let cap_rech_m = cs.cloud_cap_recharge_multiplier.unwrap_or(1.0);
    realign_scaled_field(
        cs.capacitor_recharge_time_ms,
        &mut cs.base_capacitor_recharge_time_ms,
        cap_rech_m,
        cs.cloud_cap_recharge_multiplier.is_some(),
        0.0,
        1_000.0,
        true,
        in_place_mutation,
        prev_opt.map(|p| {
            (
                p.capacitor_recharge_time_ms,
                p.base_capacitor_recharge_time_ms,
                p.cloud_cap_recharge_multiplier.unwrap_or(1.0),
            )
        }),
    );
    let (has_sig_mults, sig_m) = sig_mult_total(cs);
    realign_scaled_field(
        cs.signature_radius,
        &mut cs.base_signature_radius,
        sig_m,
        has_sig_mults,
        1.0,
        1.0,
        false,
        in_place_mutation,
        prev_opt.map(|p| (p.signature_radius, p.base_signature_radius, sig_mult_total(p).1)),
    );
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn set_combat_state_in_actor_collecting(
    solar_system_id: SolarSystemId, ballpark: &mut Ballpark,
    active_module_cycles: &mut Vec<ActiveModuleCycle>,
    base_scramble_strengths: &mut HashMap<BallId, i32>,
    base_core_strengths: &mut HashMap<BallId, i32>,
    last_active_totals: &mut HashMap<BallId, (Option<i32>, Option<i32>)>,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    deactivation_hook: Option<&ModuleDeactivationHook>,
    ball_id: BallId,
    combat_state: CombatState,
    post_unlock: &mut super::post_unlock::PostUnlockOps,
) {
    set_combat_state_with_mode_in_actor_collecting(
        solar_system_id,
        ballpark,
        active_module_cycles,
        base_scramble_strengths,
        base_core_strengths,
        last_active_totals,
        db_opt,
        deactivation_hook,
        ball_id,
        combat_state,
        false,
        post_unlock,
    );
}

#[allow(clippy::too_many_arguments)]
pub(in crate::system_actor) fn set_combat_state_with_mode_in_actor_collecting(
    solar_system_id: SolarSystemId, ballpark: &mut Ballpark,
    active_module_cycles: &mut Vec<ActiveModuleCycle>,
    base_scramble_strengths: &mut HashMap<BallId, i32>,
    base_core_strengths: &mut HashMap<BallId, i32>,
    last_active_totals: &mut HashMap<BallId, (Option<i32>, Option<i32>)>,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    deactivation_hook: Option<&ModuleDeactivationHook>,
    ball_id: BallId,
    combat_state: CombatState,
    in_place_mutation: bool,
    post_unlock: &mut super::post_unlock::PostUnlockOps,
) {
    let (scram_delta, core_delta) =
        active_tackle_and_core_deltas(ball_id, &combat_state, active_module_cycles);
    match ballpark.combat_states.get(&ball_id) {
        None => {
            base_scramble_strengths
                .insert(ball_id, (combat_state.warp_scramble_strength - scram_delta).max(0));
            base_core_strengths.insert(ball_id, combat_state.warp_core_strength - core_delta);
        }
        Some(prev_cs) => {
            if combat_state.warp_scramble_strength != prev_cs.warp_scramble_strength {
                let stale_scram = scram_delta == 0
                    && last_active_totals
                        .get(&ball_id)
                        .and_then(|t| t.0)
                        == Some(combat_state.warp_scramble_strength);
                if !stale_scram {
                    base_scramble_strengths.insert(
                        ball_id,
                        (combat_state.warp_scramble_strength - scram_delta).max(0),
                    );
                }
                if let Some(entry) = last_active_totals.get_mut(&ball_id) {
                    entry.0 = None;
                }
            }
            if combat_state.warp_core_strength != prev_cs.warp_core_strength {
                let stale_core = core_delta == 0
                    && last_active_totals
                        .get(&ball_id)
                        .and_then(|t| t.1)
                        == Some(combat_state.warp_core_strength);
                if !stale_core {
                    base_core_strengths
                        .insert(ball_id, combat_state.warp_core_strength - core_delta);
                }
                if let Some(entry) = last_active_totals.get_mut(&ball_id) {
                    entry.1 = None;
                }
            }
        }
    }
    let mut cs = combat_state;
    let prev_opt = ballpark.combat_states.get(&ball_id);
    realign_scaled_combat_baselines(prev_opt, &mut cs, false, in_place_mutation);
    if let Some(ball) = ballpark.balls.get(&ball_id) {
        cs.capture_missing_baselines(ball);
    }
    let hp_changed_or_damaged = prev_opt.is_some_and(|p| {
        (p.shield_hp - cs.shield_hp).abs() > 1e-6
            || (p.armor_hp - cs.armor_hp).abs() > 1e-6
            || (p.structure_hp - cs.structure_hp).abs() > 1e-6
            || (p.capacitor - cs.capacitor).abs() > 1e-6
    }) || (cs.max_shield_hp > 0.0 && cs.shield_hp < cs.max_shield_hp - 1e-6)
        || (cs.max_armor_hp > 0.0 && cs.armor_hp < cs.max_armor_hp - 1e-6)
        || (cs.max_structure_hp > 0.0 && cs.structure_hp < cs.max_structure_hp - 1e-6)
        || (cs.max_capacitor > 0.0 && cs.capacitor < cs.max_capacitor - 1e-6);
    if hp_changed_or_damaged && ballpark.balls.contains_key(&ball_id) && db_opt.is_some() {
        post_unlock.push_ship_combat_hp(super::post_unlock::CombatHpDbUpdate {
            ball_id,
            combat_state: cs.clone(),
            expected_system: Some(solar_system_id),
            require_persisted_entity: false,
        });
    }
    ballpark.combat_states.insert(ball_id, cs);
    ballpark.recompute_ball_attributes(ball_id);
    reconcile_tackle_and_bubbles_collecting(
        solar_system_id, ballpark,
        active_module_cycles,
        base_scramble_strengths,
        base_core_strengths,
        db_opt,
        deactivation_hook,
        post_unlock,
    );
    snapshot_active_tackle_totals(ballpark, active_module_cycles, last_active_totals);
}

pub(crate) fn reconcile_tackle_and_bubbles_collecting(
    solar_system_id: SolarSystemId, ballpark: &mut Ballpark,
    active_module_cycles: &mut Vec<ActiveModuleCycle>,
    base_scramble_strengths: &HashMap<BallId, i32>,
    base_core_strengths: &HashMap<BallId, i32>,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    deactivation_hook: Option<&ModuleDeactivationHook>,
    post_unlock: &mut super::post_unlock::PostUnlockOps,
) {
    let mut aborted_cycles = Vec::new();

    // 0. Prune synthetic Support Fighter Siren tackle and drone stasis web cycles when the
    //    minion ball, parent ship, or target ball leaves space, and deactivate targeted
    //    cycles whose balls have drifted beyond `max_effective_range_m`.
    for idx in (0..active_module_cycles.len()).rev() {
        let minion_parent = parse_minion_cycle_parent(&active_module_cycles[idx].effect_name);
        let minion_missing = minion_parent.is_some_and(|parent_ship_id| {
            !ballpark.balls.contains_key(&active_module_cycles[idx].ship_id)
                || !ballpark.balls.contains_key(&parent_ship_id)
                || !active_module_cycles[idx]
                    .target_id
                    .is_some_and(|tid| ballpark.balls.contains_key(&tid))
        });
        if minion_missing {
            active_module_cycles.remove(idx);
            continue;
        }
        let out_of_range = matches!(
            (
                active_module_cycles[idx]
                    .target_id
                    .and_then(|tid| ballpark.balls.get(&tid)),
                ballpark.balls.get(&active_module_cycles[idx].ship_id),
                active_module_cycles[idx].max_effective_range_m,
            ),
            // Why: EVE module ranges are surface-to-surface; using center-to-center distance breaks large hulls like Titans (#1247).
            (Some(tb), Some(sb), Some(max_r)) if sb.surface_distance(tb) > max_r
        );
        if out_of_range {
            let shut_down = active_module_cycles.remove(idx);
            cycles::cleanup_removed_module_cycle_collecting(ballpark, &shut_down, db_opt, post_unlock);
            if minion_parent.is_none() {
                aborted_cycles.push(shut_down);
            }
        }
    }

    // 1. Collect all target balls currently subjected to MWD/MJD suppression (Warp Scrambler / Scripted HIC WDFG / Zero-Point Mass Entangler)
    let mut mwd_disabled_targets: Vec<BallId> = Vec::new();
    for cycle in active_module_cycles.iter() {
        if cycle.disables_target_mwd_mjd {
            if let Some(tid) = cycle.target_id {
                if !mwd_disabled_targets.contains(&tid) {
                    mwd_disabled_targets.push(tid);
                }
            }
        }
        if cycle.self_disable_mwd_mjd && !mwd_disabled_targets.contains(&cycle.ship_id) {
            mwd_disabled_targets.push(cycle.ship_id);
        }
    }

    // 2. Sync HIC unscripted warp disruption bubbles to the HIC ship's current position
    for cycle in active_module_cycles.iter() {
        if let Some(radius) = cycle.hic_bubble_radius_m {
            if let Some(ship_ball) = ballpark.balls.get(&cycle.ship_id) {
                ballpark.add_warp_bubble(cycle.module_id, ship_ball.position, radius);
            }
        }
    }

    // 3. Recompute warp_scramble_strength, warp_core_strength, is_mwd_mjd_disabled, disallow_assistance, and is_interdiction_nullified for all balls
    let ball_ids: Vec<BallId> = ballpark.combat_states.keys().copied().collect();
    for ball_id in ball_ids {
        let base_scram = base_scramble_strengths.get(&ball_id).copied().unwrap_or(0);
        let base_core = base_core_strengths.get(&ball_id).copied().unwrap_or(1);

        let mod_scram: i32 = active_module_cycles
            .iter()
            .filter(|c| c.target_id == Some(ball_id))
            .map(|c| c.warp_scramble_points)
            .sum::<i32>()
            + active_module_cycles
                .iter()
                .filter(|c| c.ship_id == ball_id && (c.immobilize_self || c.self_disallow_assistance))
                .map(|_| 100)
                .sum::<i32>();
        let mod_core: i32 = active_module_cycles
            .iter()
            .filter(|c| c.ship_id == ball_id)
            .map(|c| c.warp_core_stab_bonus)
            .sum();
        let mwd_disabled = active_module_cycles
            .iter()
            .any(|c| {
                (c.target_id == Some(ball_id) && c.disables_target_mwd_mjd)
                    || (c.ship_id == ball_id && c.self_disable_mwd_mjd)
            });
        let disallow_assist = active_module_cycles.iter().any(|c| {
            c.ship_id == ball_id && (c.hic_bubble_radius_m.is_some() || c.self_disallow_assistance)
        });
        let ewar_immune = active_module_cycles
            .iter()
            .any(|c| c.ship_id == ball_id && c.self_ewar_immune);
        let nullified_by_mod = active_module_cycles
            .iter()
            .any(|c| c.ship_id == ball_id && c.grants_interdiction_nullification);
        let nullified_by_hull = ballpark
            .ball_slim_meta
            .get(&ball_id)
            .is_some_and(|m| m.group_id == 31);

        if let Some(cs) = ballpark.combat_states.get_mut(&ball_id) {
            let lance_scram = if cs.lance_disrupted_remaining_s > 0.0 && !cs.blocks_area_effect() { 100 } else { 0 };
            cs.warp_scramble_strength = base_scram + mod_scram + lance_scram;
            cs.warp_core_strength = base_core + mod_core;
            cs.is_mwd_mjd_disabled = mwd_disabled;
            cs.disallow_assistance = disallow_assist;
            if nullified_by_mod || nullified_by_hull {
                cs.is_interdiction_nullified = true;
            }
        }
        if ewar_immune {
            ballpark.clear_ecm_jam(ball_id);
        }
    }

    // 4. Immediately shut down any active MWD or MJD cycle on MWD/MJD-disabled targets (Warp Scrambler / Scripted HIC WDFG / ESS field)
    for idx in (0..active_module_cycles.len()).rev() {
        let ship_id = active_module_cycles[idx].ship_id;
        let mjd_or_mwd_disabled = mwd_disabled_targets.contains(&ship_id)
            || ballpark
                .combat_states
                .get(&ship_id)
                .is_some_and(|cs| cs.is_mwd_mjd_disabled);
        let stop_mwd_or_mjd = (active_module_cycles[idx].is_mwd_or_mjd
            || active_module_cycles[idx].mjd_jump_distance_m.is_some())
            && mjd_or_mwd_disabled;
        if stop_mwd_or_mjd {
            let shut_down = active_module_cycles.remove(idx);
            cycles::cleanup_removed_module_cycle_collecting(ballpark, &shut_down, db_opt, post_unlock);
            aborted_cycles.push(shut_down);
        }
    }
    for shut_down in &aborted_cycles {
        cycles::emit_cycle_deactivation_collecting(
            solar_system_id,
            shut_down,
            ballpark,
            deactivation_hook.is_some(),
            post_unlock,
        );
    }
    let warp_stop_ids: Vec<BallId> = ballpark
        .balls
        .iter()
        .filter(|(&id, b)| {
            if !matches!(
                b.mode,
                MovementMode::Warp {
                    phase: eve_destiny::WarpPhase::Aligning,
                    ..
                }
            ) {
                return false;
            }
            ballpark.is_ball_scrambled(id)
        })
        .map(|(&id, _)| id)
        .collect();
    for id in warp_stop_ids {
        if let Some(ball) = ballpark.balls.get_mut(&id) {
            ball.velocity = DVec3::ZERO;
        }
        let _ = ballpark.set_mode(id, MovementMode::Stop);
    }

    // 5. Declaratively recompute ship velocity, mass, signature radius, and resistances from
    //    immutable baselines and active module / EWAR / wubble modifiers (`#584`, `#438`).
    let wubble_mults =
        super::tactical_ballpark_helpers::active_wubble_multipliers_for_ballpark(ballpark);
    let mut dirty_ships: std::collections::BTreeSet<BallId> = ballpark
        .combat_states
        .iter()
        .filter(|(_, cs)| {
            cs.module_immobilized
                || (cs.prop_velocity_multiplier - 1.0).abs() > 1e-9
                || (cs.hic_velocity_multiplier - 1.0).abs() > 1e-9
                || (cs.web_velocity_multiplier - 1.0).abs() > 1e-9
                || (cs.module_mass_multiplier - 1.0).abs() > 1e-9
                || cs.module_mass_addition.abs() > 1e-9
                || (cs.module_sig_multiplier - 1.0).abs() > 1e-9
                || cs.adc_active
                || cs.ehe_hull_resists.is_some()
        })
        .map(|(&bid, _)| bid)
        .collect();
    for &tid in wubble_mults.keys() {
        dirty_ships.insert(tid);
    }
    for c in active_module_cycles.iter() {
        if c.immobilize_self
            || c.hic_velocity_multiplier.is_some()
            || c.speed_boost_factor.abs() > 1e-9
            || c.self_mass_multiplier.is_some()
            || c.hic_mass_addition.is_some()
            || c.hic_sig_multiplier.is_some()
            || c.is_adc
            || c.ehe_hull_resists.is_some()
            || c.is_rah
        {
            dirty_ships.insert(c.ship_id);
        }
        if c.target_velocity_multiplier.is_some() {
            if let Some(tid) = c.target_id {
                dirty_ships.insert(tid);
            }
        }
    }
    for sid in dirty_ships {
        reconcile_velocity_for_ship(ballpark, sid, active_module_cycles, &wubble_mults);
    }
}

/// Declaratively recomputes and applies all active module/EWAR modifiers (`max_velocity`, `mass`,
/// `signature_radius`, `adc_active`, `ehe_hull_resists`, etc.) on `ship_id` from its immutable
/// baselines (`#584`, `#438`).
pub(crate) fn reconcile_velocity_for_ship(
    ballpark: &mut Ballpark,
    ship_id: BallId,
    active_module_cycles: &[ActiveModuleCycle],
    wubble_mults: &HashMap<BallId, f64>,
) {
    if !ballpark.balls.contains_key(&ship_id) {
        return;
    }

    let mut immobilized = false;
    let mut prop_mult = 1.0_f64;
    let mut hic_mult = 1.0_f64;
    let mut cloak_mult: Option<f64> = None;
    let mut mass_mult = 1.0_f64;
    let mut mass_add = 0.0_f64;
    let mut sig_mult = 1.0_f64;
    let mut adc_active = false;
    let mut ehe_resists = None;

    for c in active_module_cycles {
        if c.ship_id != ship_id {
            continue;
        }
        if c.immobilize_self {
            immobilized = true;
        }
        if let Some(hm) = c.hic_velocity_multiplier {
            hic_mult *= hm.max(0.0);
        }
        if c.speed_boost_factor.abs() > 1e-9 || c.effect_name.starts_with("cloaking") {
            let factor = (1.0 + c.speed_boost_factor).max(0.0);
            if c.effect_name.starts_with("cloaking") {
                cloak_mult = Some(cloak_mult.unwrap_or(1.0) * factor);
            } else {
                prop_mult *= factor;
            }
        }
        if let Some(mm) = c.self_mass_multiplier {
            mass_mult *= mm;
        }
        if let Some(ma) = c.hic_mass_addition {
            mass_add += ma;
        }
        if let Some(sm) = c.hic_sig_multiplier {
            sig_mult *= sm;
        }
        if c.is_adc {
            adc_active = true;
        }
        if c.ehe_hull_resists.is_some() {
            ehe_resists = c.ehe_hull_resists;
        }
    }

    let target_ewar_immune = active_module_cycles
        .iter()
        .any(|c| c.ship_id == ship_id && c.self_ewar_immune);
    let mut penalties: Vec<f64> = if target_ewar_immune {
        Vec::new()
    } else {
        let mut p_vec: Vec<f64> = active_module_cycles
            .iter()
            .filter_map(|c| {
                if c.target_id == Some(ship_id) {
                    c.target_velocity_multiplier.map(|m| (1.0 - m).max(0.0))
                } else {
                    None
                }
            })
            .collect();
        if let Some(&wm) = wubble_mults.get(&ship_id) {
            p_vec.push((1.0 - wm).max(0.0));
        }
        p_vec
    };
    let web_mult = if penalties.is_empty() {
        1.0
    } else {
        penalties.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
        let mut combined = 1.0_f64;
        for (rank, p) in penalties.into_iter().enumerate() {
            let sp = (-((rank as f64) / 2.67).powi(2)).exp();
            combined *= (1.0 - p * sp).clamp(0.01, 1.0);
        }
        combined
    };

    if let Some(cs) = ballpark.combat_states.get_mut(&ship_id) {
        cs.module_immobilized = immobilized;
        cs.prop_velocity_multiplier = prop_mult;
        cs.hic_velocity_multiplier = hic_mult;
        cs.web_velocity_multiplier = web_mult;
        if let Some(cm) = cloak_mult {
            cs.cloak_velocity_multiplier = Some(cm);
        }
        cs.module_mass_multiplier = mass_mult;
        cs.module_mass_addition = mass_add;
        cs.module_sig_multiplier = sig_mult;
        cs.adc_active = adc_active;
        cs.ehe_hull_resists = ehe_resists;
    }
    ballpark.recompute_ball_attributes(ship_id);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn on_target_unlocked_in_actor_collecting(
    solar_system_id: SolarSystemId, ballpark: &mut Ballpark,
    active_module_cycles: &mut Vec<ActiveModuleCycle>,
    base_scramble_strengths: &HashMap<BallId, i32>,
    base_core_strengths: &HashMap<BallId, i32>,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    source_id: BallId,
    target_id_opt: Option<BallId>,
    deactivation_hook: Option<&ModuleDeactivationHook>,
    post_unlock: &mut super::post_unlock::PostUnlockOps,
) {
    let mut removed_any = false;
    let mut deactivation_notify_cycles = Vec::new();
    for idx in (0..active_module_cycles.len()).rev() {
        let matches_target = match target_id_opt {
            Some(tid) => active_module_cycles[idx].target_id == Some(tid),
            None => active_module_cycles[idx].target_id.is_some_and(|tid| {
                !ballpark
                    .target_locks
                    .get(&source_id)
                    .is_some_and(|locks| locks.iter().any(|l| l.target_id == tid))
            }),
        };
        let minion_parent = parse_minion_cycle_parent(&active_module_cycles[idx].effect_name);
        if (active_module_cycles[idx].ship_id == source_id || minion_parent == Some(source_id))
            && matches_target
        {
            let removed = active_module_cycles.swap_remove(idx);
            cycles::cleanup_removed_module_cycle_collecting(ballpark, &removed, db_opt, post_unlock);
            removed_any = true;
            if minion_parent.is_none() {
                deactivation_notify_cycles.push(removed);
            }
        }
    }
    if removed_any {
        reconcile_tackle_and_bubbles_collecting(
            solar_system_id, ballpark,
            active_module_cycles,
            base_scramble_strengths,
            base_core_strengths,
            db_opt,
            deactivation_hook,
            post_unlock,
        );
        for removed in &deactivation_notify_cycles {
            cycles::emit_cycle_deactivation_collecting(
                solar_system_id,
                removed,
                ballpark,
                deactivation_hook.is_some(),
                post_unlock,
            );
        }
    }
}

pub(super) fn projected_capacitor_values_with_unhydrated(
    cs: &eve_destiny::CombatState,
    effective_max_capacitor: Option<f64>,
    allow_unhydrated_fill: bool,
) -> (f64, f64) {
    let mut max_cap = cs.max_capacitor;
    let mut cap = cs.capacitor;
    if let Some(eff_cap_max) = effective_max_capacitor {
        if !max_cap.is_finite() || max_cap <= 0.0 {
            max_cap = eff_cap_max;
        }
        if !cap.is_finite()
            || (allow_unhydrated_fill && (max_cap - cap).abs() <= 1e-6)
        {
            max_cap = eff_cap_max;
            cap = eff_cap_max;
        } else {
            max_cap = eff_cap_max;
            cap = cap.min(max_cap);
        }
    }
    (cap, max_cap)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_add_module_cycle_collecting(
    solar_system_id: SolarSystemId, ballpark: &mut Ballpark,
    active_module_cycles: &mut Vec<ActiveModuleCycle>,
    base_scramble_strengths: &HashMap<BallId, i32>,
    base_core_strengths: &HashMap<BallId, i32>,
    sde_opt: &Option<Arc<eve_sde::SdeRegistry>>,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    deactivation_hook: Option<&ModuleDeactivationHook>,
    cycle: ActiveModuleCycle,
    post_unlock: &mut super::post_unlock::PostUnlockOps,
) -> Result<(), String> {
    handle_add_module_cycle_with_options_collecting(
        solar_system_id, ballpark,
        active_module_cycles,
        base_scramble_strengths,
        base_core_strengths,
        sde_opt,
        db_opt,
        deactivation_hook,
        cycle,
        true,
        false,
        None,
        post_unlock,
    )
    .map(|_| ())
}

/// Validates non-mutating preconditions for adding `cycle` (`ModuleAlreadyActive`,
/// `WarpScrambled`, and projected capacitor sufficiency) before mutating `CombatState`
/// or tearing down prior mutadaptive/protection state (`#1486`).
pub(in crate::system_actor) fn validate_add_module_cycle_preconditions(
    ballpark: &Ballpark,
    active_module_cycles: &[ActiveModuleCycle],
    baseline_provenance_opt: Option<&HashMap<BallId, CombatBaselineProvenance>>,
    cycle: &mut ActiveModuleCycle,
    replace_existing_cycle: bool,
) -> Result<(), String> {
    if !replace_existing_cycle {
        if let Some(existing) = active_module_cycles
            .iter()
            .find(|c| c.ship_id == cycle.ship_id && c.module_id == cycle.module_id)
        {
            if existing.mutadaptive_spool_step <= 0.0 && cycle.mutadaptive_spool_step <= 0.0 {
                return Err(format!(
                    "ModuleAlreadyActive: Module {} is already active in a cycle",
                    cycle.module_id
                ));
            }
        }
    }
    if (cycle.weapon_is_turret || cycle.weapon_is_missile)
        && cycle.ammo_type_id.is_none()
        && (cycle.damage_vector.em - 20.0).abs() < 1e-6
        && (cycle.damage_vector.thermal - 20.0).abs() < 1e-6
        && (cycle.damage_vector.kinetic - 20.0).abs() < 1e-6
        && (cycle.damage_vector.explosive - 20.0).abs() < 1e-6
    {
        cycle.damage_vector = eve_destiny::DamageVector::new(0.0, 0.0, 0.0, 0.0);
    }
    if cycle.is_mwd_or_mjd || cycle.mjd_jump_distance_m.is_some() {
        let disabled = ballpark
            .combat_states
            .get(&cycle.ship_id)
            .is_some_and(|cs| cs.is_mwd_mjd_disabled);
        if disabled {
            return Err("WarpScrambled: Propulsion module disabled by warp scrambler".to_string());
        }
    }
    if cycle.cap_need_per_cycle > 0.0 {
        if let Some(cs) = ballpark.combat_states.get(&cycle.ship_id) {
            let allow_unhydrated = super::activation_ops::allows_unhydrated_cap_fill(
                baseline_provenance_opt,
                cycle.ship_id,
                cs,
            );
            let (proj_cap, _) = projected_capacitor_values_with_unhydrated(
                cs,
                cycle.effective_max_capacitor,
                allow_unhydrated,
            );
            if proj_cap < cycle.cap_need_per_cycle {
                return Err("Insufficient capacitor to activate module".to_string());
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(in crate::system_actor) fn handle_add_module_cycle_with_options_collecting(
    solar_system_id: SolarSystemId, ballpark: &mut Ballpark,
    active_module_cycles: &mut Vec<ActiveModuleCycle>,
    base_scramble_strengths: &HashMap<BallId, i32>,
    base_core_strengths: &HashMap<BallId, i32>,
    sde_opt: &Option<Arc<eve_sde::SdeRegistry>>,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    deactivation_hook: Option<&ModuleDeactivationHook>,
    mut cycle: ActiveModuleCycle,
    clear_undock_invuln: bool,
    replace_existing_cycle: bool,
    mut baseline_provenance_opt: Option<&mut HashMap<BallId, CombatBaselineProvenance>>,
    post_unlock: &mut super::post_unlock::PostUnlockOps,
) -> Result<(f64, f64), String> {
    validate_add_module_cycle_preconditions(
        ballpark,
        active_module_cycles,
        baseline_provenance_opt.as_deref(),
        &mut cycle,
        replace_existing_cycle,
    )?;
    // Remove any existing mutadaptive-spool or replaced cycle for this (ship_id, module_id) before re-adding.
    if let Some(pos) = active_module_cycles
        .iter()
        .position(|c| c.ship_id == cycle.ship_id && c.module_id == cycle.module_id)
    {
        let prev = active_module_cycles.remove(pos);
        if prev.mutadaptive_spool_step > 0.0 && prev.target_id == cycle.target_id {
            cycle.current_spool_cycles = prev.current_spool_cycles;
        }
        cycles::cleanup_removed_module_cycle_collecting(ballpark, &prev, db_opt, post_unlock);
    }
    if cycle.effective_max_capacitor.is_some() {
        let allow_unhydrated = ballpark.combat_states.get(&cycle.ship_id).is_some_and(|cs| {
            super::activation_ops::allows_unhydrated_cap_fill(
                baseline_provenance_opt.as_deref(),
                cycle.ship_id,
                cs,
            )
        });
        if let Some(cs) = ballpark.combat_states.get_mut(&cycle.ship_id) {
            let (proj_cap, proj_max_cap) = projected_capacitor_values_with_unhydrated(
                cs,
                cycle.effective_max_capacitor,
                allow_unhydrated,
            );
            cs.max_capacitor = proj_max_cap;
            cs.capacitor = proj_cap;
            if allow_unhydrated {
                let env_c = cs.env_max_cap_multiplier.unwrap_or(1.0).max(1e-6);
                cs.base_max_capacitor = Some((proj_max_cap / env_c).max(0.0));
                if let Some(map) = baseline_provenance_opt.as_deref_mut() {
                    map.entry(cycle.ship_id).or_default().max_capacitor =
                        BaselineProvenance::ModuleCapHydration;
                }
            }
        }
    }
    if cycle.cap_need_per_cycle > 0.0 {
        if let Some(cs) = ballpark.combat_states.get_mut(&cycle.ship_id) {
            cs.capacitor = (cs.capacitor - cycle.cap_need_per_cycle).max(0.0);
        }
    }
    if clear_undock_invuln {
        if let Some(cs) = ballpark.combat_states.get_mut(&cycle.ship_id) {
            cs.undock_invulnerable_remaining_ticks = 0;
        }
    }
    if cycle.cap_booster_inject_amount > 0.0 {
        if let Some(cs) = ballpark.combat_states.get_mut(&cycle.ship_id) {
            cs.capacitor = (cs.capacitor + cycle.cap_booster_inject_amount)
                .min(cs.max_capacitor);
        }
    }
    if cycle.shield_boost_amount > 0.0 {
        if let Some(cs) = ballpark.combat_states.get_mut(&cycle.ship_id) {
            let boost_mult = if cs.shield_boost_multiplier > 0.0 { cs.shield_boost_multiplier } else { 1.0 };
            cs.shield_hp = (cs.shield_hp + cycle.shield_boost_amount * boost_mult)
                .min(cs.max_shield_hp);
        }
    }
    let mut target_cap_drained = 0.0_f64;
    let mut target_shield_boosted = 0.0_f64;
    if let Some(target_id) = cycle.target_id {
        let is_sleeper_target =
            is_sleeper_or_drifter_capacitor_immune(ballpark, target_id, sde_opt);
        if let Some(t_cs) = ballpark.combat_states.get_mut(&target_id) {
            let mut att = 1.0;
            if cycle.remote_falloff > 0.0 || cycle.remote_optimal > 0.0 {
                if let (Some(sb), Some(tb)) = (ballpark.balls.get(&cycle.ship_id), ballpark.balls.get(&target_id)) {
                    let dist = sb.surface_distance(tb);
                    att = eve_dogma::compute_falloff_with_cutoff(dist, cycle.remote_optimal, cycle.remote_falloff);
                }
            }
            if cycle.cap_drain_target > 0.0 && !is_sleeper_target {
                let cap_before = t_cs.capacitor;
                t_cs.capacitor =
                    (t_cs.capacitor - cycle.cap_drain_target * att).max(0.0);
                target_cap_drained = (cap_before - t_cs.capacitor).max(0.0);
            }
            if !t_cs.disallow_assistance {
                if cycle.remote_shield_amount > 0.0 {
                    let impedance = if is_capital_remote_repair_module(cycle.module_type_id, sde_opt) {
                        let cap_rank = active_module_cycles
                            .iter()
                            .filter(|c| {
                                c.target_id == Some(target_id)
                                    && c.remote_shield_amount > 0.0
                                    && is_capital_remote_repair_module(c.module_type_id, sde_opt)
                            })
                            .count();
                        1.0 / (1.0 + 0.25 * (cap_rank as f64))
                    } else {
                        1.0
                    };
                    let shield_before = t_cs.shield_hp;
                    t_cs.shield_hp = (t_cs.shield_hp + cycle.remote_shield_amount * att * impedance).min(t_cs.max_shield_hp);
                    target_shield_boosted = (t_cs.shield_hp - shield_before).max(0.0);
                }
                if cycle.remote_cap_amount > 0.0 {
                    t_cs.capacitor = (t_cs.capacitor + cycle.remote_cap_amount * att).min(t_cs.max_capacitor);
                }
            }
        }
    }
    if let (Some(ball), Some(cs)) = (
        ballpark.balls.get(&cycle.ship_id),
        ballpark.combat_states.get_mut(&cycle.ship_id),
    ) {
        cs.capture_missing_baselines(ball);
    }
    if cycle.effect_name.starts_with("cloaking") {
        let cs = ballpark.combat_states.entry(cycle.ship_id).or_default();
        cs.cloak_velocity_multiplier = Some((1.0 + cycle.speed_boost_factor).max(0.0));
    }
    if cycle.immobilize_self {
        let prev_max_v = ballpark.balls.get(&cycle.ship_id).map(|b| b.max_velocity);
        if let Some(ball) = ballpark.balls.get_mut(&cycle.ship_id) {
            ball.velocity = DVec3::ZERO;
            ball.speed_fraction = 0.0;
            ball.mode = MovementMode::Stop;
        }
        if prev_max_v.is_some_and(|v| v > 1e-6) {
            ballpark.set_ball_max_velocity(cycle.ship_id, 0.0);
        }
    }
    if cycle.is_adc {
        if db_opt.is_some() {
            post_unlock.push(super::post_unlock::PostUnlockIntent::TransientAttrSets {
                item_id: cycle.ship_id,
                attrs: [267, 268, 269, 270, 271, 272, 273, 274, 109, 110, 111, 112]
                    .into_iter()
                    .map(|aid| (aid, 0.25))
                    .collect(),
            });
        }
    } else if let Some(ehe_res) = cycle.ehe_hull_resists {
        if db_opt.is_some() {
            post_unlock.push(super::post_unlock::PostUnlockIntent::TransientAttrSets {
                item_id: cycle.ship_id,
                attrs: vec![
                    (113, ehe_res[0]),
                    (111, ehe_res[1]),
                    (109, ehe_res[2]),
                    (110, ehe_res[3]),
                ],
            });
        }
    }
    if cycle.is_rah {
        if let Some(cs) = ballpark.combat_states.get_mut(&cycle.ship_id) {
            cs.rah_armor_resonance = Some([0.85; 4]);
        }
        if db_opt.is_some() {
            post_unlock.push(super::post_unlock::PostUnlockIntent::RahResonances {
                ship_id: cycle.ship_id,
                module_id: cycle.module_id,
                resonances: [0.85; 4],
            });
        }
    }
    if cycle.grants_interdiction_nullification {
        ballpark.set_interdiction_nullified(cycle.ship_id, true);
    }
    if cycle.started_at_unix == 0 {
        cycle.started_at_unix = db_opt
            .as_ref()
            .map(|db| db.clock().now_unix_secs())
            .unwrap_or(0);
    }
    cycle.classify_special_module_kind_if_unset(sde_opt.as_deref());
    active_module_cycles.push(cycle);
    reconcile_tackle_and_bubbles_collecting(
        solar_system_id, ballpark,
        active_module_cycles,
        base_scramble_strengths,
        base_core_strengths,
        db_opt,
        deactivation_hook,
        post_unlock,
    );
    Ok((target_cap_drained, target_shield_boosted))
}

/// Expires stale cycles for `(ship_id, module_id)` before `Activate` validation:
/// removes any cycle whose target ball no longer exists in `ballpark`, or any
/// `repeat == 0` / smartbomb cycle whose virtual-clock duration has elapsed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn reconcile_module_cycle_before_activate_in_actor_collecting(
    solar_system_id: SolarSystemId, ballpark: &mut Ballpark,
    active_module_cycles: &mut Vec<ActiveModuleCycle>,
    base_scramble_strengths: &HashMap<BallId, i32>,
    base_core_strengths: &HashMap<BallId, i32>,
    sde_opt: &Option<Arc<eve_sde::SdeRegistry>>,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    deactivation_hook: Option<&ModuleDeactivationHook>,
    ship_id: BallId,
    module_id: i64,
    now_unix: u64,
    post_unlock: &mut super::post_unlock::PostUnlockOps,
) -> (Option<(i32, Option<BallId>)>, bool) {
    let mut removed_cycles = Vec::new();
    let mut active_info = None;
    for idx in (0..active_module_cycles.len()).rev() {
        let c = &active_module_cycles[idx];
        if c.ship_id != ship_id || c.module_id != module_id {
            continue;
        }
        let target_gone = c.target_id.is_some_and(|tid| !ballpark.balls.contains_key(&tid));
        let is_smartbomb = sde_opt
            .as_ref()
            .and_then(|s| s.types.get(&c.module_type_id))
            .is_some_and(|t| t.group_id == 72)
            || c.effect_name == "empWave";
        let clock_expired = (c.repeat == 0 || is_smartbomb)
            && c.started_at_unix > 0
            && now_unix
                >= c.started_at_unix
                    .saturating_add(c.duration_s.max(1.0).ceil() as u64);
        if target_gone || clock_expired {
            let removed = active_module_cycles.swap_remove(idx);
            cycles::cleanup_removed_module_cycle_collecting(ballpark, &removed, db_opt, post_unlock);
            removed_cycles.push(removed);
        } else if active_info.is_none() {
            active_info = Some((c.repeat, c.target_id));
        }
    }
    let cleaned = !removed_cycles.is_empty();
    if cleaned {
        reconcile_tackle_and_bubbles_collecting(
            solar_system_id, ballpark,
            active_module_cycles,
            base_scramble_strengths,
            base_core_strengths,
            db_opt,
            deactivation_hook,
            post_unlock,
        );
        for removed in &removed_cycles {
            cycles::emit_cycle_deactivation_collecting(
                solar_system_id,
                removed,
                ballpark,
                deactivation_hook.is_some(),
                post_unlock,
            );
        }
    }
    (active_info, cleaned)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_update_module_overload_collecting(
    solar_system_id: SolarSystemId, ballpark: &mut Ballpark,
    active_module_cycles: &mut Vec<ActiveModuleCycle>,
    base_scramble_strengths: &HashMap<BallId, i32>,
    base_core_strengths: &HashMap<BallId, i32>,
    _sde_opt: &Option<Arc<eve_sde::SdeRegistry>>,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    deactivation_hook: Option<&ModuleDeactivationHook>,
    ship_id: BallId,
    module_id: i64,
    is_overloaded: bool,
    post_unlock: &mut super::post_unlock::PostUnlockOps,
) -> bool {
    let mut updated = false;
    for c in active_module_cycles.iter_mut() {
        if c.ship_id != ship_id || c.module_id != module_id {
            continue;
        }
        // Per EVE Overheating rules (`Overheating.md`), toggling overload on an already-active
        // module takes effect at the next cycle boundary rather than mid-cycle.
        c.pending_overloaded = if c.is_overloaded == is_overloaded {
            None
        } else {
            Some(is_overloaded)
        };
        updated = true;
    }
    if updated {
        reconcile_tackle_and_bubbles_collecting(
            solar_system_id, ballpark,
            active_module_cycles,
            base_scramble_strengths,
            base_core_strengths,
            db_opt,
            deactivation_hook,
            post_unlock,
        );
    }
    updated
}

/// Computes the effective Dogma `speedFactor` (attribute `20`) overload ratio for a propulsion
/// module cycle, accounting for stacking penalties with any active Tactical Destroyer stance
/// modifying `speedFactor` (e.g. Confessor / Svipul Propulsion Mode `modeMWDandABBoostPostDiv`)
/// (`#1364`).
fn overload_speed_multiplier_for_cycle(
    mt_opt: Option<&eve_sde::InvType>,
    sde_opt: &Option<Arc<SdeRegistry>>,
    fit_projection: Option<&eve_dogma::FitProjection>,
) -> f64 {
    let ovl_pct = mt_opt
        .and_then(|t| t.default_attributes.get(&1223).copied())
        .unwrap_or(50.0);
    let raw_mult = (1.0 + ovl_pct / 100.0).max(0.1);
    let ovl_delta = ovl_pct / 100.0;
    if ovl_delta <= 0.0 || !ovl_delta.is_finite() {
        return raw_mult;
    }
    let (Some(sde), Some(mt), Some(proj)) = (sde_opt.as_ref(), mt_opt, fit_projection) else {
        return raw_mult;
    };
    if !sde.attributes.get(&20).is_none_or(|a| !a.stackable) {
        return raw_mult;
    }
    let Some(stance_tid) = proj.active_stance_type_id else {
        return raw_mult;
    };
    let Some(stance_type) = sde.types.get(&stance_tid) else {
        return raw_mult;
    };
    let stance_source = eve_dogma::DogmaItemState {
        item_id: 0,
        type_id: stance_tid,
        group_id: Some(stance_type.group_id),
        category_id: Some(stance_type.category_id),
        base_attributes: HashMap::new(),
        modifiers: Vec::new(),
        skill_levels: HashMap::new(),
    };
    let module_source = eve_dogma::DogmaItemState {
        item_id: 0,
        type_id: mt.type_id,
        group_id: Some(mt.group_id),
        category_id: Some(mt.category_id),
        base_attributes: HashMap::new(),
        modifiers: Vec::new(),
        skill_levels: HashMap::new(),
    };
    if eve_dogma::source_is_stacking_exempt(&stance_source, sde)
        || eve_dogma::source_is_stacking_exempt(&module_source, sde)
    {
        return raw_mult;
    }
    let req_skills: Vec<u32> = [182u16, 183, 184, 1285, 1289, 1290]
        .iter()
        .filter_map(|aid| mt.default_attributes.get(aid).copied())
        .map(|v| v.round() as u32)
        .filter(|&sid| sid > 0)
        .collect();

    let mut other_pos_deltas: Vec<f64> = Vec::new();
    for &eid in &stance_type.effect_ids {
        let Some(eff) = sde.effects.get(&eid) else {
            continue;
        };
        if eff.effect_category != 0 {
            continue;
        }
        for m in &eff.modifiers {
            // Attribute 20 (`speedFactor`) on propulsion modules is stacking-penalized.
            if m.modified_attribute_id != 20 {
                continue;
            }
            let targets_module = match m.func.as_str() {
                "LocationModifier" => m.domain == "shipID",
                "LocationGroupModifier" => m.domain == "shipID" && m.group_id == Some(mt.group_id),
                "LocationRequiredSkillModifier" => {
                    m.domain == "shipID"
                        && m.skill_type_id.is_some_and(|sid| req_skills.contains(&sid))
                }
                _ => false,
            };
            if !targets_module {
                continue;
            }
            let Some(&val) = stance_type.default_attributes.get(&m.modifying_attribute_id) else {
                continue;
            };
            // Only post-group stacking-penalized operators (`PostMul` 4, `PostDiv` 5,
            // `PostPercent` 6) share Dogma's `post_deltas` stacking bucket with
            // `overloadSelfSpeedBonus` (`PostPercent` 6); `PreMul`/`PreDiv` (`0 | 1`)
            // run in a separate pre-group pass and never stack-penalize against it (#1444).
            let delta = match m.operator {
                4 => val - 1.0,
                5 if val.abs() > 1e-12 => (1.0 / val) - 1.0,
                6 => val / 100.0,
                _ => continue,
            };
            if delta > 0.0 && delta.is_finite() {
                other_pos_deltas.push(delta);
            }
        }
    }
    if other_pos_deltas.is_empty() {
        return raw_mult;
    }
    let combined = |deltas: &mut [f64]| -> f64 {
        deltas.sort_by(|a, b| b.total_cmp(a));
        deltas.iter().enumerate().fold(1.0, |acc, (i, &d)| {
            acc * (1.0 + d * eve_dogma::stacking_penalty_factor(i))
        })
    };
    let without_ovl = combined(&mut other_pos_deltas);
    let mut with_ovl_deltas = other_pos_deltas;
    with_ovl_deltas.push(ovl_delta);
    let with_ovl = combined(&mut with_ovl_deltas);
    if without_ovl > 1e-12 {
        (with_ovl / without_ovl).max(0.1)
    } else {
        raw_mult
    }
}

#[cfg(test)]
pub(crate) fn apply_overload_transition_to_cycle(
    c: &mut ActiveModuleCycle,
    is_overloaded: bool,
    ballpark: &mut Ballpark,
    sde_opt: &Option<Arc<SdeRegistry>>,
) {
    apply_overload_transition_to_cycle_with_projection(c, is_overloaded, ballpark, sde_opt, None);
}

pub(crate) fn apply_overload_transition_to_cycle_with_projection(
    c: &mut ActiveModuleCycle,
    is_overloaded: bool,
    ballpark: &mut Ballpark,
    sde_opt: &Option<Arc<SdeRegistry>>,
    fit_projection: Option<&eve_dogma::FitProjection>,
) {
    let ship_id = c.ship_id;
    if c.is_overloaded != is_overloaded {
            let mt_opt = sde_opt.as_ref().and_then(|sde| sde.types.get(&c.module_type_id));
            let has_cat5 = match (sde_opt.as_ref(), mt_opt) {
                (Some(sde), Some(mt)) => mt
                    .effect_ids
                    .iter()
                    .any(|eid| sde.effects.get(eid).is_some_and(|e| e.effect_category == 5)),
                _ => false,
            };
            let apply_scale = |val: &mut f64, mult: f64| {
                if (mult - 1.0).abs() > 1e-9 && mult > 0.0 {
                    if is_overloaded {
                        *val *= mult;
                    } else {
                        *val /= mult;
                    }
                }
            };

            if c.speed_boost_factor > 0.0 {
                let ovl_speed = overload_speed_multiplier_for_cycle(mt_opt, sde_opt, fit_projection);
                let old_factor = (1.0 + c.speed_boost_factor).max(1e-6);
                apply_scale(&mut c.speed_boost_factor, ovl_speed);
                let new_factor = (1.0 + c.speed_boost_factor).max(0.0);
                if !c.effect_name.starts_with("cloaking") {
                    if let Some(cs) = ballpark.combat_states.get_mut(&ship_id) {
                        cs.prop_velocity_multiplier =
                            (cs.prop_velocity_multiplier / old_factor) * new_factor;
                    }
                    ballpark.recompute_ball_attributes(ship_id);
                }
            }

            // SDE cycle-duration overload attributes: `1206` (`overloadSelfDurationBonus`, `-15%` repairers),
            // `1205` (`overloadRofBonus`, `-15%` turrets/launchers), `1181` (`overloadDurationBonus`).
            if let Some(dur_pct) = mt_opt.and_then(|t| {
                t.default_attributes
                    .get(&1206)
                    .copied()
                    .or_else(|| t.default_attributes.get(&1205).copied())
                    .or_else(|| t.default_attributes.get(&1181).copied())
            }) {
                let dur_mult = (1.0 + dur_pct / 100.0).max(0.1);
                apply_scale(&mut c.duration_s, dur_mult);
            }

            // SDE `1230` (`overloadArmorDamageAmount`, `+10%`) for armor / remote-armor / AAR repairers,
            // `1231` (`overloadShieldBonus`, `+10%`) for shield / remote-shield boosters,
            // and `1.20` fallback only when no category-5 overload Dogma effect exists on the module.
            let armor_mult = mt_opt
                .and_then(|t| {
                    t.default_attributes.get(&1230).copied().or_else(|| {
                        t.default_attributes
                            .get(&1210)
                            .copied()
                            .filter(|_| matches!(t.group_id, 62 | 325 | 2018 | 1199 | 1698))
                    })
                })
                .map(|pct| (1.0 + pct / 100.0).max(0.1))
                .unwrap_or(if has_cat5 { 1.0 } else { 1.20 });
            let shield_mult = mt_opt
                .and_then(|t| {
                    t.default_attributes.get(&1231).copied().or_else(|| {
                        t.default_attributes
                            .get(&1208)
                            .copied()
                            .filter(|_| matches!(t.group_id, 40 | 41 | 1156 | 1697))
                    })
                })
                .map(|pct| (1.0 + pct / 100.0).max(0.1))
                .unwrap_or(if has_cat5 { 1.0 } else { 1.20 });
            let hull_mult = mt_opt
                .and_then(|t| t.default_attributes.get(&1230).copied())
                .map(|pct| (1.0 + pct / 100.0).max(0.1))
                .unwrap_or(if has_cat5 { 1.0 } else { 1.20 });

            apply_scale(&mut c.armor_repair_amount, armor_mult);
            apply_scale(&mut c.remote_armor_amount, armor_mult);
            apply_scale(&mut c.aar_base_armor_repair, armor_mult);
            apply_scale(&mut c.shield_boost_amount, shield_mult);
            apply_scale(&mut c.remote_shield_amount, shield_mult);
            apply_scale(&mut c.hull_repair_amount, hull_mult);
            apply_scale(&mut c.remote_hull_amount, hull_mult);

            // SDE `1210` (`overloadDamageModifier`, e.g. `+15%` turrets) on weapon volleys
            if let Some(dmg_pct) = mt_opt.and_then(|t| t.default_attributes.get(&1210).copied()) {
                let wep_mult = (1.0 + dmg_pct / 100.0).max(0.1);
                apply_scale(&mut c.damage_vector.em, wep_mult);
                apply_scale(&mut c.damage_vector.thermal, wep_mult);
                apply_scale(&mut c.damage_vector.kinetic, wep_mult);
                apply_scale(&mut c.damage_vector.explosive, wep_mult);
            }

            // SDE `1222` (`overloadRangeBonus`, e.g. `+300%` Grappler, `+30%` Web, `+20%` Scram)
            if let Some(rng_pct) = mt_opt.and_then(|t| t.default_attributes.get(&1222).copied()) {
                let rng_mult = (1.0 + rng_pct / 100.0).max(0.1);
                if c.weapon_optimal_m > 0.0 {
                    apply_scale(&mut c.weapon_optimal_m, rng_mult);
                }
                if c.grappler_optimal_m > 0.0 {
                    apply_scale(&mut c.grappler_optimal_m, rng_mult);
                    c.max_effective_range_m =
                        Some(c.grappler_optimal_m + 3.0 * c.grappler_falloff_m.max(0.0));
                    if let Some(tid) = c.target_id {
                        if let (Some(sb), Some(tb)) = (ballpark.balls.get(&ship_id), ballpark.balls.get(&tid)) {
                            let dist = sb.surface_distance(tb);
                            let att = eve_dogma::compute_falloff_attenuation(
                                dist,
                                c.grappler_optimal_m,
                                c.grappler_falloff_m,
                            );
                            let eff_sf = if dist <= c.grappler_optimal_m + 3.0 * c.grappler_falloff_m.max(1.0) {
                                c.grappler_speed_factor_pct * att
                            } else {
                                0.0
                            };
                            c.target_velocity_multiplier =
                                Some((1.0 + eff_sf / 100.0).clamp(0.05, 1.0));
                        }
                    }
                } else if let Some(ref mut max_r) = c.max_effective_range_m {
                    if c.remote_falloff == 0.0 {
                        apply_scale(max_r, rng_mult);
                    }
                }
                if c.remote_optimal > 0.0 {
                    apply_scale(&mut c.remote_optimal, rng_mult);
                }
            }
        }
        c.is_overloaded = is_overloaded;
}

pub(super) use super::disruptors::apply_destiny_event_in_actor;

#[cfg(test)]
#[allow(unused_imports)]
pub(crate) use super::post_unlock_test_shims::{
    handle_add_module_cycle, handle_update_module_overload, on_target_unlocked_in_actor,
    reconcile_module_cycle_before_activate_in_actor, reconcile_tackle_and_bubbles,
    set_combat_state_in_actor, spawn_ball_with_combat_in_actor,
};

impl SystemHandle {
    pub fn is_ball_warping_sync(&self, ship_id: BallId) -> bool {
        self.view()
            .movement_mode(ship_id)
            .is_some_and(|m| matches!(m, MovementMode::Warp { .. }))
    }

    pub fn committed_warp_destination_sync(&self, ship_id: BallId) -> Option<DVec3> {
        if let Some(dest) = self
            .committed_warp_balls
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&ship_id)
            .copied()
        {
            return Some(dest);
        }
        self.view().movement_mode(ship_id).and_then(|mode| match *mode {
            MovementMode::Warp { destination, phase, .. }
                if phase != eve_destiny::WarpPhase::Aligning =>
            {
                Some(destination)
            }
            _ => None,
        })
    }

    pub fn is_ball_aligning_warp_sync(&self, ship_id: BallId) -> bool {
        self.view().movement_mode(ship_id).is_some_and(|mode| {
            matches!(mode, MovementMode::Warp { phase: eve_destiny::WarpPhase::Aligning, .. })
        })
    }

    pub fn max_active_module_cycle_expiry_unix_sync(
        &self,
        ship_id: BallId,
        cyno_expiry_unix: u64,
        now_unix: u64,
    ) -> u64 {
        let view = self.view();
        let mut max_exp = cyno_expiry_unix;
        for c in view
            .active_module_cycles()
            .iter()
            .filter(|c| c.ship_id == ship_id && c.duration_s > 0.0)
        {
            if matches!(
                c.effect_name.as_str(),
                "cynosuralGeneration" | "cynosuralGenerationCovert" | "jumpPortalGeneration"
            ) && cyno_expiry_unix > 0
            {
                continue;
            }
            let elapsed = if c.started_at_unix > 0 {
                c.elapsed_s.max(now_unix.saturating_sub(c.started_at_unix) as f64)
            } else {
                c.elapsed_s
            };
            let rem_secs = (c.duration_s - elapsed).max(0.0).ceil() as u64;
            let extra_lance = if matches!(
                c.effect_name.as_str(),
                "superWeaponLanceWarmup" | "superWeaponLanceBeam"
            ) && c.repeat > 0
            {
                c.repeat as u64
            } else {
                0
            };
            let exp = now_unix.saturating_add(rem_secs).saturating_add(extra_lance);
            max_exp = max_exp.max(exp);
        }
        max_exp
    }

    /// Spawns a static (`MovementMode::Rigid`) celestial/beacon ball with explicit [`SlimItemMeta`]
    /// and no [`CombatState`] so it stays undamageable and outside `ballpark.combat_states` (`#1447`).
    pub async fn spawn_static_ball_with_meta(
        &self,
        ball: Ball,
        slim_meta: SlimItemMeta,
    ) -> Result<u64, String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.send_actor_cmd(SystemCommand::SpawnStaticBallWithMeta {
            ball,
            slim_meta,
            reply: tx,
        })
        .await
        .map_err(|_| format!("system {} actor closed", self.solar_system_id))?;
        rx.await.map_err(|_| {
            format!(
                "system {} actor dropped SpawnStaticBallWithMeta reply",
                self.solar_system_id
            )
        })?
    }
}

impl SystemRegistry {
    pub fn is_ball_in_committed_warp_sync(&self, solar_system_id: SolarSystemId, ball_id: BallId) -> bool {
        self.get_handle(solar_system_id)
            .is_some_and(|h| h.committed_warp_destination_sync(ball_id).is_some())
    }

    pub fn max_active_module_cycle_expiry_unix_sync(
        &self,
        solar_system_id: SolarSystemId,
        ship_id: BallId,
        cyno_expiry_unix: u64,
        now_unix: u64,
    ) -> u64 {
        self.get_handle(solar_system_id)
            .map(|h| h.max_active_module_cycle_expiry_unix_sync(ship_id, cyno_expiry_unix, now_unix))
            .unwrap_or(cyno_expiry_unix)
    }
}

fn reconcile_and_sync_positions(exec_ctx: &mut ActorExecCtx<'_>) {
    let deact_guard = exec_ctx.deactivation_sink_hook.as_ref();
    reconcile_tackle_and_bubbles_collecting(
        exec_ctx.solar_system_id, exec_ctx.ballpark,
        &mut exec_ctx.actor_st.active_module_cycles,
        &exec_ctx.actor_st.base_scramble_strengths,
        &exec_ctx.actor_st.base_core_strengths,
        &exec_ctx.actor_st.db_opt,
        deact_guard,
        exec_ctx.post_unlock_ops,
    );
    sync_ball_positions(
        exec_ctx.ballpark,
        exec_ctx.ball_positions_actor,
        exec_ctx.scrambled_balls_actor,
    );
}

fn sync_positions_only(exec_ctx: &ActorExecCtx<'_>) {
    sync_ball_positions(
        exec_ctx.ballpark,
        exec_ctx.ball_positions_actor,
        exec_ctx.scrambled_balls_actor,
    );
}

fn finish_ball_damage_command(
    exec_ctx: &mut ActorExecCtx<'_>,
    ball_id: BallId,
    applied: f64,
    destroyed: bool,
    ball_opt: Option<eve_destiny::Ball>,
) -> Option<(f64, bool, eve_destiny::Ball)> {
    if destroyed {
        let deact_guard = super::protection::read_deact_hook(exec_ctx);
        cycles::remove_all_ship_module_cycles_collecting(
            exec_ctx.solar_system_id, exec_ctx.ballpark,
            &mut exec_ctx.actor_st.active_module_cycles,
            &exec_ctx.actor_st.base_scramble_strengths,
            &exec_ctx.actor_st.base_core_strengths,
            &exec_ctx.actor_st.db_opt,
            ball_id,
            deact_guard.as_ref(),
            exec_ctx.post_unlock_ops,
        );
        super::tactical_ballpark_helpers::on_probe_ball_removed_in_actor(
            exec_ctx.ballpark,
            &mut exec_ctx.actor_st.tactical,
            ball_id,
        );
        exec_ctx.actor_st.external_active_modules.retain(|&(sid, _)| sid != ball_id);
        exec_ctx.actor_st.mining_cycles.retain(|_, c| c.ship_id != ball_id);
        exec_ctx.actor_st.protection_registry.remove(&ball_id);
        super::drones::clear_drone_runtime_in_state(exec_ctx.actor_st, ball_id);
        super::weapon_effects::clear_removed_ball_weapon_effects_in_state(exec_ctx.actor_st, ball_id);
    } else {
        super::protection::sync_ball_protection_in_actor(
            exec_ctx.ballpark,
            exec_ctx.actor_st,
            ball_id,
        );
    }
    if exec_ctx.actor_st.db_opt.is_some() {
        if let Some(cs) = exec_ctx.ballpark.combat_states.get(&ball_id) {
            exec_ctx.post_unlock_ops.push_ship_combat_hp(
                super::post_unlock::CombatHpDbUpdate {
                    ball_id,
                    combat_state: cs.clone(),
                    expected_system: Some(exec_ctx.solar_system_id),
                    require_persisted_entity: false,
                },
            );
        }
    }
    sync_positions_only(exec_ctx);
    ball_opt.map(|ball_snap| (applied, destroyed, ball_snap))
}

pub(in crate::system_actor) fn apply_ball_damage_in_actor(
    exec_ctx: &mut ActorExecCtx<'_>,
    ball_id: BallId,
    damage: DamageVector,
) -> Option<(f64, bool, eve_destiny::Ball)> {
    let is_invuln_stronghold = exec_ctx
        .actor_st
        .db_opt
        .as_ref()
        .map(|db| {
            cycles_runtime_ops::is_stronghold_invulnerable_in_db(
                db,
                exec_ctx.solar_system_id,
                ball_id,
            )
        })
        .unwrap_or(false);
    let now_unix = exec_ctx
        .actor_st
        .db_opt
        .as_ref()
        .map(|db| db.clock().now_unix_secs())
        .unwrap_or(0);
    let next_pu_seq = exec_ctx.actor_st.next_post_unlock_seq.saturating_add(1);
    if is_invuln_stronghold {
        exec_ctx
            .ballpark
            .balls
            .get(&ball_id)
            .cloned()
            .map(|b| (0.0, false, b))
    } else if let Some((applied, destroyed, ball_opt)) =
        super::handle_deployable_ball_damage_via_hook(
            &exec_ctx.actor_st.db_opt,
            &exec_ctx.actor_st.sde_opt,
            exec_ctx.solar_system_id,
            ball_id,
            damage,
            exec_ctx.ballpark,
            now_unix,
            Some((
                &mut exec_ctx.actor_st.post_unlock_shadows.depot_reinforced_until,
                next_pu_seq,
            )),
            exec_ctx.post_unlock_ops,
        )
        .or_else(|| {
            cycles_runtime_ops::handle_fob_ball_damage_in_actor_collecting(
                exec_ctx.actor_st.db_opt.as_deref(),
                exec_ctx.solar_system_id,
                ball_id,
                damage,
                exec_ctx.ballpark,
                now_unix,
                Some((&mut exec_ctx.actor_st.post_unlock_shadows.fob_states, next_pu_seq)),
                exec_ctx.post_unlock_ops,
            )
        })
        .or_else(|| exec_ctx.ballpark.apply_damage_to_ball(ball_id, damage))
    {
        if applied > 0.0 || damage.total() > 0.0 {
            let entry = exec_ctx
                .actor_st
                .rah_incoming_damage
                .entry(ball_id)
                .or_insert([0.0; 4]);
            entry[0] += damage.em;
            entry[1] += damage.thermal;
            entry[2] += damage.kinetic;
            entry[3] += damage.explosive;
        }
        finish_ball_damage_command(exec_ctx, ball_id, applied, destroyed, ball_opt)
    } else {
        None
    }
}

/// Inserts a static (`MovementMode::Rigid`) celestial/beacon ball with explicit [`SlimItemMeta`]
/// via `Ballpark::add_static_ball_with_meta` without creating a `ballpark.combat_states` entry,
/// keeping static celestials/beacons undamageable and preserving `Ballpark::step`'s empty-system fast path (`#1447`).
pub(in crate::system_actor) fn spawn_static_ball_with_meta_in_actor(
    exec_ctx: &mut ActorExecCtx<'_>,
    mut ball: Ball,
    slim_meta: SlimItemMeta,
) -> u64 {
    let ball_id = ball.id;
    exec_ctx.ball_spawn_tokens.remove(&ball_id);
    let had_existing = exec_ctx.ballpark.balls.contains_key(&ball_id)
        || exec_ctx.ballpark.combat_states.contains_key(&ball_id);
    let _was_warping = matches!(
        exec_ctx.ballpark.balls.get(&ball_id).map(|b| &b.mode),
        Some(MovementMode::Warp { .. })
    );
    if exec_ctx.ballpark.balls.contains_key(&ball_id) {
        let _ = exec_ctx.ballpark.remove_ball(ball_id);
    }
    exec_ctx.ballpark.combat_states.remove(&ball_id);
    exec_ctx.actor_st.base_scramble_strengths.remove(&ball_id);
    exec_ctx.actor_st.base_core_strengths.remove(&ball_id);
    exec_ctx.actor_st.combat_baseline_provenance.remove(&ball_id);
    exec_ctx.actor_st.ship_despawn_epochs.remove(&ball_id);
    exec_ctx.actor_st.fit_projections.remove(&ball_id);
    exec_ctx.actor_st.warp_state.clear_ball(ball_id, true);
    ball.velocity = DVec3::ZERO;
    ball.max_velocity = 0.0;
    ball.speed_fraction = 0.0;
    ball.mode = MovementMode::Rigid;
    exec_ctx
        .ballpark
        .add_static_ball_with_meta(ball.clone(), slim_meta);
    exec_ctx
        .ballpark
        .pending_events
        .push(eve_destiny::DestinyEvent::AddBall { ball: ball.clone() });
    exec_ctx.ballpark.queue_event_for_all_grid_observers(
        Some(ball_id),
        &eve_destiny::DestinyEvent::AddBalls2 { balls: vec![ball] },
    );
    if had_existing && !exec_ctx.actor_st.active_module_cycles.is_empty() {
        let deact_guard = super::protection::read_deact_hook(exec_ctx);
        reconcile_tackle_and_bubbles_collecting(
            exec_ctx.solar_system_id,
            exec_ctx.ballpark,
            &mut exec_ctx.actor_st.active_module_cycles,
            &exec_ctx.actor_st.base_scramble_strengths,
            &exec_ctx.actor_st.base_core_strengths,
            &exec_ctx.actor_st.db_opt,
            deact_guard.as_ref(),
            exec_ctx.post_unlock_ops,
        );
    }
    *exec_ctx.spawned_checkpoint_ball = Some(ball_id);
    super::protection::sync_ball_protection_in_actor(
        exec_ctx.ballpark,
        exec_ctx.actor_st,
        ball_id,
    );
    sync_positions_only(exec_ctx);
    exec_ctx.ballpark.current_tick
}

pub(in crate::system_actor) fn handle_tackle_or_damage_command(
    exec_ctx: &mut ActorExecCtx<'_>,
    cmd: SystemCommand,
) -> Option<SystemCommand> {
    match cmd {
        SystemCommand::SpawnStaticBallWithMeta { ball, slim_meta, reply } => {
            if reply.is_closed() {
                return None;
            }
            let tick = spawn_static_ball_with_meta_in_actor(exec_ctx, ball, slim_meta);
            defer_cmd_reply(exec_ctx, reply, Ok(tick));
            None
        }
        SystemCommand::SetWarpScrambleStrength { ball_id, strength, reply } => {
            let res = if exec_ctx.ballpark.set_warp_scramble_strength(ball_id, strength) {
                exec_ctx.actor_st.base_scramble_strengths.insert(ball_id, strength);
                reconcile_and_sync_positions(exec_ctx);
                Ok(exec_ctx.ballpark.current_tick)
            } else {
                Err(format!("Ball {ball_id} not in system or has no combat state"))
            };
            defer_cmd_reply(exec_ctx, reply, res);
            None
        }
        SystemCommand::SetWarpCoreStrength { ball_id, strength, reply } => {
            let res = if exec_ctx.ballpark.set_warp_core_strength(ball_id, strength) {
                exec_ctx.actor_st.base_core_strengths.insert(ball_id, strength);
                reconcile_and_sync_positions(exec_ctx);
                Ok(exec_ctx.ballpark.current_tick)
            } else {
                Err(format!("Ball {ball_id} not in system or has no combat state"))
            };
            defer_cmd_reply(exec_ctx, reply, res);
            None
        }
        SystemCommand::AddWarpBubble { id, position, radius, reply } => {
            exec_ctx.ballpark.add_warp_bubble(id, position, radius);
            defer_reply(exec_ctx.deferred_replies, reply, Ok(exec_ctx.ballpark.current_tick));
            None
        }
        SystemCommand::RemoveWarpBubble { id, reply } => {
            let removed = exec_ctx.ballpark.remove_warp_bubble(id).is_some();
            sync_positions_only(exec_ctx);
            defer_reply(exec_ctx.deferred_replies, reply, removed);
            None
        }
        SystemCommand::ApplyDamage { ball_id, damage, reply } => {
            let out = apply_ball_damage_in_actor(exec_ctx, ball_id, damage);
            defer_barrier_cmd_reply(exec_ctx, reply, out);
            None
        }
        SystemCommand::ApplyTrueDamage { ball_id, amount, reply } => {
            let out = if let Some((applied, destroyed, ball_opt)) =
                exec_ctx.ballpark.apply_true_damage_to_ball(ball_id, amount)
            {
                finish_ball_damage_command(exec_ctx, ball_id, applied, destroyed, ball_opt)
            } else {
                None
            };
            defer_barrier_cmd_reply(exec_ctx, reply, out);
            None
        }
        SystemCommand::SetInterdictionNullified { ball_id, nullified, reply } => {
            defer_reply(exec_ctx.deferred_replies, reply, exec_ctx.ballpark.set_interdiction_nullified(ball_id, nullified));
            None
        }
        SystemCommand::MicroJump { ball_id, distance_meters, reply } => {
            let res = exec_ctx.ballpark.micro_jump(ball_id, distance_meters);
            if res.is_ok() {
                collect_ball_positions_for_post_unlock(
                    exec_ctx.ballpark,
                    &[ball_id],
                    &exec_ctx.actor_st.db_opt,
                    &exec_ctx.actor_st.ball_space_entry_epochs,
                    exec_ctx.post_unlock_ops,
                );
            }
            sync_positions_only(exec_ctx);
            defer_cmd_reply(exec_ctx, reply, res);
            None
        }
        SystemCommand::MicroJumpField { ball_id, distance_meters, field_radius_meters, max_jumped_ships, reply } => {
            let res = exec_ctx.ballpark.micro_jump_field(ball_id, distance_meters, field_radius_meters, max_jumped_ships);
            if let Ok(ref jumped_ids) = res {
                collect_ball_positions_for_post_unlock(
                    exec_ctx.ballpark,
                    jumped_ids,
                    &exec_ctx.actor_st.db_opt,
                    &exec_ctx.actor_st.ball_space_entry_epochs,
                    exec_ctx.post_unlock_ops,
                );
            }
            sync_positions_only(exec_ctx);
            defer_cmd_reply(exec_ctx, reply, res);
            None
        }
        SystemCommand::IsBallScrambled { ball_id, reply } => {
            defer_reply(exec_ctx.deferred_replies, reply, exec_ctx.ballpark.is_ball_scrambled(ball_id));
            None
        }
        SystemCommand::AddInterdictionSphere { id, position, radius, reply } => {
            let ok = exec_ctx.ballpark.add_interdiction_sphere(id, position, radius);
            reconcile_and_sync_positions(exec_ctx);
            defer_cmd_reply(exec_ctx, reply, ok);
            None
        }
        SystemCommand::AddMobileWarpDisruptor { id, position, radius, reply } => {
            let ok = exec_ctx.ballpark.add_mobile_warp_disruptor(id, position, radius);
            reconcile_and_sync_positions(exec_ctx);
            defer_cmd_reply(exec_ctx, reply, ok);
            None
        }
        SystemCommand::ScheduleMobileWarpDisruptor { id, type_id, position, radius, anchoring_delay_s, reply } => {
            let ok = handle_schedule_mobile_warp_disruptor(exec_ctx.ballpark, &mut exec_ctx.actor_st.pending_anchoring_disruptors, id, type_id, position, radius, anchoring_delay_s);
            sync_positions_only(exec_ctx);
            defer_reply(exec_ctx.deferred_replies, reply, ok);
            None
        }
        cmd @ (SystemCommand::ApplyEcmJam { .. }
        | SystemCommand::ApplyEcmJamFrom { .. }
        | SystemCommand::ApplyEcmJamFromModule { .. }) => {
            let (source_id_opt, module_id_opt, target_id, duration_s, reply) = match cmd {
                SystemCommand::ApplyEcmJam { target_id, duration_s, reply } => (None, None, target_id, duration_s, reply),
                SystemCommand::ApplyEcmJamFrom { source_id, target_id, duration_s, reply } => (Some(source_id), None, target_id, duration_s, reply),
                SystemCommand::ApplyEcmJamFromModule { source_id, module_id, target_id, duration_s, reply } => (Some(source_id), Some(module_id), target_id, duration_s, reply),
                _ => unreachable!(),
            };
            let target_ewar_immune = exec_ctx
                .actor_st
                .active_module_cycles
                .iter()
                .any(|c| c.ship_id == target_id && c.self_ewar_immune);
            let exists = exec_ctx.ballpark.combat_states.contains_key(&target_id) && !target_ewar_immune;
            if exists {
                exec_ctx.ballpark.apply_ecm_jam_with_module(source_id_opt, module_id_opt, target_id, duration_s);
                let deact_guard = super::protection::read_deact_hook(exec_ctx);
                on_target_unlocked_in_actor_collecting(
                    exec_ctx.solar_system_id, exec_ctx.ballpark,
                    &mut exec_ctx.actor_st.active_module_cycles,
                    &exec_ctx.actor_st.base_scramble_strengths,
                    &exec_ctx.actor_st.base_core_strengths,
                    &exec_ctx.actor_st.db_opt,
                    target_id,
                    None,
                    deact_guard.as_ref(),
                    exec_ctx.post_unlock_ops,
                );
                sync_positions_only(exec_ctx);
            }
            defer_cmd_reply(exec_ctx, reply, exists);
            None
        }
        SystemCommand::ApplyEcmBurst { source_id, burst_radius_m, jam_strengths, duration_s, roll, ship_eval_overrides, reply } => {
            let jammed = handle_apply_ecm_burst(
                exec_ctx.ballpark,
                &exec_ctx.actor_st.active_module_cycles,
                &exec_ctx.actor_st.sde_opt,
                &exec_ctx.actor_st.mechanic_rng_opt,
                source_id,
                burst_radius_m,
                jam_strengths,
                duration_s,
                roll,
                ship_eval_overrides,
            );
            if !jammed.is_empty() {
                let deact_guard = super::protection::read_deact_hook(exec_ctx);
                for &tid in &jammed {
                    on_target_unlocked_in_actor_collecting(
                        exec_ctx.solar_system_id, exec_ctx.ballpark,
                        &mut exec_ctx.actor_st.active_module_cycles,
                        &exec_ctx.actor_st.base_scramble_strengths,
                        &exec_ctx.actor_st.base_core_strengths,
                        &exec_ctx.actor_st.db_opt,
                        tid,
                        None,
                        deact_guard.as_ref(),
                        exec_ctx.post_unlock_ops,
                    );
                }
                sync_positions_only(exec_ctx);
            }
            defer_cmd_reply(exec_ctx, reply, jammed);
            None
        }
        other => Some(other),
    }
}

pub(in crate::system_actor) fn emit_target_lock_completed_collecting(
    bp: &Ballpark,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    source_id: BallId,
    target_id: BallId,
    lock_hook_enabled: bool,
    post_unlock: &mut super::post_unlock::PostUnlockOps,
) -> Option<CharacterId> {
    let char_id_opt = bp
        .ball_slim_meta
        .get(&source_id)
        .and_then(|m| m.char_id)
        .or_else(|| {
            db_opt.as_ref().and_then(|db| {
                db.try_with_snapshot(|s| {
                    s.characters
                        .values()
                        .find(|c| c.active_ship_id == source_id)
                        .map(|c| c.character_id)
                        .or_else(|| {
                            cycles_runtime_ops::active_pilot_for_structure_in_snap(s, source_id)
                        })
                })
                .flatten()
            })
        });
    let cid = char_id_opt.filter(|&c| c > 0)?;
    if lock_hook_enabled {
        post_unlock.push(super::post_unlock::PostUnlockIntent::TargetLockHook(
            super::post_unlock::DeferredTargetLockHookOp { char_id: cid, target_id },
        ));
    }
    Some(cid)
}

pub(in crate::system_actor) struct TickChargeReservations {
    pub tick_snap_opt: Option<Arc<eve_db::WorldStateSnapshot>>,
    pub virtual_item_deltas: HashMap<i64, i32>,
    pub virtual_crystal_dmg_deltas: HashMap<i64, f64>,
    pub virtual_reloaded_charges: HashMap<(BallId, ItemId, eve_sde::TypeId), i32>,
    pub virtual_overheat_dmg: HashMap<i64, (f64, bool)>,
    pub virtual_paste_used: HashMap<BallId, i32>,
}

impl TickChargeReservations {
    pub(in crate::system_actor) fn begin(
        solar_system_id: SolarSystemId,
        actor_st: &mut SystemActorState,
        completed_seq: &std::sync::atomic::AtomicU64,
    ) -> Self {
        let (tick_snap_opt, virtual_item_deltas, virtual_crystal_dmg_deltas) =
            super::post_unlock::begin_tick_charge_reservations(
                solar_system_id,
                actor_st,
                completed_seq,
            );
        let virtual_reloaded_charges = actor_st.post_unlock_shadows.build_pending_reloaded_charges();
        let virtual_overheat_dmg = actor_st.post_unlock_shadows.build_pending_overheat_dmg();
        Self {
            tick_snap_opt,
            virtual_item_deltas,
            virtual_crystal_dmg_deltas,
            virtual_reloaded_charges,
            virtual_overheat_dmg,
            virtual_paste_used: HashMap::new(),
        }
    }

    fn apply_new_post_unlock_deltas(
        &mut self,
        qty_deltas: &[(i64, i32)],
        crystal_dmg_deltas: &[(i64, f64)],
        reloaded_charge_deltas: &[(BallId, ItemId, eve_sde::TypeId, i32)],
        overheat_dmg_deltas: &[(i64, f64, bool)],
    ) {
        for &(id, dq) in qty_deltas {
            *self.virtual_item_deltas.entry(id).or_insert(0) += dq;
        }
        for &(id, dd) in crystal_dmg_deltas {
            *self.virtual_crystal_dmg_deltas.entry(id).or_insert(0.0) += dd;
        }
        for &(ship_id, mod_id, ammo_tid, dq) in reloaded_charge_deltas {
            *self
                .virtual_reloaded_charges
                .entry((ship_id, mod_id, ammo_tid))
                .or_insert(0) += dq;
        }
        for &(id, dd, burned) in overheat_dmg_deltas {
            let entry = self.virtual_overheat_dmg.entry(id).or_insert((0.0, false));
            entry.0 += dd;
            entry.1 |= burned;
        }
    }
}

/// Processes `TargetLockFailed` and `DestinyEvent::OnTarget` lock completion/loss events from a
/// simulation step, tearing down cycles on lost locks and queuing `PostUnlockIntent::TargetLockHook`
/// so V24 clients receive `OnMultiEvent` (`"add"` / `"otheradd"`) notifications (#1781).
#[allow(clippy::too_many_arguments)]
pub(in crate::system_actor) fn handle_step_target_lock_events_collecting(
    solar_system_id: SolarSystemId,
    ballpark: &mut Ballpark,
    mut active_module_cycles: Option<&mut Vec<ActiveModuleCycle>>,
    base_scramble_strengths: &HashMap<BallId, i32>,
    base_core_strengths: &HashMap<BallId, i32>,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    pending_notifications_opt: Option<
        &dyn AnyRwLock<HashMap<i64, Vec<crate::router::PendingMachoNotification>>>,
    >,
    notify_tx_opt: Option<
        &tokio::sync::broadcast::Sender<(i64, crate::router::PendingMachoNotification)>,
    >,
    deactivation_hook: Option<&ModuleDeactivationHook>,
    lock_hook_enabled: bool,
    events: &[DestinyEvent],
    post_unlock: &mut super::post_unlock::PostUnlockOps,
) -> (Vec<(CharacterId, BallId)>, Vec<(CharacterId, BallId)>) {
    cycles::flush_target_lost_notifications(
        ballpark,
        events,
        db_opt.as_ref(),
        pending_notifications_opt,
        notify_tx_opt,
    );
    let mut lock_completed_events = Vec::new();
    let mut target_lost_events = Vec::new();
    for ev in events {
        if let DestinyEvent::OnTarget {
            mode,
            source_id,
            target_id,
        } = ev
        {
            if mode == "lost" {
                if let Some(cycles_vec) = active_module_cycles.as_deref_mut() {
                    on_target_unlocked_in_actor_collecting(
                        solar_system_id,
                        ballpark,
                        cycles_vec,
                        base_scramble_strengths,
                        base_core_strengths,
                        db_opt,
                        *source_id,
                        Some(*target_id),
                        deactivation_hook,
                        post_unlock,
                    );
                }
            }
            if mode == "locked" || mode == "lost" {
                if let Some(cid) = emit_target_lock_completed_collecting(
                    ballpark,
                    db_opt,
                    *source_id,
                    *target_id,
                    mode == "locked" && lock_hook_enabled,
                    post_unlock,
                ) {
                    if mode == "locked" {
                        lock_completed_events.push((cid, *target_id));
                    } else {
                        target_lost_events.push((cid, *target_id));
                    }
                }
            }
        }
    }
    (lock_completed_events, target_lost_events)
}

/// Steps reloads, guided missiles, active module cycles, hazards, deployables, and destroyed-ball
/// teardown for one simulation tick inside [`ActorExecCtx`] (#1762).
#[allow(clippy::too_many_arguments)]
pub(in crate::system_actor) fn step_actor_combat_and_cycles_tick_collecting(
    exec_ctx: &mut ActorExecCtx<'_>,
    dt_sim: f64,
    tidi: f64,
    completed_sim_steps: u64,
    pre_tick_caps: &HashMap<BallId, (CharacterId, f64)>,
    pre_missile_positions: &HashMap<BallId, (DVec3, DVec3)>,
    reservations: &mut TickChargeReservations,
) {
    let deact_guard = exec_ctx.deactivation_sink_hook.clone();
    super::post_unlock::step_module_reloads_sim_clock_collecting(
        &mut exec_ctx.actor_st.module_reload_sim_remaining,
        Some(&mut exec_ctx.actor_st.module_cooldowns.reload_sim_deadlines),
        &exec_ctx.actor_st.db_opt,
        dt_sim,
        tidi,
        exec_ctx.post_unlock_ops,
    );
    let next_pu_seq = exec_ctx.actor_st.next_post_unlock_seq.saturating_add(1);
    let actions_start = exec_ctx.actor_st.pending_cycle_actions.len();
    let mut missile_destroyed = Vec::new();
    missiles::step_guided_missiles_in_actor(
        exec_ctx.ballpark,
        &mut exec_ctx.actor_st.active_guided_missiles,
        pre_missile_positions,
        &mut exec_ctx.actor_st.rah_incoming_damage,
        &exec_ctx.actor_st.sde_opt,
        &exec_ctx.actor_st.db_opt,
        &mut exec_ctx.actor_st.pending_cycle_actions,
        &mut missile_destroyed,
        Some(exec_ctx.pending_destroyed_actor),
        dt_sim,
        Some((
            &mut exec_ctx.actor_st.post_unlock_shadows.depot_reinforced_until,
            next_pu_seq,
        )),
        exec_ctx.post_unlock_ops,
    );
    let qty_start = exec_ctx.post_unlock_ops.item_qty_deltas.len();
    let dmg_start = exec_ctx.post_unlock_ops.crystal_dmg_deltas.len();
    let reloaded_start = exec_ctx.post_unlock_ops.reloaded_charge_deltas.len();
    let heat_start = exec_ctx.post_unlock_ops.overheat_dmg_deltas.len();
    let mut destroyed_balls = cycles::step_cycles_with_reservations_collecting(
        exec_ctx.solar_system_id,
        exec_ctx.ballpark,
        &mut exec_ctx.actor_st.active_module_cycles,
        &mut exec_ctx.actor_st.pending_anchoring_disruptors,
        &mut exec_ctx.actor_st.active_nanite_repairs,
        &mut exec_ctx.actor_st.ship_rack_heat,
        &mut exec_ctx.actor_st.rah_incoming_damage,
        &exec_ctx.actor_st.base_scramble_strengths,
        &exec_ctx.actor_st.base_core_strengths,
        &exec_ctx.actor_st.sde_opt,
        &exec_ctx.actor_st.db_opt,
        &exec_ctx.actor_st.ball_space_entry_epochs,
        &exec_ctx.actor_st.fit_projections,
        &mut exec_ctx.actor_st.weapon_cycle_start_modules,
        &mut exec_ctx.actor_st.pending_missile_launches,
        &exec_ctx.actor_st.mechanic_rng_opt,
        &mut exec_ctx.actor_st.tactical,
        &mut exec_ctx.actor_st.pending_cycle_actions,
        exec_ctx.actor_st.sim_elapsed_secs,
        dt_sim,
        tidi,
        Some(&mut exec_ctx.actor_st.module_reload_sim_remaining),
        deact_guard.as_ref(),
        Some(exec_ctx.pending_destroyed_actor),
        reservations.tick_snap_opt.clone(),
        reservations.virtual_item_deltas.clone(),
        reservations.virtual_crystal_dmg_deltas.clone(),
        reservations.virtual_reloaded_charges.clone(),
        reservations.virtual_overheat_dmg.clone(),
        &mut reservations.virtual_paste_used,
        Some((&mut exec_ctx.actor_st.post_unlock_shadows, next_pu_seq)),
        exec_ctx.post_unlock_ops,
    );
    reservations.apply_new_post_unlock_deltas(
        &exec_ctx.post_unlock_ops.item_qty_deltas[qty_start..],
        &exec_ctx.post_unlock_ops.crystal_dmg_deltas[dmg_start..],
        &exec_ctx.post_unlock_ops.reloaded_charge_deltas[reloaded_start..],
        &exec_ctx.post_unlock_ops.overheat_dmg_deltas[heat_start..],
    );
    destroyed_balls.extend(missile_destroyed);
    missiles::flush_pending_missile_launches(
        exec_ctx.ballpark,
        &mut exec_ctx.actor_st.pending_missile_launches,
        &mut exec_ctx.actor_st.active_guided_missiles,
        &mut exec_ctx.actor_st.pending_missile_deploy_fx,
        &mut exec_ctx.actor_st.next_missile_ball_id,
        &exec_ctx.actor_st.sde_opt,
    );
    for action in &exec_ctx.actor_st.pending_cycle_actions[actions_start..] {
        if let PendingCycleAction::AutoReloadStarted {
            module_ids,
            sim_deadline_s,
            ..
        } = action
        {
            for &mid in module_ids {
                exec_ctx
                    .actor_st
                    .module_cooldowns
                    .reload_sim_deadlines
                    .insert(
                        mid,
                        super::ModuleReloadSimDeadline {
                            sim_start_s: exec_ctx.actor_st.sim_elapsed_secs,
                            sim_deadline_s: *sim_deadline_s,
                        },
                    );
            }
        }
    }
    cycles::record_player_ship_capacitor_deltas(
        exec_ctx.ballpark,
        pre_tick_caps,
        &mut exec_ctx.actor_st.pending_cycle_actions,
    );
    cycles::flush_pending_cycle_damage_notifications_with_ballpark(
        exec_ctx.ballpark,
        exec_ctx.actor_st.sde_opt.as_deref(),
        exec_ctx.actor_st.db_opt.as_ref(),
        exec_ctx
            .actor_st
            .pending_notifications_opt
            .as_deref()
            .map(|r| r as &dyn AnyRwLock<_>),
        exec_ctx.actor_st.notify_tx_opt.as_ref(),
        &mut exec_ctx.actor_st.pending_cycle_actions,
    );
    for &(target_ball_id, _) in &destroyed_balls {
        if let Some(db) = exec_ctx.actor_st.db_opt.as_ref() {
            super::space_hazard_actor_ops::on_abyssal_room_npc_destroyed_in_ballpark_collecting(
                exec_ctx.ballpark,
                db,
                exec_ctx.solar_system_id,
                target_ball_id,
                exec_ctx.post_unlock_ops,
            );
        }
    }
    let next_pu_seq = exec_ctx.actor_st.next_post_unlock_seq.saturating_add(1);
    for _ in 0..completed_sim_steps {
        for bid in super::space_hazard_actor_ops::step_abyssal_hazards_and_pylons_in_ballpark_for_tick_collecting(
            exec_ctx.ballpark,
            exec_ctx.actor_st.sde_opt.as_deref(),
            exec_ctx.actor_st.db_opt.as_ref(),
            exec_ctx.solar_system_id,
            Some((
                &mut exec_ctx.actor_st.post_unlock_shadows.abyssal_boundary_ticks,
                next_pu_seq,
            )),
            Some((
                &mut exec_ctx.actor_st.post_unlock_shadows.abyssal_active_clouds,
                next_pu_seq,
            )),
            exec_ctx.post_unlock_ops,
        ) {
            destroyed_balls.push((bid, None));
            exec_ctx.pending_destroyed_actor.record_one(bid, None);
        }
        for bid in super::space_hazard_actor_ops::step_proving_grounds_arena_hazards_in_ballpark_for_tick_collecting(
            exec_ctx.ballpark,
            exec_ctx.actor_st.sde_opt.as_deref(),
            exec_ctx.actor_st.db_opt.as_ref(),
            exec_ctx.solar_system_id,
            exec_ctx.actor_st.pending_notifications_opt.as_ref(),
            exec_ctx.actor_st.notify_tx_opt.as_ref(),
            Some((
                &mut exec_ctx.actor_st.post_unlock_shadows.arena_hazard_ticks,
                next_pu_seq,
            )),
            exec_ctx.post_unlock_ops,
        ) {
            destroyed_balls.push((bid, None));
            exec_ctx.pending_destroyed_actor.record_one(bid, None);
        }
        for bid in super::space_hazard_actor_ops::step_zarzakh_gravity_hazard_with_notifications(
            exec_ctx.ballpark,
            exec_ctx.actor_st.sde_opt.as_deref(),
            exec_ctx.actor_st.db_opt.as_ref(),
            exec_ctx.solar_system_id,
            exec_ctx
                .actor_st
                .pending_notifications_opt
                .as_deref()
                .map(|r| r as &dyn AnyRwLock<_>),
            exec_ctx.actor_st.notify_tx_opt.as_ref(),
        ) {
            destroyed_balls.push((bid, None));
            exec_ctx.pending_destroyed_actor.record_one(bid, None);
        }
    }
    {
        let step_now_unix = exec_ctx
            .actor_st
            .db_opt
            .as_ref()
            .map(|db| db.clock().now_unix_secs())
            .unwrap_or(0);
        let next_pu_seq = exec_ctx.actor_st.next_post_unlock_seq.saturating_add(1);
        super::deployables_actor_ops::step_mobile_deployables_in_actor_collecting(
            exec_ctx.ballpark,
            &mut exec_ctx.actor_st.active_module_cycles,
            exec_ctx.mechanic_rng,
            exec_ctx.actor_st.sde_opt.as_deref(),
            exec_ctx.actor_st.db_opt.as_ref(),
            exec_ctx.actor_st.mechanic_rng_opt.as_deref(),
            exec_ctx.solar_system_id,
            dt_sim,
            step_now_unix,
            Some((
                &mut exec_ctx.actor_st.post_unlock_shadows.mmju_spool_fired_at,
                next_pu_seq,
            )),
            Some((
                &mut exec_ctx.actor_st.post_unlock_shadows.observatory_pings_done,
                next_pu_seq,
            )),
            exec_ctx.post_unlock_ops,
        );
        let pre_bosonic_len = destroyed_balls.len();
        cycles_runtime_ops::step_bosonic_doomsday_in_ballpark_collecting(
            exec_ctx.ballpark,
            &mut exec_ctx.actor_st.base_scramble_strengths,
            exec_ctx.actor_st.sde_opt.as_ref(),
            exec_ctx.actor_st.db_opt.as_ref(),
            exec_ctx.solar_system_id,
            step_now_unix,
            &mut destroyed_balls,
            Some((
                &mut exec_ctx
                    .actor_st
                    .post_unlock_shadows
                    .restored_doomsday_cycles,
                &mut exec_ctx
                    .actor_st
                    .post_unlock_shadows
                    .restored_warp_suppressions,
                next_pu_seq,
            )),
            exec_ctx.post_unlock_ops,
        );
        exec_ctx
            .pending_destroyed_actor
            .record_batch(&destroyed_balls[pre_bosonic_len..]);
        if !destroyed_balls.is_empty() {
            let dead_ids: Vec<BallId> = destroyed_balls.iter().map(|&(bid, _)| bid).collect();
            exec_ctx
                .actor_st
                .external_active_modules
                .retain(|(sid, _)| !dead_ids.contains(sid));
            exec_ctx
                .actor_st
                .mining_cycles
                .retain(|_, c| !dead_ids.contains(&c.ship_id));
            for &did in &dead_ids {
                super::tactical_ballpark_helpers::on_probe_ball_removed_in_actor(
                    exec_ctx.ballpark,
                    &mut exec_ctx.actor_st.tactical,
                    did,
                );
                exec_ctx.actor_st.active_drone_miners.remove(&did);
                exec_ctx.actor_st.drone_next_ready_unix.remove(&did);
                super::weapon_effects::clear_removed_ball_weapon_effects_in_state(
                    exec_ctx.actor_st,
                    did,
                );
            }
            cycles::teardown_attacker_locks_and_cycles_for_destroyed_balls_collecting(
                exec_ctx.solar_system_id,
                exec_ctx.ballpark,
                &mut exec_ctx.actor_st.active_module_cycles,
                &exec_ctx.actor_st.base_scramble_strengths,
                &exec_ctx.actor_st.base_core_strengths,
                &exec_ctx.actor_st.db_opt,
                exec_ctx
                    .actor_st
                    .pending_notifications_opt
                    .as_deref()
                    .map(|r| r as &dyn AnyRwLock<_>),
                exec_ctx.actor_st.notify_tx_opt.as_ref(),
                deact_guard.as_ref(),
                &dead_ids,
                exec_ctx.post_unlock_ops,
            );
        }
        snapshot_active_tackle_totals(
            exec_ctx.ballpark,
            &exec_ctx.actor_st.active_module_cycles,
            exec_ctx.last_active_totals,
        );
        reconcile_tackle_and_bubbles_collecting(
            exec_ctx.solar_system_id,
            exec_ctx.ballpark,
            &mut exec_ctx.actor_st.active_module_cycles,
            &exec_ctx.actor_st.base_scramble_strengths,
            &exec_ctx.actor_st.base_core_strengths,
            &exec_ctx.actor_st.db_opt,
            deact_guard.as_ref(),
            exec_ctx.post_unlock_ops,
        );
    }
}

pub(in crate::system_actor) fn execute_pending_step_in_actor(
    exec_ctx: &mut ActorExecCtx<'_>,
    dt: f64,
    step_reply: StepReply,
) -> PendingActorDelivery {
    let raw_tidi = f64::from_bits(
        exec_ctx
            .tidi_factor_bits_actor
            .load(std::sync::atomic::Ordering::Relaxed),
    );
    let tidi = if raw_tidi.is_finite() {
        raw_tidi.clamp(0.10, 1.0)
    } else {
        1.0
    };
    if tidi < 0.999_999 {
        exec_ctx.actor_st.has_tidi_history = true;
    }
    let dt_sim = if dt > 0.0 && dt.is_finite() {
        dt * tidi
    } else {
        dt
    };
    if dt_sim > 0.0 && dt_sim.is_finite() {
        exec_ctx.actor_st.sim_elapsed_secs += dt_sim;
        exec_ctx.sim_elapsed_secs_bits_actor.store(
            exec_ctx.actor_st.sim_elapsed_secs.to_bits(),
            std::sync::atomic::Ordering::Release,
        );
    }
    let now_unix_f64 = exec_ctx
        .actor_st
        .db_opt
        .as_ref()
        .map(|db| db.clock().now_unix_secs() as f64)
        .unwrap_or(0.0);
    if !exec_ctx
        .actor_st
        .module_cooldowns
        .reactivation_cooldowns
        .is_empty()
        && super::ewar_cooldowns::prune_expired_module_cooldowns_in_state(
            &mut exec_ctx.actor_st.module_cooldowns,
            exec_ctx.solar_system_id,
            now_unix_f64,
            exec_ctx.actor_st.sim_elapsed_secs,
            tidi,
            exec_ctx.actor_st.has_tidi_history,
        )
    {
        exec_ctx.actor_st.module_cooldown_checkpoint_dirty = true;
        exec_ctx.actor_st.module_cooldown_checkpoint_seq = exec_ctx
            .actor_st
            .module_cooldown_checkpoint_seq
            .saturating_add(1);
    }
    belts::respawn_due_asteroids_collecting(
        exec_ctx.ballpark,
        &mut exec_ctx.actor_st.asteroids,
        &exec_ctx.actor_st.asteroid_templates,
        &exec_ctx.actor_st.sde_opt,
        &exec_ctx.actor_st.db_opt,
        exec_ctx.post_unlock_ops,
    );
    super::belts::sync_player_slim_items(exec_ctx.ballpark, &exec_ctx.actor_st.db_opt);
    if let Some(db) = exec_ctx.actor_st.db_opt.as_ref() {
        let now_unix = db.clock().now_unix_secs();
        if now_unix > exec_ctx.ballpark.sim_unix_secs {
            exec_ctx.ballpark.sim_unix_secs = now_unix;
        }
        let now_ms = machonet_wallclock_ms(
            db.clock().as_ref(),
            exec_ctx.unrebased_clock_offset_secs_actor,
        );
        if now_ms > 0 {
            let _ = exec_ctx
                .ballpark
                .settle_stargate_activation_transitions(0.0, Some(now_ms));
        }
    }
    let pre_tick_caps =
        cycles::snapshot_player_ship_capacitors(exec_ctx.ballpark, exec_ctx.actor_st.db_opt.as_ref());
    let pre_missile_positions = missiles::snapshot_missile_positions(
        exec_ctx.ballpark,
        &exec_ctx.actor_st.active_guided_missiles,
    );
    let prev_tick = exec_ctx.ballpark.current_tick;
    let mut events = exec_ctx.ballpark.step(dt_sim);
    let completed_sim_steps = exec_ctx.ballpark.current_tick.saturating_sub(prev_tick);
    missiles::flush_pending_missile_deploy_fx(
        exec_ctx.ballpark,
        &mut exec_ctx.actor_st.pending_missile_deploy_fx,
    );
    let landed_warps = celestials::collect_landed_warp_positions(exec_ctx.ballpark, &events);
    collect_landed_warps_for_post_unlock_with_in_flight(
        exec_ctx.ballpark,
        &events,
        &exec_ctx.actor_st.db_opt,
        &exec_ctx.actor_st.ball_space_entry_epochs,
        exec_ctx.post_unlock_in_flight_actor.load(std::sync::atomic::Ordering::Acquire) > 0
            || !exec_ctx.post_unlock_ops.is_empty(),
        exec_ctx.post_unlock_ops,
    );
    let post_warp_events = {
        let mut pctx = super::protection::ActorProtectionMutCtx::from_exec_ctx(exec_ctx);
        celestials::apply_pending_post_warp_actions_in_step(&mut pctx, &events)
    };
    celestials::clear_landed_warp_tracking_from_events(
        exec_ctx.ballpark,
        &events,
        &mut exec_ctx.actor_st.warp_state,
    );
    events.extend(post_warp_events);
    let lock_hook_enabled = exec_ctx
        .target_lock_completed_hook_actor
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .is_some();
    let deact_guard = exec_ctx.deactivation_sink_hook.clone();
    let (lock_completed_events, target_lost_events) = handle_step_target_lock_events_collecting(
        exec_ctx.solar_system_id,
        exec_ctx.ballpark,
        Some(&mut exec_ctx.actor_st.active_module_cycles),
        &exec_ctx.actor_st.base_scramble_strengths,
        &exec_ctx.actor_st.base_core_strengths,
        &exec_ctx.actor_st.db_opt,
        exec_ctx
            .actor_st
            .pending_notifications_opt
            .as_deref()
            .map(|r| r as &dyn AnyRwLock<_>),
        exec_ctx.actor_st.notify_tx_opt.as_ref(),
        deact_guard.as_ref(),
        lock_hook_enabled,
        &events,
        exec_ctx.post_unlock_ops,
    );
    let mut reservations = TickChargeReservations::begin(
        exec_ctx.solar_system_id,
        exec_ctx.actor_st,
        exec_ctx.completed_post_unlock_seq_actor,
    );
    step_actor_combat_and_cycles_tick_collecting(
        exec_ctx,
        dt_sim,
        tidi,
        completed_sim_steps,
        &pre_tick_caps,
        &pre_missile_positions,
        &mut reservations,
    );
    let cycle_actions = exec_ctx.actor_st.pending_cycle_actions.clone();
    super::protection::sync_all_protection_registry_in_actor(exec_ctx.ballpark, exec_ctx.actor_st);
    sync_ball_positions(
        exec_ctx.ballpark,
        exec_ctx.ball_positions_actor,
        exec_ctx.scrambled_balls_actor,
    );
    super::protection::sync_active_module_ships_cache(
        &exec_ctx.actor_st.active_module_cycles,
        &exec_ctx.actor_st.external_active_modules,
        exec_ctx.active_module_ships_actor,
    );
    let current_tick = exec_ctx.ballpark.current_tick;
    let has_subscribers = exec_ctx.event_tx_actor.receiver_count() > 0;
    let has_pending_destiny_updates = !events.is_empty()
        || !exec_ctx.ballpark.pending_events.is_empty()
        || exec_ctx
            .ballpark
            .observer_events
            .values()
            .any(|evs| !evs.is_empty());
    let should_emit_broadcast = matches!(step_reply, StepReply::Full(_))
        || (has_subscribers && (completed_sim_steps > 0 || has_pending_destiny_updates));
    let broadcast_opt = if should_emit_broadcast {
        let fx_floor = exec_ctx
            .last_visible_stamp_actor
            .load(std::sync::atomic::Ordering::Acquire)
            .max(
                exec_ctx
                    .last_fx_stamp_actor
                    .load(std::sync::atomic::Ordering::Acquire),
            ) as u32;
        let mut broadcast = belts::build_tick_broadcast_with_fx_floor(
            exec_ctx.solar_system_id,
            exec_ctx.ballpark,
            events,
            fx_floor,
            Some(exec_ctx.last_visible_stamp_actor),
            Some(exec_ctx.last_fx_stamp_actor),
        );
        celestials::record_warp_stops_from_events_in_map(
            &broadcast.events,
            exec_ctx.warp_stopped_at_actor,
        );
        if has_subscribers {
            send_tick_broadcast_sequenced(
                exec_ctx.event_tx_actor,
                exec_ctx.broadcast_seq_gate_actor,
                &mut broadcast,
            );
        }
        Some(broadcast)
    } else {
        celestials::record_warp_stops_from_events_in_map(
            &events,
            exec_ctx.warp_stopped_at_actor,
        );
        celestials::record_warp_stops_from_events_in_map(
            &exec_ctx.ballpark.pending_events,
            exec_ctx.warp_stopped_at_actor,
        );
        belts::drain_tick_events_without_encode(exec_ctx.ballpark);
        None
    };
    let condition_checkpoint = if is_condition_checkpoint_tick(exec_ctx.solar_system_id, current_tick)
    {
        Some(celestials::collect_dirty_condition_checkpoint_entries(
            exec_ctx.actor_st,
            exec_ctx.ballpark,
        ))
    } else {
        celestials::collect_immediate_armor_hull_checkpoint_entries(
            exec_ctx.actor_st,
            exec_ctx.ballpark,
        )
    };
    if let Some(ref entries) = condition_checkpoint {
        if !entries.is_empty() && exec_ctx.actor_st.db_opt.is_some() {
            exec_ctx.post_unlock_ops.push(
                super::post_unlock::PostUnlockIntent::ConditionCheckpoint {
                    solar_system_id: exec_ctx.solar_system_id,
                    entries: entries.clone(),
                    written_out: None,
                },
            );
        }
    }
    let fighter_checkpoint =
        if is_condition_checkpoint_tick(exec_ctx.solar_system_id, current_tick) {
            exec_ctx.actor_st.take_fighter_checkpoint_snapshot()
        } else {
            None
        };
    celestials::update_system_hibernation_flag(
        exec_ctx.actor_st,
        exec_ctx.ballpark,
        has_subscribers as usize,
    );
    let (step_destroyed_balls, destroyed_lease) =
        exec_ctx.pending_destroyed_actor.checkout_for_step();
    let step_out = StepOutput {
        solar_system_id: exec_ctx.solar_system_id,
        tick: current_tick,
        dt_sim,
        landed_warps,
        destroyed_balls: step_destroyed_balls,
        destroyed_lease,
        lock_completed_events,
        target_lost_events,
        cycle_actions,
        condition_checkpoint,
        fighter_checkpoint,
        broadcast: broadcast_opt,
        has_post_unlock_work: !exec_ctx.post_unlock_ops.is_empty(),
    };
    PendingActorDelivery::Step(step_reply, step_out)
}

#[cfg(test)]
#[path = "cycles_tackle_tests.rs"]
mod cycles_tackle_tests;
