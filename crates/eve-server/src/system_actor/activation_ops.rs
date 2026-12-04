//! Atomic module activation, fit projection, and movement/protection actor command handlers (`#1486`).

#![forbid(unsafe_code)]

use super::cycles_tackle::{
    handle_add_module_cycle_with_options_collecting,
    reconcile_module_cycle_before_activate_in_actor_collecting,
};
use super::protection::{
    break_protection_in_actor, is_ship_actively_cloaked_in_actor, sync_ball_protection_in_actor,
};
use super::*;
use eve_destiny::{BallId, Ballpark, DestinyEvent, MovementMode};
use eve_sde::SolarSystemId;
use glam::DVec3;
use std::collections::HashMap;
use std::sync::Arc;

/// Atomically reconciles expired module state, validates warp/cloak/cap/tackle preconditions,
/// commits `request.cycle`, and breaks protection in a single actor turn (`#1486`).
pub(in crate::system_actor) fn handle_activate_module_cycle_atomic(
    exec_ctx: &mut ActorExecCtx<'_>,
    mut request: AtomicActivateCycleRequest,
) -> Result<AtomicActivateCycleOutcome, String> {
    let ship_id = request.cycle.ship_id;
    let module_id = request.cycle.module_id;
    let ball_in_space = exec_ctx.ballpark.balls.contains_key(&ship_id);
    if request.require_ball_in_space && !ball_in_space {
        return Err(format!("Ship {ship_id} is not in space"));
    }

    let deact_guard = super::protection::read_deact_hook(exec_ctx);

    let (_existing_info, cleaned_stale) = reconcile_module_cycle_before_activate_in_actor_collecting(
        exec_ctx.solar_system_id,
        exec_ctx.ballpark,
        &mut exec_ctx.actor_st.active_module_cycles,
        &exec_ctx.actor_st.base_scramble_strengths,
        &exec_ctx.actor_st.base_core_strengths,
        &exec_ctx.actor_st.sde_opt,
        &exec_ctx.actor_st.db_opt,
        deact_guard.as_ref(),
        ship_id,
        module_id,
        request.real_now_unix,
        exec_ctx.post_unlock_ops,
    );
    if cleaned_stale {
        super::protection::sync_active_ships_cache(exec_ctx);
        if ball_in_space {
            sync_ball_protection_in_actor(exec_ctx.ballpark, exec_ctx.actor_st, ship_id);
        }
    }

    if ball_in_space {
        // Interdiction nullifiers must activate before warp tunnel entry (`Aligning`), because
        // bubble interception already locks at `Aligning -> Accelerating` (`R1454-04`).
        validate_activation_warp_and_cloak(
            exec_ctx,
            ship_id,
            request.allow_while_warping,
            request.allow_while_cloaked,
        )?;
    }

    cycles_tackle::validate_add_module_cycle_preconditions(
        exec_ctx.ballpark,
        &exec_ctx.actor_st.active_module_cycles,
        Some(&exec_ctx.actor_st.combat_baseline_provenance),
        &mut request.cycle,
        request.replace_existing_cycle,
    )?;

    let is_activating_cloak = super::protection::is_cloak_cycle(&request.cycle);
    let mut protection_events = if request.break_protection && ball_in_space && is_activating_cloak {
        // Break any pre-existing gate cloak / invulnerability BEFORE adding a cloak cycle so
        // `deactivate_cloak` clears only prior gate cloak and preserves the new cloak multiplier (`#1486`).
        break_protection_in_actor(
            exec_ctx,
            ship_id,
            Some(request.char_id),
            request.break_reason,
            request.real_now_unix,
            None,
        )
    } else {
        ProtectionBreakEvents {
            sim_elapsed_secs: exec_ctx.actor_st.sim_elapsed_secs,
            ..Default::default()
        }
    };

    let pre_snap = (request.break_protection && ball_in_space && !is_activating_cloak)
        .then(|| {
            exec_ctx
                .ballpark
                .combat_states
                .get(&ship_id)
                .map(|cs| cs.protection_snapshot())
        })
        .flatten();

    if request.cycle.origin_scene_epoch.is_none() {
        request.cycle.origin_scene_epoch = resolve_active_cycle_origin_epoch(
            exec_ctx.ballpark,
            &exec_ctx.actor_st.db_opt,
            ship_id,
            Some(request.char_id),
        );
    }

    let (target_cap_drained, target_shield_boosted) = handle_add_module_cycle_with_options_collecting(
        exec_ctx.solar_system_id,
        exec_ctx.ballpark,
        &mut exec_ctx.actor_st.active_module_cycles,
        &mut exec_ctx.actor_st.base_scramble_strengths,
        &mut exec_ctx.actor_st.base_core_strengths,
        &exec_ctx.actor_st.sde_opt,
        &exec_ctx.actor_st.db_opt,
        deact_guard.as_ref(),
        request.cycle,
        false,
        request.replace_existing_cycle,
        Some(&mut exec_ctx.actor_st.combat_baseline_provenance),
        exec_ctx.post_unlock_ops,
    )?;
    exec_ctx
        .actor_st
        .weapon_cycle_start_modules
        .remove(&(ship_id, module_id));

    if request.break_protection && ball_in_space && !is_activating_cloak {
        protection_events = break_protection_in_actor(
            exec_ctx,
            ship_id,
            Some(request.char_id),
            request.break_reason,
            request.real_now_unix,
            pre_snap,
        );
    } else if ball_in_space {
        sync_ball_protection_in_actor(exec_ctx.ballpark, exec_ctx.actor_st, ship_id);
    }

    super::protection::snapshot_tackle_totals_in_actor(exec_ctx);
    super::protection::sync_positions_and_active_ships(exec_ctx);

    let capacitor_after = exec_ctx
        .ballpark
        .combat_states
        .get(&ship_id)
        .map(|cs| cs.capacitor)
        .unwrap_or(0.0);

    Ok(AtomicActivateCycleOutcome {
        protection_events,
        capacitor_after,
        target_cap_drained,
        target_shield_boosted,
    })
}

fn resolve_active_cycle_origin_epoch(
    ballpark: &Ballpark,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    ship_id: BallId,
    char_id_hint: Option<CharacterId>,
) -> Option<u64> {
    let db = db_opt.as_ref()?;
    let slim_meta = ballpark.ball_slim_meta.get(&ship_id);
    if char_id_hint.is_none()
        && slim_meta.is_some_and(|m| m.char_id.is_none() && m.category_id != 0 && m.category_id != 6)
    {
        return None;
    }
    let hint_cid = char_id_hint
        .or_else(|| slim_meta.and_then(|m| m.char_id))
        .filter(|&cid| cid > 0);
    let (cid, uid) = db.with_snapshot(|snap| {
        if let Some(cid) = hint_cid {
            snap.characters.get(&cid).map(|c| (c.character_id, c.user_id))
        } else {
            snap.characters
                .values()
                .find(|c| c.active_ship_id == ship_id)
                .map(|c| (c.character_id, c.user_id))
        }
    })?;
    db.active_scene_epoch_for_char_and_user(cid, uid)
}

/// Applies an immutable [`eve_dogma::FitProjection`] onto `ship_id` inside the system actor,
/// enforcing monotonic [`eve_dogma::FitRev`] ordering and recomputing derived `Ball` / `CombatState`
/// attributes from the new baselines without overwriting actor-managed multipliers (`#922`, `#834`).
#[cfg(test)]
pub(crate) fn apply_fit_projection_in_actor(
    ballpark: &mut Ballpark,
    fit_projections: &mut HashMap<BallId, eve_dogma::FitProjection>,
    ship_id: BallId,
    projection: eve_dogma::FitProjection,
) -> bool {
    let mut empty_cycles = Vec::new();
    let (empty_scram, empty_core) = (HashMap::new(), HashMap::new());
    let mut empty_prov = HashMap::new();
    apply_fit_projection_with_cycles_in_actor_collecting(
        ballpark.solar_system_id,
        ballpark,
        fit_projections,
        &mut empty_prov,
        &mut empty_cycles,
        &empty_scram,
        &empty_core,
        &None,
        None,
        ship_id,
        projection,
        &mut post_unlock::PostUnlockOps::default(),
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_fit_projection_with_cycles_in_actor(
    solar_system_id: SolarSystemId,
    ballpark: &mut Ballpark,
    fit_projections: &mut HashMap<BallId, eve_dogma::FitProjection>,
    active_module_cycles: &mut Vec<ActiveModuleCycle>,
    base_scramble_strengths: &HashMap<BallId, i32>,
    base_core_strengths: &HashMap<BallId, i32>,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    deactivation_hook: Option<&ModuleDeactivationHook>,
    ship_id: BallId,
    projection: eve_dogma::FitProjection,
) -> bool {
    let mut empty_prov = HashMap::new();
    let mut ops = post_unlock::PostUnlockOps::default();
    let applied = apply_fit_projection_with_cycles_in_actor_collecting(
        solar_system_id,
        ballpark,
        fit_projections,
        &mut empty_prov,
        active_module_cycles,
        base_scramble_strengths,
        base_core_strengths,
        db_opt,
        deactivation_hook,
        ship_id,
        projection,
        &mut ops,
    );
    if !ops.is_empty() {
        let _ = post_unlock::execute_post_unlock_ops(db_opt.as_ref(), None, ops, deactivation_hook, None);
    }
    applied
}

/// Applies an immutable [`eve_dogma::FitProjection`] onto `ship_id` inside the system actor,
/// re-syncs active cycles whose overload state just converged via `SyncOverloadState` or whose
/// active propulsion projection matches `(module_id, is_overloaded)`, and reconciles ship
/// kinematics (`prop_velocity_multiplier`, `Ball::max_velocity`, `Ball::mass`, `signature_radius`)
/// (`#922`, `#1364`, `RT-44`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_fit_projection_with_cycles_in_actor_collecting(
    solar_system_id: SolarSystemId,
    ballpark: &mut Ballpark,
    fit_projections: &mut HashMap<BallId, eve_dogma::FitProjection>,
    baseline_provenance: &mut HashMap<BallId, CombatBaselineProvenance>,
    active_module_cycles: &mut Vec<ActiveModuleCycle>,
    base_scramble_strengths: &HashMap<BallId, i32>,
    base_core_strengths: &HashMap<BallId, i32>,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    deactivation_hook: Option<&ModuleDeactivationHook>,
    ship_id: BallId,
    projection: eve_dogma::FitProjection,
    post_unlock: &mut post_unlock::PostUnlockOps,
) -> bool {
    if fit_projections.get(&ship_id).is_some_and(|cur| projection.rev < cur.rev) {
        return false;
    }
    let prev_proj = fit_projections.get(&ship_id).cloned();
    let hull_changed = prev_proj.as_ref().is_some_and(|p| p.ship_type_id != projection.ship_type_id);
    let baseline = projection.baseline;
    fit_projections.insert(ship_id, projection);
    let shield_boost_mult = {
        let Some(cs) = ballpark.combat_states.get_mut(&ship_id) else { return false; };
        let prov = baseline_provenance.entry(ship_id).or_default();
        if hull_changed {
            *prov = CombatBaselineProvenance::default();
        }
        let shield_regen_disabled = cs.shield_recharge_time_ms <= 0.0 || cs.shield_recharge_time_ms >= 1.0e12;
        let cap_regen_disabled = cs.capacitor_recharge_time_ms <= 0.0
            || cs.base_capacitor_recharge_time_ms.is_some_and(|b| b <= 0.0)
            || cs.capacitor_recharge_time_ms >= 1.0e12;
        let prev_b = prev_proj.as_ref().map(|p| p.baseline);
        let sig_unscaled = cs.signature_radius / sig_mult_product(cs);
        let shield_unscaled = cs.max_shield_hp / cs.env_max_shield_multiplier.unwrap_or(1.0).max(1e-6);
        let armor_unscaled = cs.max_armor_hp / cs.env_max_armor_multiplier.unwrap_or(1.0).max(1e-6);
        let cap_unscaled = cs.max_capacitor / cs.env_max_cap_multiplier.unwrap_or(1.0).max(1e-6);
        let cap_rech_unscaled =
            cs.capacitor_recharge_time_ms / cs.cloud_cap_recharge_multiplier.unwrap_or(1.0).max(1e-6);
        apply_provenance_baseline_opt(&mut cs.base_max_velocity, 0.0, &mut prov.max_velocity, prev_b.map(|b| b.max_velocity), Some(baseline.max_velocity), 0.0);
        apply_provenance_baseline_opt(&mut cs.base_mass, 0.0, &mut prov.mass, prev_b.map(|b| b.mass), Some(baseline.mass), 1.0);
        apply_provenance_baseline_opt(&mut cs.base_inertia, 0.0, &mut prov.inertia, prev_b.map(|b| b.agility), Some(baseline.agility), 0.001);
        apply_provenance_baseline_opt(&mut cs.base_signature_radius, sig_unscaled, &mut prov.signature_radius, prev_b.map(|b| b.signature_radius), Some(baseline.signature_radius), 0.0);
        if !shield_regen_disabled {
            apply_provenance_baseline_opt(&mut cs.base_max_shield_hp, shield_unscaled, &mut prov.max_shield_hp, prev_b.map(|b| b.max_shield_hp), Some(baseline.max_shield_hp), 0.0);
            apply_provenance_baseline_opt(&mut cs.base_max_armor_hp, armor_unscaled, &mut prov.max_armor_hp, prev_b.map(|b| b.max_armor_hp), Some(baseline.max_armor_hp), 0.0);
            apply_provenance_baseline_opt(&mut cs.base_max_structure_hp, cs.max_structure_hp, &mut prov.max_structure_hp, prev_b.map(|b| b.max_structure_hp), Some(baseline.max_structure_hp), 0.0);
            cs.shield_recharge_time_ms = baseline.shield_recharge_time_ms.max(1.0);
        }
        if !cap_regen_disabled {
            let cap_floor = if hull_changed { cs.capacitor.max(0.0) } else { 0.0 };
            apply_provenance_baseline_opt(&mut cs.base_max_capacitor, cap_unscaled, &mut prov.max_capacitor, prev_b.map(|b| b.max_capacitor), Some(baseline.max_capacitor), cap_floor);
            if hull_changed && cap_floor > baseline.max_capacitor.max(0.0) + 1e-6 {
                // Hull swap floored `base_max_capacitor` above `baseline.max_capacitor` to preserve
                // existing capacitor energy; shield it from equal-fit refits until a fit delta or
                // subsequent hull change overrides it.
                prov.max_capacitor = BaselineProvenance::ExternalOverride;
            }
            apply_provenance_baseline_opt(&mut cs.base_capacitor_recharge_time_ms, cap_rech_unscaled, &mut prov.capacitor_recharge_time_ms, prev_b.map(|b| b.capacitor_recharge_time_ms), Some(baseline.capacitor_recharge_time_ms), 1.0);
        }
        cs.base_shield_resonance = Some(baseline.shield_resonance);
        cs.base_armor_resonance = Some(baseline.armor_resonance);
        cs.base_structure_resonance = Some(baseline.structure_resonance);
        cs.shield_boost_multiplier
    };

    let mut synced_any_cycle = false;
    if let Some(new_proj) = fit_projections.get(&ship_id) {
        for cycle in active_module_cycles.iter_mut().filter(|c| c.ship_id == ship_id) {
            let overload_synced = prev_proj.as_ref().and_then(|p| p.modules.get(&cycle.module_id)).is_some_and(|old_cp| old_cp.is_overloaded != cycle.is_overloaded)
                && new_proj.modules.get(&cycle.module_id).is_some_and(|new_cp| new_cp.is_overloaded == cycle.is_overloaded);
            let active_prop_matches = new_proj.propulsion.as_ref().is_some_and(|prop| prop.module_id == cycle.module_id && prop.is_overloaded == cycle.is_overloaded);
            if (overload_synced || active_prop_matches) && cycles::sync_cycle_from_fit_projection_with_shield_boost_mult(cycle, fit_projections, shield_boost_mult) {
                synced_any_cycle = true;
            }
        }
    }

    if synced_any_cycle {
        cycles_tackle::reconcile_tackle_and_bubbles_collecting(
            solar_system_id, ballpark, active_module_cycles, base_scramble_strengths, base_core_strengths, db_opt, deactivation_hook, post_unlock,
        );
    }
    ballpark.recompute_ball_attributes(ship_id);
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_set_movement_mode_command(
    solar_system_id: SolarSystemId,
    ballpark: &mut Ballpark,
    ball_id: BallId,
    mode: MovementMode,
    provenance: Option<WarpProvenance>,
    active_module_cycles: &mut Vec<ActiveModuleCycle>,
    base_scramble_strengths: &mut HashMap<BallId, i32>,
    base_core_strengths: &mut HashMap<BallId, i32>,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    deactivation_sink_hook: &Option<ModuleDeactivationHook>,
    pending_notifications_opt: &Option<
        Arc<RankedRwLock<HashMap<i64, Vec<crate::router::PendingMachoNotification>>, RANK_LEAF>>,
    >,
    notify_tx_opt: &Option<
        tokio::sync::broadcast::Sender<(i64, crate::router::PendingMachoNotification)>,
    >,
    ball_positions_actor: &Arc<BallPositionSyncCache>,
    scrambled_balls_actor: &Arc<RankedRwLock<std::collections::HashSet<BallId>, RANK_LEAF>>,
    ball_space_entry_epochs: &HashMap<BallId, u64>,
    warp_state: &mut ActorWarpState,
    post_unlock: &mut post_unlock::PostUnlockOps,
) -> Result<u64, String> {
    if !ballpark.balls.contains_key(&ball_id) {
        return Err(format!("Ball {ball_id} not in system {solar_system_id}"));
    }
    let is_stop = matches!(mode, MovementMode::Stop);
    let is_warp = matches!(mode, MovementMode::Warp { .. });
    let was_warping = matches!(
        ballpark.balls.get(&ball_id).map(|b| &b.mode),
        Some(MovementMode::Warp { .. })
    );
    let pre_ev_len = ballpark.pending_events.len();
    let read_hook = || deactivation_sink_hook.clone();
    match ballpark.set_mode(ball_id, mode) {
        Ok(()) => {
            if ballpark.pending_events.len() > pre_ev_len {
                let new_evs: Vec<DestinyEvent> = ballpark.pending_events[pre_ev_len..].to_vec();
                let deact_guard = read_hook();
                for ev in &new_evs {
                    if let DestinyEvent::OnTarget { mode: m, source_id, target_id } = ev {
                        if m == "lost" {
                            cycles_tackle::on_target_unlocked_in_actor_collecting(
                                solar_system_id, ballpark, active_module_cycles, base_scramble_strengths,
                                base_core_strengths, db_opt, *source_id, Some(*target_id), deact_guard.as_ref(), post_unlock,
                            );
                        }
                    }
                }
                cycles::flush_target_lost_notifications(
                    ballpark, &new_evs, db_opt.as_ref(),
                    pending_notifications_opt.as_deref().map(|r| r as &dyn AnyRwLock<_>), notify_tx_opt.as_ref(),
                );
                let mut idx = pre_ev_len;
                while idx < ballpark.pending_events.len() {
                    let drop_ev = matches!(&ballpark.pending_events[idx], DestinyEvent::TargetLockFailed { .. })
                        || matches!(&ballpark.pending_events[idx], DestinyEvent::OnTarget { mode, .. } if mode == "lost");
                    if drop_ev {
                        ballpark.pending_events.remove(idx);
                    } else {
                        idx += 1;
                    }
                }
            }
            if is_stop && active_module_cycles.iter().any(|c| c.ship_id == ball_id) {
                let deact_guard = read_hook();
                cycles_tackle::reconcile_tackle_and_bubbles_collecting(
                    solar_system_id,
                    ballpark,
                    active_module_cycles,
                    base_scramble_strengths,
                    base_core_strengths,
                    db_opt,
                    deact_guard.as_ref(),
                    post_unlock,
                );
                sync_ball_positions(ballpark, ball_positions_actor, scrambled_balls_actor);
            }
            if is_warp {
                warp_state.pending_post_warp_actions.remove(&ball_id);
                if let Some(prov) = provenance {
                    if !matches!(prov, WarpProvenance::DisconnectedEmergencyWarp) {
                        if let Some(cs) = ballpark.combat_states.get_mut(&ball_id) {
                            cs.is_emergency_warping = false;
                        }
                    } else {
                        warp_state.clear_ball(ball_id, false);
                    }
                    warp_state.provenance.insert(ball_id, prov);
                    warp_state.pending_warp_finished.remove(&ball_id);
                } else {
                    warp_state.provenance.remove(&ball_id);
                }
            } else {
                warp_state.clear_ball(ball_id, was_warping);
            }
            collect_ball_positions_for_post_unlock(
                ballpark,
                &[ball_id],
                db_opt,
                ball_space_entry_epochs,
                post_unlock,
            );
            Ok(ballpark.current_tick)
        }
        Err(e) => Err(e),
    }
}

fn run_set_movement_mode_from_ctx(
    exec_ctx: &mut ActorExecCtx<'_>,
    ball_id: BallId,
    mode: MovementMode,
    provenance: Option<WarpProvenance>,
) -> Result<u64, String> {
    apply_set_movement_mode_command(
        exec_ctx.solar_system_id,
        exec_ctx.ballpark,
        ball_id,
        mode,
        provenance,
        &mut exec_ctx.actor_st.active_module_cycles,
        &mut exec_ctx.actor_st.base_scramble_strengths,
        &mut exec_ctx.actor_st.base_core_strengths,
        &exec_ctx.actor_st.db_opt,
        exec_ctx.deactivation_sink_hook,
        &exec_ctx.actor_st.pending_notifications_opt,
        &exec_ctx.actor_st.notify_tx_opt,
        exec_ctx.ball_positions_actor,
        exec_ctx.scrambled_balls_actor,
        &exec_ctx.actor_st.ball_space_entry_epochs,
        &mut exec_ctx.actor_st.warp_state,
        exec_ctx.post_unlock_ops,
    )
}

fn run_movement_breaking_protection(
    exec_ctx: &mut ActorExecCtx<'_>,
    ball_id: BallId,
    char_id: Option<CharacterId>,
    reason: ProtectionBreakReason,
    real_now_unix: u64,
    op: impl FnOnce(&mut ActorExecCtx<'_>) -> Result<u64, String>,
) -> Result<(u64, ProtectionBreakEvents), String> {
    let pre_snap = exec_ctx
        .ballpark
        .combat_states
        .get(&ball_id)
        .map(|cs| cs.protection_snapshot());
    let tick = op(exec_ctx)?;
    Ok((
        tick,
        break_protection_in_actor(
            exec_ctx,
            ball_id,
            char_id,
            reason,
            real_now_unix,
            pre_snap,
        ),
    ))
}

/// Applies `ballpark.set_speed_fraction` inside the actor and surfaces structured warp/immobility/missing-ball errors.
pub(in crate::system_actor) fn apply_set_speed_fraction_in_actor(
    exec_ctx: &mut ActorExecCtx<'_>,
    ball_id: BallId,
    fraction: f64,
) -> Result<u64, String> {
    if exec_ctx.ballpark.set_speed_fraction(ball_id, fraction) {
        sync_ball_protection_in_actor(exec_ctx.ballpark, exec_ctx.actor_st, ball_id);
        return Ok(exec_ctx.ballpark.current_tick);
    }
    if let Some(ball) = exec_ctx.ballpark.balls.get(&ball_id) {
        if matches!(
            ball.mode,
            MovementMode::Warp { phase, .. } if phase != eve_destiny::WarpPhase::Aligning
        ) {
            return Err(format!(
                "ShipAlreadyInWarp: Cannot change speed fraction while ball {ball_id} is in active warp"
            ));
        }
        return Err(format!(
            "DestinyCommandFailed: Ball {ball_id} cannot change speed fraction to {fraction}"
        ));
    }
    Err(format!("Ball {ball_id} not in system {}", exec_ctx.solar_system_id))
}

fn sig_mult_product(cs: &eve_destiny::CombatState) -> f64 {
    (cs.module_sig_multiplier
        * cs.mjfg_sig_multiplier.unwrap_or(1.0)
        * cs.tp_sig_multiplier.unwrap_or(1.0)
        * cs.external_sig_multiplier.unwrap_or(1.0)
        * cs.cloud_sig_multiplier.unwrap_or(1.0)
        * cs.env_sig_multiplier.unwrap_or(1.0))
    .max(1e-6)
}

pub(in crate::system_actor) fn scaled_combat_floor(
    base: f64,
    mult: f64,
    floor: f64,
    zero_stays_zero: bool,
) -> f64 {
    if zero_stays_zero && base <= 0.0 {
        0.0
    } else {
        (base * mult).max(floor)
    }
}

fn unscaled_baseline_changed(
    prev_val: f64,
    prev_base: Option<f64>,
    prev_mult: f64,
    next_val: f64,
    next_base: Option<f64>,
    next_mult: f64,
    recompute_floor: f64,
    zero_stays_zero: bool,
) -> bool {
    let prev_eff_base = prev_base.unwrap_or_else(|| prev_val / prev_mult.max(1e-6));
    let expected_next = scaled_combat_floor(prev_eff_base, next_mult, recompute_floor, zero_stays_zero);
    match (prev_base, next_base) {
        (None, Some(nb)) => {
            // Ignore automatic `recompute_combat_attributes` baseline capture when `base_*`
            // merely records the pre-existing unscaled value `prev_val / prev_mult`.
            (nb - prev_eff_base).abs() > 1e-6
        }
        (Some(pb), Some(nb)) => {
            if (pb - nb).abs() > 1e-6 {
                return true;
            }
            (next_val - prev_val).abs() > 1e-6 && (next_val - expected_next).abs() > 1e-6
        }
        (Some(_), None) => true,
        (None, None) => {
            (next_val - prev_val).abs() > 1e-6 && (next_val - expected_next).abs() > 1e-6
        }
    }
}

fn kinematic_baseline_changed(
    prev_base: Option<f64>,
    next_base: Option<f64>,
    ball_val_opt: Option<f64>,
) -> bool {
    match (prev_base, next_base) {
        // Automatic `capture_missing_baselines(&ball)` or Abyssal lazy hydration when `base_*`
        // was `None` records the ball's existing unscaled kinematic value, not an external override.
        (None, Some(nb)) => ball_val_opt.is_none_or(|bv| (nb - bv).abs() > 1e-6),
        (Some(pb), Some(nb)) => (pb - nb).abs() > 1e-6,
        (Some(_), None) => true,
        (None, None) => false,
    }
}

fn is_default_combat_baselines(cs: &eve_destiny::CombatState) -> bool {
    let def = eve_destiny::CombatState::default();
    cs.base_max_velocity.is_none()
        && cs.base_mass.is_none()
        && cs.base_inertia.is_none()
        && cs.base_signature_radius.is_none()
        && cs.base_max_shield_hp.is_none()
        && cs.base_max_armor_hp.is_none()
        && cs.base_max_structure_hp.is_none()
        && cs.base_max_capacitor.is_none()
        && cs.base_capacitor_recharge_time_ms.is_none()
        && (cs.signature_radius - def.signature_radius).abs() <= 1e-6
        && (cs.max_shield_hp - def.max_shield_hp).abs() <= 1e-6
        && (cs.max_armor_hp - def.max_armor_hp).abs() <= 1e-6
        && (cs.max_structure_hp - def.max_structure_hp).abs() <= 1e-6
        && (cs.max_capacitor - def.max_capacitor).abs() <= 1e-6
        && (cs.capacitor_recharge_time_ms - def.capacitor_recharge_time_ms).abs() <= 1e-6
}

fn apply_provenance_baseline_inner(
    base_field: &mut Option<f64>,
    current_val: f64,
    field_prov: &mut BaselineProvenance,
    prev_fit_val: Option<f64>,
    new_val: Option<f64>,
    floor: f64,
    hydrate_unprojected: bool,
) {
    let Some(v) = new_val else {
        return;
    };
    let clamped = v.max(floor);
    match *field_prov {
        BaselineProvenance::ExternalOverride => {
            if prev_fit_val.map_or(hydrate_unprojected, |pv| (clamped - pv).abs() > 1e-6) {
                *base_field = Some(clamped);
                *field_prov = BaselineProvenance::FitOrHull;
            }
        }
        BaselineProvenance::SpawnCustomMin => {
            let cur_base = base_field.unwrap_or(current_val);
            if (hydrate_unprojected && prev_fit_val.is_none()) || clamped > cur_base {
                *base_field = Some(clamped);
                *field_prov = BaselineProvenance::FitOrHull;
            }
        }
        BaselineProvenance::Uninitialized
        | BaselineProvenance::FitOrHull
        | BaselineProvenance::ModuleCapHydration => {
            *base_field = Some(clamped);
            *field_prov = BaselineProvenance::FitOrHull;
        }
    }
}

/// Updates one runtime `base_*` baseline option for `ApplyFitProjection` according to its
/// `BaselineProvenance` (`RT-44`). Pre-projection `ExternalOverride`s and higher `SpawnCustomMin`
/// floors survive the initial `FitProjection` until a subsequent fit delta changes that field.
pub(in crate::system_actor) fn apply_provenance_baseline_opt(
    base_field: &mut Option<f64>,
    current_val: f64,
    field_prov: &mut BaselineProvenance,
    prev_fit_val: Option<f64>,
    new_val: Option<f64>,
    floor: f64,
) {
    apply_provenance_baseline_inner(
        base_field,
        current_val,
        field_prov,
        prev_fit_val,
        new_val,
        floor,
        false,
    );
}

/// Updates one runtime `base_*` baseline option for `sync_ship_ballpark_stats`.
/// Because `sync_ship_ballpark_stats` does not write `fit_projections` and runs before
/// `try_send_fit_projection` on skill/expert-system/implant/boarding updates, any ball without a
/// prior `FitProjection` (`prev_fit_val == None`) hydrates to `FitOrHull`; once a `FitProjection`
/// is active (`prev_fit_val == Some`), equal-baseline syncs preserve active overrides (`RT-44`).
pub(in crate::system_actor) fn apply_sync_provenance_baseline_opt(
    base_field: &mut Option<f64>,
    current_val: f64,
    field_prov: &mut BaselineProvenance,
    prev_fit_val: Option<f64>,
    new_val: Option<f64>,
    floor: f64,
) {
    apply_provenance_baseline_inner(
        base_field,
        current_val,
        field_prov,
        prev_fit_val,
        new_val,
        floor,
        true,
    );
}

fn spawn_field_provenance(
    scaled: f64,
    base: Option<f64>,
    env_mult: Option<f64>,
    default_val: f64,
) -> BaselineProvenance {
    match base {
        Some(b) => {
            if env_mult.is_none() && (scaled - b).abs() > 1e-6 {
                BaselineProvenance::ExternalOverride
            } else {
                BaselineProvenance::FitOrHull
            }
        }
        None => {
            if (scaled - default_val).abs() > 1e-6 {
                BaselineProvenance::SpawnCustomMin
            } else {
                BaselineProvenance::Uninitialized
            }
        }
    }
}

/// Initializes baseline provenance when a ball is spawned with an explicit `CombatState`.
/// Production ship/type builders populate `base_max_*` (`FitOrHull`), whereas synthetic test or
/// GM payloads that set custom `max_*` fields without `base_max_*` record `SpawnCustomMin` (or
/// `ExternalOverride` if pre-spawn callers mutated `max_*` away from `base_max_*`).
pub(in crate::system_actor) fn init_provenance_for_spawn_combat_state(
    provenance_map: &mut HashMap<BallId, CombatBaselineProvenance>,
    ball_id: BallId,
    incoming: &eve_destiny::CombatState,
) {
    let def = eve_destiny::CombatState::default();
    let sig_aligned_mutated = incoming.base_signature_radius.is_some_and(|b| {
        incoming.signature_radius > 0.0
            && (incoming.module_sig_multiplier - 1.0).abs() <= 1e-6
            && incoming.mjfg_sig_multiplier.is_none()
            && incoming.tp_sig_multiplier.is_none()
            && incoming.external_sig_multiplier.is_none()
            && incoming.cloud_sig_multiplier.is_none()
            && incoming.env_sig_multiplier.is_none()
            && (incoming.signature_radius - b).abs() > 1e-6
    });
    let signature_radius = if sig_aligned_mutated {
        BaselineProvenance::ExternalOverride
    } else if incoming.base_signature_radius.is_some() {
        BaselineProvenance::FitOrHull
    } else if (incoming.signature_radius - def.signature_radius).abs() > 1e-6 {
        BaselineProvenance::SpawnCustomMin
    } else {
        BaselineProvenance::Uninitialized
    };
    // A spawn payload with a custom `max_capacitor != 250.0` (no `base_max_capacitor`) while
    // `capacitor_recharge_time_ms` remains at the default `120_000.0` comes from synthetic/test
    // setup (e.g. `sde_ball_and_combat` + custom cap ceiling) rather than an SDE hull builder, so
    // initial `FitProjection` must treat it as an explicit cap ceiling override (`ExternalOverride`).
    let cap_is_spawn_override = incoming.base_max_capacitor.is_none()
        && incoming.base_capacitor_recharge_time_ms.is_none()
        && (incoming.capacitor_recharge_time_ms - def.capacitor_recharge_time_ms).abs() <= 1e-6
        && (incoming.max_capacitor - def.max_capacitor).abs() > 1e-6;
    let max_capacitor = if cap_is_spawn_override {
        BaselineProvenance::ExternalOverride
    } else {
        spawn_field_provenance(
            incoming.max_capacitor,
            incoming.base_max_capacitor,
            incoming.env_max_cap_multiplier,
            def.max_capacitor,
        )
    };
    let prov = CombatBaselineProvenance {
        max_velocity: if incoming.base_max_velocity.is_some() {
            BaselineProvenance::FitOrHull
        } else {
            BaselineProvenance::Uninitialized
        },
        mass: if incoming.base_mass.is_some() {
            BaselineProvenance::FitOrHull
        } else {
            BaselineProvenance::Uninitialized
        },
        inertia: if incoming.base_inertia.is_some() {
            BaselineProvenance::FitOrHull
        } else {
            BaselineProvenance::Uninitialized
        },
        signature_radius,
        max_shield_hp: spawn_field_provenance(
            incoming.max_shield_hp,
            incoming.base_max_shield_hp,
            incoming.env_max_shield_multiplier,
            def.max_shield_hp,
        ),
        max_armor_hp: spawn_field_provenance(
            incoming.max_armor_hp,
            incoming.base_max_armor_hp,
            incoming.env_max_armor_multiplier,
            def.max_armor_hp,
        ),
        max_structure_hp: spawn_field_provenance(
            incoming.max_structure_hp,
            incoming.base_max_structure_hp,
            None,
            def.max_structure_hp,
        ),
        max_capacitor,
        capacitor_recharge_time_ms: spawn_field_provenance(
            incoming.capacitor_recharge_time_ms,
            incoming.base_capacitor_recharge_time_ms,
            incoming.cloud_cap_recharge_multiplier,
            def.capacitor_recharge_time_ms,
        ),
    };
    provenance_map.insert(ball_id, prov);
}

/// Returns `true` when `ball_id` still has an unhydrated (`Uninitialized`) capacitor baseline
/// and may adopt a module cycle's or fit's `effective_max_capacitor` (`RT-44`).
/// Falls back to `cs.base_max_capacitor.is_none()` only when provenance tracking is absent.
pub(in crate::system_actor) fn allows_unhydrated_cap_fill(
    provenance_map_opt: Option<&HashMap<BallId, CombatBaselineProvenance>>,
    ball_id: BallId,
    cs: &eve_destiny::CombatState,
) -> bool {
    match provenance_map_opt.and_then(|m| m.get(&ball_id)) {
        Some(p) => p.max_capacitor == BaselineProvenance::Uninitialized,
        None => cs.base_max_capacitor.is_none(),
    }
}

pub(in crate::system_actor) fn update_provenance_for_combat_state_write(
    provenance_map: &mut HashMap<BallId, CombatBaselineProvenance>,
    ball_id: BallId,
    prev_opt: Option<&eve_destiny::CombatState>,
    incoming: &eve_destiny::CombatState,
    ball_kinematics: Option<(f64, f64, f64)>,
) {
    if is_default_combat_baselines(incoming) {
        provenance_map.insert(ball_id, CombatBaselineProvenance::default());
        return;
    }
    let Some(prev) = prev_opt else {
        init_provenance_for_spawn_combat_state(provenance_map, ball_id, incoming);
        return;
    };
    let prov = provenance_map.entry(ball_id).or_default();

    if kinematic_baseline_changed(
        prev.base_max_velocity,
        incoming.base_max_velocity,
        ball_kinematics.map(|k| k.0),
    ) {
        prov.max_velocity = BaselineProvenance::ExternalOverride;
    }
    if kinematic_baseline_changed(
        prev.base_mass,
        incoming.base_mass,
        ball_kinematics.map(|k| k.1),
    ) {
        prov.mass = BaselineProvenance::ExternalOverride;
    }
    if kinematic_baseline_changed(
        prev.base_inertia,
        incoming.base_inertia,
        ball_kinematics.map(|k| k.2),
    ) {
        prov.inertia = BaselineProvenance::ExternalOverride;
    }
    if unscaled_baseline_changed(
        prev.signature_radius,
        prev.base_signature_radius,
        sig_mult_product(prev),
        incoming.signature_radius,
        incoming.base_signature_radius,
        sig_mult_product(incoming),
        1.0,
        false,
    ) {
        prov.signature_radius = BaselineProvenance::ExternalOverride;
    }
    if unscaled_baseline_changed(
        prev.max_shield_hp,
        prev.base_max_shield_hp,
        prev.env_max_shield_multiplier.unwrap_or(1.0),
        incoming.max_shield_hp,
        incoming.base_max_shield_hp,
        incoming.env_max_shield_multiplier.unwrap_or(1.0),
        0.0,
        true,
    ) {
        prov.max_shield_hp = BaselineProvenance::ExternalOverride;
    }
    if unscaled_baseline_changed(
        prev.max_armor_hp,
        prev.base_max_armor_hp,
        prev.env_max_armor_multiplier.unwrap_or(1.0),
        incoming.max_armor_hp,
        incoming.base_max_armor_hp,
        incoming.env_max_armor_multiplier.unwrap_or(1.0),
        0.0,
        true,
    ) {
        prov.max_armor_hp = BaselineProvenance::ExternalOverride;
    }
    if unscaled_baseline_changed(
        prev.max_structure_hp,
        prev.base_max_structure_hp,
        1.0,
        incoming.max_structure_hp,
        incoming.base_max_structure_hp,
        1.0,
        0.0,
        true,
    ) {
        prov.max_structure_hp = BaselineProvenance::ExternalOverride;
    }
    if unscaled_baseline_changed(
        prev.max_capacitor,
        prev.base_max_capacitor,
        prev.env_max_cap_multiplier.unwrap_or(1.0),
        incoming.max_capacitor,
        incoming.base_max_capacitor,
        incoming.env_max_cap_multiplier.unwrap_or(1.0),
        0.0,
        true,
    ) {
        prov.max_capacitor = BaselineProvenance::ExternalOverride;
    }
    if unscaled_baseline_changed(
        prev.capacitor_recharge_time_ms,
        prev.base_capacitor_recharge_time_ms,
        prev.cloud_cap_recharge_multiplier.unwrap_or(1.0),
        incoming.capacitor_recharge_time_ms,
        incoming.base_capacitor_recharge_time_ms,
        incoming.cloud_cap_recharge_multiplier.unwrap_or(1.0),
        1_000.0,
        true,
    ) {
        prov.capacitor_recharge_time_ms = BaselineProvenance::ExternalOverride;
    }
}

fn commit_combat_state_update(
    exec_ctx: &mut ActorExecCtx<'_>,
    ball_id: BallId,
    combat_state: eve_destiny::CombatState,
    in_place_mutation: bool,
) {
    let prev_opt = exec_ctx.ballpark.combat_states.get(&ball_id).cloned();
    let ball_kinematics = exec_ctx
        .ballpark
        .balls
        .get(&ball_id)
        .map(|b| (b.max_velocity, b.mass, b.inertia));
    let reset_to_default = is_default_combat_baselines(&combat_state);
    if prev_opt.is_none() || reset_to_default {
        init_provenance_for_spawn_combat_state(
            &mut exec_ctx.actor_st.combat_baseline_provenance,
            ball_id,
            &combat_state,
        );
    }
    let deact_guard = super::protection::read_deact_hook(exec_ctx);
    cycles_tackle::set_combat_state_with_mode_in_actor_collecting(
        exec_ctx.solar_system_id,
        exec_ctx.ballpark,
        &mut exec_ctx.actor_st.active_module_cycles,
        &mut exec_ctx.actor_st.base_scramble_strengths,
        &mut exec_ctx.actor_st.base_core_strengths,
        exec_ctx.last_active_totals,
        &exec_ctx.actor_st.db_opt,
        deact_guard.as_ref(),
        ball_id,
        combat_state,
        in_place_mutation,
        exec_ctx.post_unlock_ops,
    );
    if let Some(ref prev) = prev_opt {
        if !reset_to_default {
            if let Some(final_cs) = exec_ctx.ballpark.combat_states.get(&ball_id) {
                update_provenance_for_combat_state_write(
                    &mut exec_ctx.actor_st.combat_baseline_provenance,
                    ball_id,
                    Some(prev),
                    final_cs,
                    ball_kinematics,
                );
            }
        }
    }
    sync_ball_protection_in_actor(exec_ctx.ballpark, exec_ctx.actor_st, ball_id);
    super::protection::sync_positions_in_actor(exec_ctx);
}

fn validate_activation_warp_and_cloak(
    exec_ctx: &ActorExecCtx<'_>,
    ship_id: BallId,
    allow_while_warping: bool,
    allow_while_cloaked: bool,
) -> Result<(), String> {
    if !allow_while_warping {
        if let Some(ship_ball) = exec_ctx.ballpark.balls.get(&ship_id) {
            if matches!(
                ship_ball.mode,
                MovementMode::Warp { phase, .. } if phase != eve_destiny::WarpPhase::Aligning
            ) {
                return Err("CantActivateInWarp: Cannot activate modules while in warp".to_string());
            }
        }
    }

    if !allow_while_cloaked
        && is_ship_actively_cloaked_in_actor(exec_ctx.ballpark, exec_ctx.actor_st, ship_id)
    {
        return Err("CannotActivateCloaked: Cannot activate module while cloaked".to_string());
    }

    Ok(())
}

fn effective_cap_max_for_ball(
    actor_st: &SystemActorState,
    ball_id: BallId,
    cs: &eve_destiny::CombatState,
) -> Option<f64> {
    let cap_prov = actor_st
        .combat_baseline_provenance
        .get(&ball_id)
        .map(|p| p.max_capacitor);
    if cap_prov == Some(BaselineProvenance::ExternalOverride) {
        return None;
    }
    let fp_cap = actor_st
        .fit_projections
        .get(&ball_id)
        .map(|fp| fp.baseline.max_capacitor * cs.env_max_cap_multiplier.unwrap_or(1.0).max(1e-6))
        .filter(|&m| m > 0.0)?;
    if cap_prov == Some(BaselineProvenance::SpawnCustomMin) && cs.max_capacitor >= fp_cap {
        return None;
    }
    Some(fp_cap)
}

fn handle_commit_lancer_activation_atomic(
    exec_ctx: &mut ActorExecCtx<'_>,
    request: AtomicLancerActivationRequest,
) -> Result<AtomicActivateCycleOutcome, String> {
    let ship_id = request.ship_id;
    let module_id = request.module_id;
    if !exec_ctx.ballpark.balls.contains_key(&ship_id) {
        return Err(format!("Ship {ship_id} is not in space"));
    }

    let deact_guard = super::protection::read_deact_hook(exec_ctx);
    let (_existing_info, cleaned_stale) = reconcile_module_cycle_before_activate_in_actor_collecting(
        exec_ctx.solar_system_id,
        exec_ctx.ballpark,
        &mut exec_ctx.actor_st.active_module_cycles,
        &exec_ctx.actor_st.base_scramble_strengths,
        &exec_ctx.actor_st.base_core_strengths,
        &exec_ctx.actor_st.sde_opt,
        &exec_ctx.actor_st.db_opt,
        deact_guard.as_ref(),
        ship_id,
        module_id,
        request.real_now_unix,
        exec_ctx.post_unlock_ops,
    );
    if cleaned_stale {
        super::protection::sync_active_ships_cache(exec_ctx);
        sync_ball_protection_in_actor(exec_ctx.ballpark, exec_ctx.actor_st, ship_id);
    }

    if exec_ctx
        .actor_st
        .active_module_cycles
        .iter()
        .any(|c| c.ship_id == ship_id && c.module_id == module_id)
    {
        return Err(format!(
            "ModuleAlreadyActive: Module {module_id} is already active in a cycle"
        ));
    }

    validate_activation_warp_and_cloak(exec_ctx, ship_id, false, false)?;

    let cap_cost = request.cap_cost;
    if cap_cost > 0.0 {
        if let Some(cs) = exec_ctx.ballpark.combat_states.get(&ship_id) {
            let eff_cap_max = effective_cap_max_for_ball(exec_ctx.actor_st, ship_id, cs);
            let allow_unhydrated = allows_unhydrated_cap_fill(
                Some(&exec_ctx.actor_st.combat_baseline_provenance),
                ship_id,
                cs,
            );
            let (proj_cap, proj_max_cap) =
                cycles_tackle::projected_capacitor_values_with_unhydrated(cs, eff_cap_max, allow_unhydrated);
            if proj_cap + 1e-4 < cap_cost {
                return Err(
                    "NotEnoughCapacitor: Insufficient capacitor to activate module".to_string(),
                );
            }
            if let Some(cs_mut) = exec_ctx.ballpark.combat_states.get_mut(&ship_id) {
                if eff_cap_max.is_some() {
                    cs_mut.max_capacitor = proj_max_cap;
                    if allow_unhydrated {
                        let env_c = cs_mut.env_max_cap_multiplier.unwrap_or(1.0).max(1e-6);
                        cs_mut.base_max_capacitor = Some((proj_max_cap / env_c).max(0.0));
                        exec_ctx
                            .actor_st
                            .combat_baseline_provenance
                            .entry(ship_id)
                            .or_default()
                            .max_capacitor = BaselineProvenance::ModuleCapHydration;
                    }
                }
                cs_mut.capacitor = (proj_cap - cap_cost).max(0.0);
            }
        }
    }

    let pre_snap = exec_ctx
        .ballpark
        .combat_states
        .get(&ship_id)
        .map(|cs| cs.protection_snapshot());
    let protection_events = break_protection_in_actor(
        exec_ctx,
        ship_id,
        Some(request.char_id),
        ProtectionBreakReason::ModuleActivation,
        request.real_now_unix,
        pre_snap,
    );
    super::protection::sync_positions_and_active_ships(exec_ctx);

    let capacitor_after = exec_ctx
        .ballpark
        .combat_states
        .get(&ship_id)
        .map(|cs| cs.capacitor)
        .unwrap_or(0.0);
    Ok(AtomicActivateCycleOutcome {
        protection_events,
        capacitor_after,
        target_cap_drained: 0.0,
        target_shield_boosted: 0.0,
    })
}

#[derive(Clone, Copy)]
struct BallCapProjection {
    eff_cap_max: Option<f64>,
    allow_unhydrated: bool,
    proj_cap: f64,
    proj_max_cap: f64,
    hydrate_full_cap: bool,
}

fn project_ball_capacitor(
    actor_st: &SystemActorState,
    ballpark: &eve_destiny::Ballpark,
    ball_id: BallId,
) -> Option<BallCapProjection> {
    let cs = ballpark.combat_states.get(&ball_id)?;
    let eff_cap_max = effective_cap_max_for_ball(actor_st, ball_id, cs);
    let allow_unhydrated = allows_unhydrated_cap_fill(
        Some(&actor_st.combat_baseline_provenance),
        ball_id,
        cs,
    );
    let (proj_cap, proj_max_cap) = cycles_tackle::projected_capacitor_values_with_unhydrated(
        cs,
        eff_cap_max,
        allow_unhydrated,
    );
    let hydrate_full_cap = eff_cap_max.is_some()
        && (!cs.capacitor.is_finite()
            || (allow_unhydrated
                && cs.max_capacitor.is_finite()
                && cs.max_capacitor > 0.0
                && (cs.max_capacitor - cs.capacitor).abs() <= 1e-6));
    Some(BallCapProjection {
        eff_cap_max,
        allow_unhydrated,
        proj_cap,
        proj_max_cap,
        hydrate_full_cap,
    })
}

fn apply_ball_cap_hydration(
    provenance_map: &mut HashMap<BallId, CombatBaselineProvenance>,
    ball_id: BallId,
    cs: &mut eve_destiny::CombatState,
    proj: BallCapProjection,
    apply_full_cap_fill: bool,
) -> bool {
    if proj.eff_cap_max.is_none() {
        return false;
    }
    cs.max_capacitor = proj.proj_max_cap;
    if apply_full_cap_fill && proj.hydrate_full_cap {
        cs.capacitor = proj.proj_cap;
    }
    if proj.allow_unhydrated {
        let env_c = cs.env_max_cap_multiplier.unwrap_or(1.0).max(1e-6);
        cs.base_max_capacitor = Some((proj.proj_max_cap / env_c).max(0.0));
        provenance_map
            .entry(ball_id)
            .or_default()
            .max_capacitor = BaselineProvenance::ModuleCapHydration;
        return true;
    }
    false
}

fn handle_add_capacitor_clamped(
    exec_ctx: &mut ActorExecCtx<'_>,
    ball_id: BallId,
    delta: f64,
) -> Result<f64, String> {
    if !exec_ctx.ballpark.balls.contains_key(&ball_id) {
        return Err(format!("Ball {ball_id} is not in space"));
    }
    let Some(proj) = project_ball_capacitor(exec_ctx.actor_st, exec_ctx.ballpark, ball_id) else {
        return Err(format!("Ball {ball_id} has no combat state"));
    };
    let Some(cs) = exec_ctx.ballpark.combat_states.get_mut(&ball_id) else {
        return Err(format!("Ball {ball_id} has no combat state"));
    };
    let _ = apply_ball_cap_hydration(
        &mut exec_ctx.actor_st.combat_baseline_provenance,
        ball_id,
        cs,
        proj,
        false,
    );
    let ceiling = proj.proj_max_cap.max(cs.capacitor).max(0.0);
    if delta > 0.0 {
        cs.capacitor = (cs.capacitor + delta).min(ceiling);
    }
    let updated_cap = cs.capacitor;
    if exec_ctx.actor_st.db_opt.is_some() {
        exec_ctx
            .post_unlock_ops
            .push_ship_combat_hp(post_unlock::CombatHpDbUpdate {
                ball_id,
                combat_state: cs.clone(),
                expected_system: Some(exec_ctx.solar_system_id),
                require_persisted_entity: true,
            });
    }
    Ok(updated_cap)
}

/// Shared non-recomputing capacitor mutation helper that preserves overcharged pools above
/// `max_capacitor` (unlike `commit_combat_state_update`, which invokes `recompute_ball_attributes`)
/// while applying RT-44 unhydrated capacitor baseline and provenance hydration.
fn mutate_capacitor_preserving_overcharge<R, E>(
    exec_ctx: &mut ActorExecCtx<'_>,
    ball_id: BallId,
    op: impl FnOnce(f64, f64) -> Result<(bool, f64, R), E>,
) -> Option<Result<R, E>> {
    if !exec_ctx.ballpark.balls.contains_key(&ball_id) {
        return None;
    }
    let proj = project_ball_capacitor(exec_ctx.actor_st, exec_ctx.ballpark, ball_id)?;
    let cur_cap = {
        let cs = exec_ctx.ballpark.combat_states.get(&ball_id)?;
        if proj.hydrate_full_cap {
            proj.proj_cap
        } else if cs.capacitor.is_finite() {
            cs.capacitor
        } else {
            0.0
        }
    };
    match op(cur_cap, proj.proj_max_cap) {
        Ok((persist, next_cap, val)) => {
            let cs = exec_ctx.ballpark.combat_states.get_mut(&ball_id)?;
            let hydrated = apply_ball_cap_hydration(
                &mut exec_ctx.actor_st.combat_baseline_provenance,
                ball_id,
                cs,
                proj,
                true,
            );
            cs.capacitor = next_cap;
            if (persist || hydrated) && exec_ctx.actor_st.db_opt.is_some() {
                exec_ctx.post_unlock_ops.push_ship_combat_hp(post_unlock::CombatHpDbUpdate {
                    ball_id,
                    combat_state: cs.clone(),
                    expected_system: Some(exec_ctx.solar_system_id),
                    require_persisted_entity: true,
                });
            }
            Some(Ok(val))
        }
        Err(err_val) => Some(Err(err_val)),
    }
}

fn handle_try_debit_capacitor_unclamped(
    exec_ctx: &mut ActorExecCtx<'_>,
    ball_id: BallId,
    amount: f64,
) -> Result<Option<Result<f64, f64>>, String> {
    if !amount.is_finite() || amount < 0.0 {
        return Err(format!("Invalid non-negative capacitor debit amount: {amount}"));
    }
    Ok(mutate_capacitor_preserving_overcharge(exec_ctx, ball_id, |cur_cap, _| {
        if cur_cap + 1e-4 < amount {
            return Err(cur_cap);
        }
        let next_cap = if amount > 0.0 {
            (cur_cap - amount).max(0.0)
        } else {
            cur_cap
        };
        Ok((amount > 0.0, next_cap, cur_cap))
    }))
}

fn handle_add_capacitor_with_ceiling(
    exec_ctx: &mut ActorExecCtx<'_>,
    ball_id: BallId,
    delta: f64,
    ceiling_floor: f64,
) -> Result<f64, String> {
    if !delta.is_finite() || delta < 0.0 {
        return Err(format!("Invalid non-negative capacitor credit delta: {delta}"));
    }
    if !ceiling_floor.is_finite() {
        return Err(format!("Invalid capacitor ceiling floor: {ceiling_floor}"));
    }
    match mutate_capacitor_preserving_overcharge(exec_ctx, ball_id, |cur_cap, proj_max_cap| {
        let ceiling = proj_max_cap.max(cur_cap).max(ceiling_floor).max(0.0);
        let next_cap = if delta > 0.0 {
            (cur_cap + delta).min(ceiling)
        } else {
            cur_cap
        };
        Ok::<_, ()>((delta > 0.0, next_cap, next_cap))
    }) {
        Some(Ok(updated)) => Ok(updated),
        Some(Err(())) => unreachable!("capacitor ceiling addition does not return Err"),
        None => Err(format!("Ball {ball_id} is not in space with combat state")),
    }
}

pub(in crate::system_actor) fn handle_activation_and_movement_command(
    exec_ctx: &mut ActorExecCtx<'_>,
    cmd: SystemCommand,
) -> Option<SystemCommand> {
    match cmd {
        SystemCommand::SetMovementMode { ball_id, mode, reply } => {
            let res = run_set_movement_mode_from_ctx(exec_ctx, ball_id, mode, None);
            sync_ball_protection_in_actor(exec_ctx.ballpark, exec_ctx.actor_st, ball_id);
            defer_cmd_reply(exec_ctx, reply, res);
            None
        }
        SystemCommand::SetWarpMovementMode { ball_id, mode, provenance, reply } => {
            let res = run_set_movement_mode_from_ctx(exec_ctx, ball_id, mode, Some(provenance));
            sync_ball_protection_in_actor(exec_ctx.ballpark, exec_ctx.actor_st, ball_id);
            defer_cmd_reply(exec_ctx, reply, res);
            None
        }
        SystemCommand::SetMovementModeBreakingProtection {
            ball_id,
            char_id,
            mode,
            reason,
            real_now_unix,
            reply,
        } => {
            let already_stationary_stop = matches!(mode, MovementMode::Stop)
                && exec_ctx.ballpark.balls.get(&ball_id).is_some_and(|b| {
                    matches!(b.mode, MovementMode::Stop) && b.speed_fraction <= 0.0
                });
            let res = if already_stationary_stop {
                run_set_movement_mode_from_ctx(exec_ctx, ball_id, mode, None)
                    .map(|tick| (tick, ProtectionBreakEvents::default()))
            } else {
                run_movement_breaking_protection(
                    exec_ctx,
                    ball_id,
                    char_id,
                    reason,
                    real_now_unix,
                    |ctx| run_set_movement_mode_from_ctx(ctx, ball_id, mode, None),
                )
            };
            defer_cmd_reply(exec_ctx, reply, res);
            None
        }
        SystemCommand::SetWarpMovementModeBreakingProtection {
            ball_id,
            char_id,
            mode,
            provenance,
            reason,
            real_now_unix,
            reply,
        } => {
            let res = run_movement_breaking_protection(
                exec_ctx,
                ball_id,
                char_id,
                reason,
                real_now_unix,
                |ctx| run_set_movement_mode_from_ctx(ctx, ball_id, mode, Some(provenance)),
            );
            defer_cmd_reply(exec_ctx, reply, res);
            None
        }
        SystemCommand::SetSpeedFractionBreakingProtection {
            ball_id,
            char_id,
            fraction,
            reason,
            real_now_unix,
            reply,
        } => {
            let clamped = fraction.clamp(0.0, 1.0);
            let stationary_zero_noop = clamped <= 0.0
                && exec_ctx.ballpark.balls.get(&ball_id).is_some_and(|b| {
                    b.speed_fraction <= 0.0
                        && !matches!(
                            b.mode,
                            MovementMode::Warp {
                                phase: eve_destiny::WarpPhase::Aligning,
                                ..
                            }
                        )
                });
            let res = if stationary_zero_noop {
                apply_set_speed_fraction_in_actor(exec_ctx, ball_id, clamped)
                    .map(|tick| (tick, ProtectionBreakEvents::default()))
            } else {
                run_movement_breaking_protection(
                    exec_ctx,
                    ball_id,
                    char_id,
                    reason,
                    real_now_unix,
                    |ctx| apply_set_speed_fraction_in_actor(ctx, ball_id, clamped),
                )
            };
            defer_cmd_reply(exec_ctx, reply, res);
            None
        }
        SystemCommand::GotoPoint { ball_id, point, reply } => {
            let res = exec_ctx.ballpark.goto_point(ball_id, point).map(|()| exec_ctx.ballpark.current_tick);
            if res.is_ok() {
                collect_ball_positions_for_post_unlock(
                    exec_ctx.ballpark,
                    &[ball_id],
                    &exec_ctx.actor_st.db_opt,
                    &exec_ctx.actor_st.ball_space_entry_epochs,
                    exec_ctx.post_unlock_ops,
                );
                sync_ball_protection_in_actor(exec_ctx.ballpark, exec_ctx.actor_st, ball_id);
            }
            defer_cmd_reply(exec_ctx, reply, res);
            None
        }
        SystemCommand::GotoPointBreakingProtection {
            ball_id,
            char_id,
            point,
            reason,
            real_now_unix,
            reply,
        } => {
            let res = run_movement_breaking_protection(
                exec_ctx,
                ball_id,
                char_id,
                reason,
                real_now_unix,
                |ctx| {
                    let was_warping = matches!(
                        ctx.ballpark.balls.get(&ball_id).map(|b| &b.mode),
                        Some(MovementMode::Warp { .. })
                    );
                    ctx.ballpark.goto_point(ball_id, point)?;
                    if was_warping {
                        ctx.actor_st.warp_state.clear_ball(ball_id, true);
                    }
                    collect_ball_positions_for_post_unlock(
                        ctx.ballpark,
                        &[ball_id],
                        &ctx.actor_st.db_opt,
                        &ctx.actor_st.ball_space_entry_epochs,
                        ctx.post_unlock_ops,
                    );
                    Ok(ctx.ballpark.current_tick)
                },
            );
            defer_cmd_reply(exec_ctx, reply, res);
            None
        }
        SystemCommand::TrackModuleReloadSim { module_id, ship_id: _, remaining_sim_s } => {
            if remaining_sim_s.is_finite() && remaining_sim_s > 0.0 {
                let now_unix = exec_ctx.actor_st.db_opt.as_ref().map(|db| db.clock().now_unix_secs()).unwrap_or(0);
                let raw_tidi = f64::from_bits(exec_ctx.tidi_factor_bits_actor.load(std::sync::atomic::Ordering::Relaxed));
                let tidi = if raw_tidi.is_finite() { raw_tidi.clamp(0.10, 1.0) } else { 1.0 };
                exec_ctx.actor_st.module_reload_sim_remaining.insert(
                    module_id,
                    ModuleReloadSimEntry {
                        remaining_sim_s,
                        min_wall_until_unix: now_unix.saturating_add(remaining_sim_s.ceil().max(1.0) as u64),
                        tidi_stretched: tidi < 0.995,
                    },
                );
            } else {
                exec_ctx.actor_st.module_reload_sim_remaining.remove(&module_id);
            }
            None
        }
        SystemCommand::SetCombatState { ball_id, combat_state, reply } => {
            commit_combat_state_update(exec_ctx, ball_id, combat_state, false);
            defer_barrier_cmd_reply(exec_ctx, reply, Ok(()));
            None
        }
        SystemCommand::GetCombatState { ball_id, reply } => {
            defer_reply(exec_ctx.deferred_replies, reply, exec_ctx.ballpark.combat_states.get(&ball_id).cloned());
            None
        }
        SystemCommand::ModifyCombatState { ball_id, f, reply } => {
            let Some(mut cs) = exec_ctx.ballpark.balls.contains_key(&ball_id).then(|| exec_ctx.ballpark.combat_states.get(&ball_id).cloned()).flatten() else {
                defer_barrier_cmd_reply(exec_ctx, reply, None);
                return None;
            };
            f(&mut cs);
            commit_combat_state_update(exec_ctx, ball_id, cs, true);
            let updated = exec_ctx.ballpark.combat_states.get(&ball_id).cloned();
            defer_barrier_cmd_reply(exec_ctx, reply, updated);
            None
        }
        SystemCommand::AddModuleCycle { mut cycle, reply } => {
            let cyc_key = (cycle.ship_id, cycle.module_id);
            let ship_id = cycle.ship_id;
            if cycle.origin_scene_epoch.is_none() {
                cycle.origin_scene_epoch = resolve_active_cycle_origin_epoch(
                    exec_ctx.ballpark,
                    &exec_ctx.actor_st.db_opt,
                    ship_id,
                    cycle.owner_char_id,
                );
            }
            let deact_guard = super::protection::read_deact_hook(exec_ctx);
            let res = cycles_tackle::handle_add_module_cycle_with_options_collecting(
                exec_ctx.solar_system_id,
                exec_ctx.ballpark,
                &mut exec_ctx.actor_st.active_module_cycles,
                &mut exec_ctx.actor_st.base_scramble_strengths,
                &mut exec_ctx.actor_st.base_core_strengths,
                &exec_ctx.actor_st.sde_opt,
                &exec_ctx.actor_st.db_opt,
                deact_guard.as_ref(),
                cycle,
                true,
                false,
                Some(&mut exec_ctx.actor_st.combat_baseline_provenance),
                exec_ctx.post_unlock_ops,
            )
            .map(|_| ());
            if res.is_ok() {
                exec_ctx.actor_st.weapon_cycle_start_modules.remove(&cyc_key);
                sync_ball_protection_in_actor(exec_ctx.ballpark, exec_ctx.actor_st, ship_id);
            }
            super::protection::snapshot_tackle_totals_in_actor(exec_ctx);
            super::protection::sync_positions_in_actor(exec_ctx);
            defer_barrier_cmd_reply(exec_ctx, reply, res);
            None
        }
        SystemCommand::ActivateModuleCycleAtomic {
            request,
            reply,
        } => {
            let res = handle_activate_module_cycle_atomic(exec_ctx, request);
            defer_barrier_cmd_reply(exec_ctx, reply, res);
            None
        }
        SystemCommand::CommitLancerActivationAtomic {
            request,
            reply,
        } => {
            let res = handle_commit_lancer_activation_atomic(exec_ctx, request);
            defer_barrier_cmd_reply(exec_ctx, reply, res);
            None
        }
        SystemCommand::AddCapacitorClamped { ball_id, delta, reply } => {
            let res = handle_add_capacitor_clamped(exec_ctx, ball_id, delta);
            defer_cmd_reply(exec_ctx, reply, res);
            None
        }
        SystemCommand::TryDebitCapacitorUnclamped { ball_id, amount, reply } => {
            let res = handle_try_debit_capacitor_unclamped(exec_ctx, ball_id, amount);
            defer_cmd_reply(exec_ctx, reply, res);
            None
        }
        SystemCommand::AddCapacitorWithCeiling { ball_id, delta, ceiling_floor, reply } => {
            let res = handle_add_capacitor_with_ceiling(exec_ctx, ball_id, delta, ceiling_floor);
            defer_cmd_reply(exec_ctx, reply, res);
            None
        }
        SystemCommand::RemoveModuleCycle { ship_id, module_id, reply } => {
            let mut remaining_cooldown = None;
            exec_ctx.actor_st.weapon_cycle_start_modules.remove(&(ship_id, module_id));
            super::protection::snapshot_tackle_totals_in_actor(exec_ctx);
            if let Some(pos) = exec_ctx.actor_st.active_module_cycles.iter().position(|c| c.ship_id == ship_id && c.module_id == module_id) {
                let removed = exec_ctx.actor_st.active_module_cycles.remove(pos);
                remaining_cooldown = Some((removed.duration_s - removed.elapsed_s).max(0.0) + removed.reactivation_delay_s);
                cycles::cleanup_removed_module_cycle_collecting(
                    exec_ctx.ballpark,
                    &removed,
                    &exec_ctx.actor_st.db_opt,
                    exec_ctx.post_unlock_ops,
                );
                let deact_guard = super::protection::read_deact_hook(exec_ctx);
                cycles_tackle::reconcile_tackle_and_bubbles_collecting(
                    exec_ctx.solar_system_id,
                    exec_ctx.ballpark,
                    &mut exec_ctx.actor_st.active_module_cycles,
                    &exec_ctx.actor_st.base_scramble_strengths,
                    &exec_ctx.actor_st.base_core_strengths,
                    &exec_ctx.actor_st.db_opt,
                    deact_guard.as_ref(),
                    exec_ctx.post_unlock_ops,
                );
                sync_ball_protection_in_actor(exec_ctx.ballpark, exec_ctx.actor_st, ship_id);
            }
            super::protection::sync_positions_and_active_ships(exec_ctx);
            defer_barrier_cmd_reply(exec_ctx, reply, Ok(remaining_cooldown));
            None
        }
        SystemCommand::RequestCycleDeactivation { ship_id, module_id, reply } => {
            let updated = if let Some(cycle) = exec_ctx.actor_st.active_module_cycles.iter_mut().find(|c| c.ship_id == ship_id && c.module_id == module_id) {
                let is_sde_paid_group = exec_ctx.actor_st.sde_opt.as_ref().and_then(|s| s.types.get(&cycle.module_type_id))
                    .is_some_and(|t| matches!(t.group_id, 62 | 63 | 68 | 201 | 325 | 585 | 1199 | 1698));
                if cycle.has_paid_end_of_cycle_effect() || is_sde_paid_group { cycle.repeat = 0; true } else { false }
            } else { false };
            defer_reply(exec_ctx.deferred_replies, reply, updated);
            None
        }
        SystemCommand::HasModuleCycle { ship_id, module_id, reply } => {
            let exists = exec_ctx.actor_st.active_module_cycles.iter().any(|c| c.ship_id == ship_id && c.module_id == module_id);
            defer_reply(exec_ctx.deferred_replies, reply, exists);
            None
        }
        SystemCommand::ReconcileModuleCycleBeforeActivate { ship_id, module_id, now_unix, reply } => {
            let deact_guard = super::protection::read_deact_hook(exec_ctx);
            let res = cycles_tackle::reconcile_module_cycle_before_activate_in_actor_collecting(
                exec_ctx.solar_system_id,
                exec_ctx.ballpark,
                &mut exec_ctx.actor_st.active_module_cycles,
                &exec_ctx.actor_st.base_scramble_strengths,
                &exec_ctx.actor_st.base_core_strengths,
                &exec_ctx.actor_st.sde_opt,
                &exec_ctx.actor_st.db_opt,
                deact_guard.as_ref(),
                ship_id,
                module_id,
                now_unix,
                exec_ctx.post_unlock_ops,
            );
            if res.1 {
                super::protection::sync_active_ships_cache(exec_ctx);
                sync_ball_protection_in_actor(exec_ctx.ballpark, exec_ctx.actor_st, ship_id);
            }
            defer_barrier_cmd_reply(exec_ctx, reply, res);
            None
        }
        SystemCommand::UpdateModuleOverload { ship_id, module_id, is_overloaded, reply } => {
            let deact_guard = super::protection::read_deact_hook(exec_ctx);
            let updated = cycles_tackle::handle_update_module_overload_collecting(
                exec_ctx.solar_system_id,
                exec_ctx.ballpark,
                &mut exec_ctx.actor_st.active_module_cycles,
                &mut exec_ctx.actor_st.base_scramble_strengths,
                &mut exec_ctx.actor_st.base_core_strengths,
                &exec_ctx.actor_st.sde_opt,
                &exec_ctx.actor_st.db_opt,
                deact_guard.as_ref(),
                ship_id,
                module_id,
                is_overloaded,
                exec_ctx.post_unlock_ops,
            );
            defer_barrier_cmd_reply(exec_ctx, reply, updated);
            None
        }
        SystemCommand::StopNonWarpModuleCycles { ship_id, reply } => {
            let deact_guard = super::protection::read_deact_hook(exec_ctx);
            cycles::remove_non_warp_ship_module_cycles_collecting(
                exec_ctx.solar_system_id,
                exec_ctx.ballpark,
                &mut exec_ctx.actor_st.active_module_cycles,
                &mut exec_ctx.actor_st.base_scramble_strengths,
                &mut exec_ctx.actor_st.base_core_strengths,
                &exec_ctx.actor_st.db_opt,
                ship_id,
                deact_guard.as_ref(),
                exec_ctx.post_unlock_ops,
            );
            let cycles = &exec_ctx.actor_st.active_module_cycles;
            exec_ctx.actor_st.weapon_cycle_start_modules.retain(|&(s_id, m_id)| cycles.iter().any(|c| c.ship_id == s_id && c.module_id == m_id));
            sync_ball_protection_in_actor(exec_ctx.ballpark, exec_ctx.actor_st, ship_id);
            super::protection::sync_positions_and_active_ships(exec_ctx);
            defer_barrier_cmd_reply(exec_ctx, reply, ());
            None
        }
        SystemCommand::ApplyFitProjection { ship_id, projection, reply } => {
            let deact_guard = super::protection::read_deact_hook(exec_ctx);
            let applied = apply_fit_projection_with_cycles_in_actor_collecting(
                exec_ctx.solar_system_id,
                exec_ctx.ballpark,
                &mut exec_ctx.actor_st.fit_projections,
                &mut exec_ctx.actor_st.combat_baseline_provenance,
                &mut exec_ctx.actor_st.active_module_cycles,
                &exec_ctx.actor_st.base_scramble_strengths,
                &exec_ctx.actor_st.base_core_strengths,
                &exec_ctx.actor_st.db_opt,
                deact_guard.as_ref(),
                ship_id,
                projection,
                exec_ctx.post_unlock_ops,
            );
            sync_ball_protection_in_actor(exec_ctx.ballpark, exec_ctx.actor_st, ship_id);
            if let Some(tx) = reply { defer_barrier_cmd_reply(exec_ctx, tx, applied); }
            None
        }
        SystemCommand::CurrentTick { reply } => {
            defer_reply(exec_ctx.deferred_replies, reply, exec_ctx.ballpark.current_tick);
            None
        }
        other => Some(other),
    }
}

impl SystemHandle {
    /// Queries the actor's authoritative `Ballpark::current_tick` without locking `ballpark` externally (`#1169`, `#1173`).
    #[cfg(test)]
    pub(crate) async fn query_current_tick(&self) -> Result<u64, String> {
        super::protection::call_actor_reply(self, "CurrentTick", |reply| {
            SystemCommand::CurrentTick { reply }
        }).await
    }

    /// Pushes an immutable [`eve_dogma::FitProjection`] to the system actor and awaits completion (`#922`).
    pub async fn apply_fit_projection(
        &self,
        ship_id: BallId,
        projection: eve_dogma::FitProjection,
    ) -> bool {
        super::protection::call_actor_reply(self, "ApplyFitProjection", |tx| {
            SystemCommand::ApplyFitProjection { ship_id, projection, reply: Some(tx) }
        })
        .await
        .unwrap_or(false)
    }

    /// Non-blocking enqueue of [`SystemCommand::ApplyFitProjection`] for synchronous fit-mutation paths (`#922`).
    pub fn try_send_fit_projection(
        &self,
        ship_id: BallId,
        projection: eve_dogma::FitProjection,
    ) -> bool {
        eve_db::lock_rank::assert_no_locks_held();
        self.try_send_actor_cmd(SystemCommand::ApplyFitProjection {
            ship_id,
            projection,
            reply: None,
        })
        .is_ok()
    }

    /// Reads the latest [`eve_dogma::FitProjection`] stored in actor state for `ship_id`, if any.
    pub fn latest_fit_projection(&self, ship_id: BallId) -> Option<eve_dogma::FitProjection> {
        self.view().fit_projections.get(&ship_id).cloned()
    }

    /// Returns active cycle module IDs currently running on `ship_id` (`#1342`).
    pub fn active_cycle_module_ids_for_ship(&self, ship_id: BallId) -> Vec<ItemId> {
        self.view()
            .active_module_cycles()
            .iter()
            .filter(|c| c.ship_id == ship_id)
            .map(|c| c.module_id)
            .collect()
    }

    /// Returns active module cycles whose `ship_id` or `target_id` matches `ball_id`, excluding an
    /// optional `(ship_id, module_id)` cycle already handled by the caller (`#1342`).
    pub fn active_cycles_referencing_ball(
        &self,
        ball_id: BallId,
        exclude_module: Option<(BallId, ItemId)>,
    ) -> Vec<super::ActiveModuleCycle> {
        self.view()
            .active_module_cycles()
            .iter()
            .filter(|c| {
                (c.target_id == Some(ball_id) || c.ship_id == ball_id)
                    && !exclude_module.is_some_and(|(sid, mid)| c.ship_id == sid && c.module_id == mid)
            })
            .cloned()
            .collect()
    }

    /// Returns `true` if `ship_id` has an active module cycle granting self-EWAR immunity (`#1342`).
    pub fn has_self_ewar_immune_cycle(&self, ship_id: BallId) -> bool {
        self.view()
            .active_module_cycles()
            .iter()
            .any(|c| c.ship_id == ship_id && c.self_ewar_immune)
    }

    /// Returns `true` if `(ship_id, module_id)` currently has an active cycle targeting `target_id` (`#1342`).
    pub fn has_active_module_cycle_on_target(
        &self,
        ship_id: BallId,
        module_id: ItemId,
        target_id: BallId,
    ) -> bool {
        self.view().active_module_cycles().iter().any(|c| {
            c.ship_id == ship_id && c.module_id == module_id && c.target_id == Some(target_id)
        })
    }

    /// Returns `(is_overloaded, pending_overloaded)` per cycling `module_id` on `ship_id` (`#1342`).
    pub fn active_cycle_overload_states_for_ship(
        &self,
        ship_id: BallId,
    ) -> std::collections::HashMap<ItemId, (bool, Option<bool>)> {
        self.view()
            .active_module_cycles()
            .iter()
            .filter(|c| c.ship_id == ship_id)
            .map(|c| (c.module_id, (c.is_overloaded, c.pending_overloaded)))
            .collect()
    }

    /// Returns `true` if `ship_id` currently has any active module cycle in actor state (`#1342`).
    pub fn has_any_active_module_cycle(&self, ship_id: BallId) -> bool {
        self.view()
            .active_module_cycles()
            .iter()
            .any(|c| c.ship_id == ship_id)
    }

    /// Atomically validates preconditions, commits a module cycle, and breaks protection (`#1486`).
    pub async fn activate_module_cycle_atomic(
        &self,
        request: AtomicActivateCycleRequest,
    ) -> Result<AtomicActivateCycleOutcome, String> {
        super::protection::call_actor_result(self, "ActivateModuleCycleAtomic", |reply| {
            SystemCommand::ActivateModuleCycleAtomic { request, reply }
        })
        .await
    }

    /// Sets movement mode and atomically breaks protection in the same actor turn (`#1486`).
    pub async fn set_movement_mode_breaking_protection(
        &self,
        ball_id: BallId,
        char_id: Option<CharacterId>,
        mode: MovementMode,
        reason: ProtectionBreakReason,
        real_now_unix: u64,
    ) -> Result<(u64, ProtectionBreakEvents), String> {
        super::protection::call_actor_result(
            self,
            "SetMovementModeBreakingProtection",
            |reply| SystemCommand::SetMovementModeBreakingProtection {
                ball_id,
                char_id,
                mode,
                reason,
                real_now_unix,
                reply,
            },
        )
        .await
    }

    /// Atomically verifies ship presence, non-active lance cycle, non-warp, non-active-cloak,
    /// and sufficient capacitor, deducts `cap_cost`, and breaks ship protection inside the actor (`#1486`).
    pub async fn commit_lancer_activation_atomic(
        &self,
        request: AtomicLancerActivationRequest,
    ) -> Result<AtomicActivateCycleOutcome, String> {
        super::protection::call_actor_result(self, "CommitLancerActivationAtomic", |reply| {
            SystemCommand::CommitLancerActivationAtomic { request, reply }
        })
        .await
    }

    /// Adds a non-negative capacitor delta clamped at the ship's effective maximum capacitor (`#1486`).
    pub async fn add_capacitor_clamped(&self, ball_id: BallId, delta: f64) -> Result<f64, String> {
        super::protection::call_actor_result(self, "AddCapacitorClamped", |reply| {
            SystemCommand::AddCapacitorClamped { ball_id, delta, reply }
        })
        .await
    }

    /// Checks and debits capacitor atomically without clamping overcharged pools down to `max_capacitor`.
    pub async fn try_debit_capacitor_unclamped(
        &self,
        ball_id: BallId,
        amount: f64,
    ) -> Result<Option<Result<f64, f64>>, String> {
        super::protection::call_actor_result(self, "TryDebitCapacitorUnclamped", |reply| {
            SystemCommand::TryDebitCapacitorUnclamped { ball_id, amount, reply }
        })
        .await
    }

    /// Adds a capacitor delta bounded by `max(proj_max_cap, current_cap, ceiling_floor)` so failed
    /// pre-debit operations can restore an overcharged pool without inflating `max_capacitor`.
    pub async fn add_capacitor_with_ceiling(
        &self,
        ball_id: BallId,
        delta: f64,
        ceiling_floor: f64,
    ) -> Result<f64, String> {
        super::protection::call_actor_result(self, "AddCapacitorWithCeiling", |reply| {
            SystemCommand::AddCapacitorWithCeiling { ball_id, delta, ceiling_floor, reply }
        })
        .await
    }

    /// Sets warp movement mode and atomically breaks non-covert cloak/invuln in one turn (`#1486`).
    pub async fn set_warp_movement_mode_breaking_protection(
        &self,
        ball_id: BallId,
        char_id: Option<CharacterId>,
        mode: MovementMode,
        provenance: WarpProvenance,
        reason: ProtectionBreakReason,
        real_now_unix: u64,
    ) -> Result<(u64, ProtectionBreakEvents), String> {
        super::protection::call_actor_result(
            self,
            "SetWarpMovementModeBreakingProtection",
            |reply| SystemCommand::SetWarpMovementModeBreakingProtection {
                ball_id,
                char_id,
                mode,
                provenance,
                reason,
                real_now_unix,
                reply,
            },
        )
        .await
    }

    /// Issues `goto_point` and atomically breaks protection in the same actor turn (`#1486`).
    pub async fn goto_point_breaking_protection(
        &self,
        ball_id: BallId,
        char_id: Option<CharacterId>,
        point: DVec3,
        reason: ProtectionBreakReason,
        real_now_unix: u64,
    ) -> Result<(u64, ProtectionBreakEvents), String> {
        super::protection::call_actor_result(self, "GotoPointBreakingProtection", |reply| {
            SystemCommand::GotoPointBreakingProtection {
                ball_id,
                char_id,
                point,
                reason,
                real_now_unix,
                reply,
            }
        })
        .await
    }

    /// Sets speed fraction and atomically breaks protection in the same actor turn (`#1486`).
    pub async fn set_speed_fraction_breaking_protection(
        &self,
        ball_id: BallId,
        char_id: Option<CharacterId>,
        fraction: f64,
        reason: ProtectionBreakReason,
        real_now_unix: u64,
    ) -> Result<(u64, ProtectionBreakEvents), String> {
        super::protection::call_actor_result(self, "SetSpeedFractionBreakingProtection", |reply| {
            SystemCommand::SetSpeedFractionBreakingProtection {
                ball_id,
                char_id,
                fraction,
                reason,
                real_now_unix,
                reply,
            }
        })
        .await
    }

    /// Canonical read-only check of whether `(ship_id, module_id)` has an active cycle
    /// or actor-tracked external active module (`#1486`, `PVE-133`).
    pub fn is_module_active_sync(&self, ship_id: BallId, module_id: ItemId) -> bool {
        let view = self.view();
        view.active_module_cycles
            .iter()
            .any(|c| c.ship_id == ship_id && c.module_id == module_id)
            || view.external_active_modules.contains(&(ship_id, module_id))
    }

    fn enqueue_external_active_module_op(&self, op: super::ExternalActiveModuleOp) {
        if !eve_db::lock_rank::held_lock_ranks().is_empty() {
            let (tx, _rx) = tokio::sync::oneshot::channel();
            let _ = self
                .try_send_actor_cmd(SystemCommand::MutateExternalActiveModule { op, reply: tx });
            return;
        }
        let _ = self.dispatch_external_active_module_op(op);
    }

    fn dispatch_external_active_module_op(&self, op: super::ExternalActiveModuleOp) -> bool {
        if !eve_db::lock_rank::held_lock_ranks().is_empty() {
            return false;
        }
        super::ball_ops::dispatch_actor_sync_reply_with_deadline(
            self,
            "MutateExternalActiveModule",
            super::ball_ops::ACTOR_CMD_TIMEOUT,
            op,
            |op, reply| SystemCommand::MutateExternalActiveModule { op, reply },
            super::handle_cmds::mutate_external_active_module_in_ctx,
        )
        .unwrap_or(false)
    }

    /// Registers an actor-owned external active module entry `(ship_id, module_id)` such as
    /// a mining laser or Entosis Link (`#1486`, `PVE-133`).
    pub fn register_external_active_module_sync(&self, ship_id: BallId, module_id: ItemId) {
        self.enqueue_external_active_module_op(
            super::ExternalActiveModuleOp::Register(ship_id, module_id),
        );
    }

    /// Unregisters an external active module entry `(ship_id, module_id)` (`#1486`, `PVE-133`).
    /// Returns `false` if absent or if synchronous confirmation is unavailable under held locks.
    pub fn unregister_external_active_module_sync(&self, ship_id: BallId, module_id: ItemId) -> bool {
        self.dispatch_external_active_module_op(
            super::ExternalActiveModuleOp::Unregister(ship_id, module_id),
        )
    }

    /// Fire-and-forget enqueue variant for unregistering `(ship_id, module_id)` safely under held locks.
    pub fn enqueue_unregister_external_active_module(&self, ship_id: BallId, module_id: ItemId) {
        self.enqueue_external_active_module_op(
            super::ExternalActiveModuleOp::Unregister(ship_id, module_id),
        );
    }

    /// Clears all external active module entries on this system handle (`#1486`, `PVE-133`).
    pub fn clear_external_active_modules_sync(&self) {
        self.enqueue_external_active_module_op(super::ExternalActiveModuleOp::ClearAll);
    }
}

impl SystemRegistry {
    /// Canonical read-only check of whether `(ship_id, module_id)` has an active cycle
    /// or actor-tracked external active module (`#1486`, `PVE-133`).
    pub fn is_module_active_sync(
        &self,
        solar_system_id: SolarSystemId,
        ship_id: BallId,
        module_id: ItemId,
    ) -> bool {
        self.get_handle(solar_system_id)
            .is_some_and(|h| h.is_module_active_sync(ship_id, module_id))
    }

    /// Registers an actor-owned external active module `(ship_id, module_id)` on `solar_system_id` if loaded (`#1486`, `PVE-133`).
    pub fn register_external_active_module(
        &self,
        solar_system_id: SolarSystemId,
        ship_id: BallId,
        module_id: ItemId,
    ) {
        if let Some(h) = self.get_handle(solar_system_id) {
            h.register_external_active_module_sync(ship_id, module_id);
        }
    }

    /// Unregisters an actor-owned external active module `(ship_id, module_id)` on `solar_system_id` if loaded (`#1486`, `PVE-133`).
    pub fn unregister_external_active_module(
        &self,
        solar_system_id: SolarSystemId,
        ship_id: BallId,
        module_id: ItemId,
    ) {
        if let Some(h) = self.get_handle(solar_system_id) {
            h.enqueue_unregister_external_active_module(ship_id, module_id);
        }
    }

    /// Unregisters `(ship_id, module_id)` from whichever loaded system handle currently tracks it (`#1486`, `PVE-133`).
    pub fn unregister_external_active_module_in_loaded_systems(
        &self,
        ship_id: BallId,
        module_id: ItemId,
    ) {
        for (_, h) in self.active_system_handles() {
            h.enqueue_unregister_external_active_module(ship_id, module_id);
        }
    }

    /// Clears all external active modules across currently loaded system handles (`#1486`, `PVE-133`).
    pub fn clear_all_external_active_modules(&self) {
        for (_, h) in self.active_system_handles() {
            h.clear_external_active_modules_sync();
        }
    }
}
