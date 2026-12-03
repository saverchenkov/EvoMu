//! Null-sec Encounter Surveillance System (ESS) intrusion grid, main-bank autopayout,
//! reserve-bank key linking, and bounty split helpers (`feat:pve.ess-*`).
//!
//! R&D research-point and 16-mission storyline helpers were moved to
//! `agents_missions::agents_missions_helpers` and are re-exported here only for
//! compatibility with external callers.

use std::cmp::Reverse;

use eve_db::{IskCents, SolarSystemId, WorldStateSnapshot};
use eve_destiny::{Ball, MovementMode, SlimItemMeta};
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::classification::{classify_system, SystemClass};
use eve_sde::{SdeRegistry, TypeId};
use glam::DVec3;

use crate::router::ServerContext;

pub use crate::services::agents_missions::agents_missions_helpers::{
    compute_rnd_rp_per_day, has_completed_mission_with_agent, is_interbus_or_militia_corp,
    is_storyline_qualifying_agent_type, max_affordable_datacores, record_agent_mission_completed,
    record_mission_completion_and_resolve_storyline, resolve_datacore_for_research_skill,
    select_storyline_mission_for_level, validate_rnd_research_access, SKILL_CPU_MANAGEMENT,
    SKILL_MECHANICS, SKILL_NEGOTIATION, SKILL_POWER_GRID_MANAGEMENT,
    SKILL_RESEARCH_PROJECT_MANAGEMENT, SKILL_SCIENCE,
};

pub type CharacterId = i64;
pub type ItemId = i64;

pub const ESS_INTRUSION_BUBBLE_RADIUS_M: f64 = 75_000.0;
pub const ESS_NO_CLOAK_RADIUS_M: f64 = 500_000.0;
pub const ESS_MAIN_BANK_AUTOPAYOUT_SECS: u64 = 9_900; // 2h45m
pub const ESS_BEACON_ID_BASE: i64 = 820_000_000;
pub const ESS_GATE_ID_BASE: i64 = 821_000_000;
pub const ESS_BEACON_TYPE_ID: TypeId = 32882;
pub const ESS_GATE_TYPE_ID: TypeId = 17831;
/// Client cloak-deactivation reason code emitted when entering an ESS acceleration gate (`PVE-131`).
pub const ESS_DECLOAK_PROXIMITY_REASON: &str = "DecloakProximityOrDeactivation";
/// Canonical proximity decloak radius (`2,000 m`) reported with ESS gate decloak notifications (`PVE-131`).
pub const ESS_DECLOAK_PROXIMITY_DISTANCE_M: f64 = 2_000.0;

/// SDE combat ship `group_id`s eligible for the null-sec ESS acceleration gate:
/// Tactical Destroyers (`1305`), Cruisers/HACs/Logistics/Recons/HICs/T3Cs/Flag Cruisers
/// (`26, 358, 832, 833, 894, 906, 963, 1972`), Battlecruisers/Command Ships (`419, 540, 1201`),
/// and Battleships (`27`). Excludes Marauders (`900`), Black Ops (`898`), Mining Barges/Exhumers (`463, 543`),
/// Hauler/Transport industrials (`28, 380, 1202`), Corvettes/Frigates/non-T3 Destroyers, and Capitals.
pub const ESS_ALLOWED_SHIP_GROUP_IDS: &[u32] = &[
    26, 27, 358, 419, 540, 832, 833, 894, 906, 963, 1201, 1305, 1972,
];

pub fn is_ess_gate_eligible_hull(sde: &SdeRegistry, ship_type_id: TypeId) -> bool {
    sde.types
        .get(&ship_type_id)
        .is_some_and(|t| ESS_ALLOWED_SHIP_GROUP_IDS.contains(&t.group_id))
}

fn is_kspace_nullsec(sde: &SdeRegistry, sys_id: SolarSystemId) -> bool {
    sde.solar_systems.contains_key(&sys_id)
        && matches!(
            classify_system(sde, sys_id),
            SystemClass::NullSec
                | SystemClass::Pochven
                | SystemClass::Zarzakh
                | SystemClass::Special
        )
}

fn is_ess_beacon_ball(b: &Ball, sys_id: SolarSystemId) -> bool {
    matches!(b.type_id, 32882 | 55914 | 56002) || b.id == ESS_BEACON_ID_BASE + i64::from(sys_id)
}

/// Seeds the system's ESS beacon (`820_000_000 + sys_id`, if none exists yet) and its exterior
/// Acceleration Gate (`821_000_000 + sys_id`, 200 km outside the 75 km warp disruption bubble)
/// in K-space null-sec systems (`feat:pve.ess-grid-warp-mwd-restrictions`).
pub async fn ensure_ess_intrusion_site_balls(ctx: &ServerContext, sys_id: SolarSystemId) {
    if !is_kspace_nullsec(&ctx.sde, sys_id) {
        return;
    }
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return;
    };
    let balls = sys_handle.list_balls().await.unwrap_or_default();
    let ess_pos = if let Some(existing) = balls.iter().find(|b| is_ess_beacon_ball(b, sys_id)) {
        existing.position
    } else {
        let pos = DVec3::new(50_000_000_000.0, 50_000_000_000.0, 0.0);
        let ess_id = ESS_BEACON_ID_BASE + i64::from(sys_id);
        let ess_meta = SlimItemMeta {
            group_id: 4079,
            category_id: 2,
            owner_id: 1,
            char_id: None,
            corp_id: -1,
            alliance_id: -1,
            security_status: 0.0,
            is_cloaked: false,
            ..Default::default()
        };
        let _ = crate::domain::combat_ops::spawn_entity_in_ballpark(
            ctx,
            &sys_handle,
            crate::domain::combat_ops::SpawnEntityInBallparkRequest {
                entity_id: Some(ess_id),
                db_item: None,
                ball: Ball {
                    id: ess_id,
                    type_id: ESS_BEACON_TYPE_ID,
                    position: pos,
                    velocity: DVec3::ZERO,
                    max_velocity: 0.0,
                    inertia: 1.0,
                    mass: 50_000_000.0,
                    radius: 500.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Rigid,
                },
                payload: crate::domain::combat_ops::SpawnBallPayload::Meta {
                    combat_state: ctx.build_type_combat_state(ESS_BEACON_TYPE_ID),
                    slim_meta: ess_meta,
                },
                mark_non_interactive: false,
            },
        )
        .await;
        pos
    };

    let gate_id = ESS_GATE_ID_BASE + i64::from(sys_id);
    if !balls.iter().any(|b| b.id == gate_id) {
        let gate_pos = ess_pos + DVec3::new(200_000.0, 0.0, 0.0);
        let gate_meta = SlimItemMeta {
            group_id: 366,
            category_id: 2,
            owner_id: 1,
            char_id: None,
            corp_id: -1,
            alliance_id: -1,
            security_status: 0.0,
            is_cloaked: false,
            ..Default::default()
        };
        let _ = crate::domain::combat_ops::spawn_entity_in_ballpark(
            ctx,
            &sys_handle,
            crate::domain::combat_ops::SpawnEntityInBallparkRequest {
                entity_id: Some(gate_id),
                db_item: None,
                ball: Ball {
                    id: gate_id,
                    type_id: ESS_GATE_TYPE_ID,
                    position: gate_pos,
                    velocity: DVec3::ZERO,
                    max_velocity: 0.0,
                    inertia: 1.0,
                    mass: 50_000_000.0,
                    radius: 500.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Rigid,
                },
                payload: crate::domain::combat_ops::SpawnBallPayload::Meta {
                    combat_state: ctx.build_type_combat_state(ESS_GATE_TYPE_ID),
                    slim_meta: gate_meta,
                },
                mark_non_interactive: false,
            },
        )
        .await;
    }
}

/// Handles `ActivateAccelerationGate` for a null-sec ESS intrusion site gate (`821_000_000 + sys_id`),
/// enforcing tackle/immobilization/warp/session-change checks, `<= 2,500 m` gate proximity, and
/// combat hull group eligibility (`ESS_ALLOWED_SHIP_GROUP_IDS`), decloaking the ship and warping it
/// onto the ESS grid (`feat:pve.ess-grid-warp-mwd-restrictions`).
/// Fallback Macho `OnGodmaShipEffect`/`OnSpecialFX` deactivation emitter used only if ESS forced
/// decloak stripped a cloak module that did not already emit via `wire_module_deactivation_hook`.
fn emit_ess_fallback_cloak_deactivation(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    mid: i64,
    mtid: TypeId,
    is_covert: bool,
) {
    let now = ctx.now_system_sim_filetime(Some(sys_id));
    let observers = ctx.space_observer_chars_for_ship(ship_id, char_id);
    let eff_name = if is_covert {
        "cloakingWarpSafe"
    } else {
        "cloaking"
    };
    let effect_id = ctx
        .effect_id_for_module(mtid, Some(eff_name))
        .or_else(|| ctx.effect_id_for_module(mtid, None))
        .unwrap_or(0);
    let environment = PyRep::Tuple(vec![
        PyRep::Integer(mid),
        PyRep::Integer(char_id),
        PyRep::Integer(ship_id),
        PyRep::None,
        PyRep::None,
        PyRep::List(vec![]),
        PyRep::Integer(effect_id),
    ]);
    ctx.emit_typed(
        crate::router::NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnGodmaShipEffect {
            item_id: mid,
            effect_id,
            t: now,
            start: 0,
            active: 0,
            environment,
            start_time: now,
            duration: 0.0,
            repeat: 0,
            error: PyRep::None,
            actual_stop_time: None,
        },
    );
    let (sfx_guid, is_offensive) = crate::router::binding::special_fx_guid_for_module_sde(
        &ctx.sde,
        mtid,
        effect_id,
        Some(eff_name),
    )
    .unwrap_or_else(|| ("effects.Cloak".to_string(), false));
    if let Some(scene) = crate::router::notify_registry::BallparkScene::try_solar_system(sys_id) {
        let sfx_notif = crate::router::notify_registry::OnSpecialFX {
            scene,
            ship_id,
            module_id: Some(mid),
            module_type_id: Some(i64::from(mtid)),
            target_id: None,
            other_type_id: None,
            guid: sfx_guid,
            is_offensive,
            start: 0,
            active: 0,
            duration: 0.0,
            repeat: 0,
            start_time: now,
            time_from_start: 0.0,
            graphic_info: None,
        };
        ctx.emit_typed(
            crate::router::NotificationTarget::Character(char_id),
            sfx_notif.clone(),
        );
        for &(obs_cid, _) in &observers {
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(obs_cid),
                sfx_notif.clone(),
            );
        }
    }
}

/// Pure notification decision plan for ESS acceleration-gate decloak (`PVE-172`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct EssDecloakNotificationPlan {
    decloaked: bool,
    emit_cloak_ball_off: bool,
    emit_special_fx_off: bool,
    emit_jump_cloak_cancelled: bool,
    emit_proximity_force_deactivated: bool,
    fallback_godma_cloaks: Vec<(i64, TypeId, bool)>,
}

fn plan_ess_decloak_notifications(
    events: &crate::system_actor::ProtectionBreakEvents,
    pre_was_ballpark_cloaked: bool,
    all_cloaks: &[(i64, TypeId, bool, bool)],
) -> EssDecloakNotificationPlan {
    let has_module_cloaks = !all_cloaks.is_empty();
    let decloaked = events.any_cloak_broken() || has_module_cloaks;
    let non_gate_module_decloaked = has_module_cloaks
        || (!events.gate_cloak_broken
            && (events.non_gate_cloak_broken || events.covert_cloak_broken));
    let fallback_godma_cloaks = if decloaked {
        all_cloaks
            .iter()
            .filter(|&&(_, _, _, notified_by_hook)| !notified_by_hook)
            .map(|&(mid, mtid, is_covert, _)| (mid, mtid, is_covert))
            .collect()
    } else {
        Vec::new()
    };
    EssDecloakNotificationPlan {
        decloaked,
        emit_cloak_ball_off: decloaked && !pre_was_ballpark_cloaked && !events.gate_cloak_broken,
        emit_special_fx_off: decloaked && !events.gate_cloak_broken && non_gate_module_decloaked,
        emit_jump_cloak_cancelled: decloaked && events.should_emit_jump_cloak_cancelled(),
        emit_proximity_force_deactivated: decloaked && non_gate_module_decloaked,
        fallback_godma_cloaks,
    }
}

/// Force-decloaks an eligible ship entering an ESS acceleration gate atomically via
/// `SystemHandle::force_decloak`, clearing cloak cycles, `ball_slim_meta.is_cloaked`, and fitted
/// cloak `module_active_states` without overwriting concurrent HP, capacitor, or tackle state,
/// while applying effective Attr 669 reactivation delay and emitting Destiny/Godma notifications.
///
/// Propagates actor errors (`PVE-130`/`PVE-171`) so the ship cannot warp into the ESS grid while
/// actor decloak failed.
async fn force_decloak_on_ess_gate_activation(
    ctx: &ServerContext,
    sys_handle: &crate::system_actor::SystemHandle,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
) -> Result<(), BridgeRpcError> {
    let (pre_was_ballpark_cloaked, pre_has_slim_identity) = {
        let view = sys_handle.view();
        (
            view.combat_state(ship_id)
                .is_some_and(|cs| cs.is_cloaked || cs.gate_cloak_remaining_ticks > 0),
            view.slim_meta(ship_id)
                .is_some_and(|m| m.char_id.is_some_and(|cid| cid > 0) || m.owner_id > 0),
        )
    };
    let fitted_cloaks =
        crate::services::space_nav_movement_guard::fitted_cloak_modules_read_only(
            ctx, char_id, ship_id,
        );
    let pre_actor_active_ids: std::collections::HashSet<i64> = fitted_cloaks
        .iter()
        .filter(|&&(mid, _, _, _)| ctx.systems.is_module_active_sync(sys_id, ship_id, mid))
        .map(|&(mid, _, _, _)| mid)
        .collect();
    let ship_fit = (!fitted_cloaks.is_empty())
        .then(|| ctx.get_or_rebuild_ship_fitting(char_id, ship_id).ok())
        .flatten();
    let compute_react_delay_s = |mid: i64, mtid: TypeId| -> f64 {
        let react_attr = crate::services::inventory_fitting::fitting_module_cycles::ATTR_REACTIVATION_DELAY;
        let react_delay_ms = ship_fit
            .as_ref()
            .map(|fit| {
                fit.build_effective_module_state(mid, mtid, false, &ctx.sde)
                    .get_attribute(react_attr, &ctx.sde)
            })
            .or_else(|| {
                ctx.sde
                    .types
                    .get(&mtid)
                    .and_then(|t| t.default_attributes.get(&react_attr).copied())
            })
            .unwrap_or(0.0);
        if react_delay_ms.is_finite() && react_delay_ms > 0.0 {
            react_delay_ms / 1000.0
        } else {
            0.0
        }
    };

    let events = sys_handle
        .force_decloak(
            ship_id,
            Some(char_id),
            crate::system_actor::ProtectionBreakReason::EssGateEntry,
            ctx.now_unix(),
        )
        .await
        .map_err(|err| {
            tracing::warn!(
                sys_id,
                char_id,
                ship_id,
                error = %err,
                "ESS acceleration gate force_decloak actor call failed"
            );
            BridgeRpcError::with_client_error(
                "SystemUnavailable",
                format!("Failed to decloak ship {ship_id} before ESS gate activation: {err}"),
                eve_proto::ClientError::CustomInfo(
                    "Solar system simulation is temporarily unavailable".to_owned(),
                ),
            )
        })?;

    let hook_installed = ctx
        .systems
        .module_deactivation_hook
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .is_some();
    let db_knows_ship_owner = ctx.db.with_snapshot(|snap| {
        snap.characters.values().any(|c| c.active_ship_id == ship_id)
            || snap.items.contains_key(&ship_id)
    });

    // Collect `(mid, mtid, is_covert, notified_by_actor_hook)` from actor-removed cycles plus any
    // DB-active fitted cloaks missed if actor SDE/DB state was absent.
    let mut all_cloaks: Vec<(i64, TypeId, bool, bool)> = Vec::new();
    for rc in &events.removed_cloak_cycles {
        let hook_notified = hook_installed
            && rc.module_id >= 0
            && (pre_actor_active_ids.contains(&rc.module_id)
                || pre_has_slim_identity
                || db_knows_ship_owner);
        all_cloaks.push((rc.module_id, rc.module_type_id, rc.is_covert, hook_notified));
    }
    for &(mid, mtid, is_covert, in_db) in &fitted_cloaks {
        if in_db && !all_cloaks.iter().any(|&(existing, _, _, _)| existing == mid) {
            all_cloaks.push((mid, mtid, is_covert, false));
        }
    }

    if !all_cloaks.is_empty() {
        let needs_db_cleanup = ctx.db.with_snapshot(|snap| {
            let fit_rec = snap.ship_fit_inputs.get(&ship_id);
            all_cloaks.iter().any(|&(mid, _, _, _)| {
                snap.module_active_states.contains(&mid)
                    || snap.module_active_charges.contains_key(&mid)
                    || fit_rec.is_some_and(|r| r.overloaded_modules.contains(&mid))
            })
        });
        if needs_db_cleanup {
            ctx.db.with_mut_snapshot(|snap| {
                for &(mid, _, _, _) in &all_cloaks {
                    snap.module_active_states.remove(&mid);
                    snap.module_active_charges.remove(&mid);
                    ServerContext::clear_persisted_module_overload(snap, ship_id, mid);
                }
            });
        }
        ctx.invalidate_ship_fitting(ship_id);

        // Replace any unbonused raw-SDE cooldown inserted by `wire_module_deactivation_hook` with
        // effective ShipFittingEngine Attr 669 (`5s` Recon/T3C bonus or dynamic overrides, #1431).
        for &(mid, mtid, _, _) in &all_cloaks {
            ctx.remove_module_reactivation_delay(ship_id, mid, mtid);
        }
        for &(mid, mtid, _, _) in &all_cloaks {
            let react_delay_s = compute_react_delay_s(mid, mtid);
            if react_delay_s > 0.0 {
                ctx.record_module_reactivation_delay(ship_id, mid, react_delay_s);
            }
        }
    }

    let plan = plan_ess_decloak_notifications(&events, pre_was_ballpark_cloaked, &all_cloaks);
    if !plan.decloaked {
        return Ok(());
    }

    if plan.emit_cloak_ball_off {
        if !sys_handle
            .emit_destiny_event(
                ship_id,
                eve_destiny::DestinyEvent::CloakBall {
                    ball_id: ship_id,
                    cloaked: 0,
                },
            )
            .await
        {
            tracing::warn!(
                sys_id,
                char_id,
                ship_id,
                "ESS gate decloak failed to emit CloakBall(0) destiny event"
            );
        }
    }
    if plan.emit_special_fx_off {
        if !sys_handle
            .emit_destiny_event(
                ship_id,
                eve_destiny::DestinyEvent::OnSpecialFX {
                    ball_id: ship_id,
                    module_id: all_cloaks.first().map(|&(m, _, _, _)| m),
                    guid: "effects.Cloak".to_string(),
                    is_active: false,
                },
            )
            .await
        {
            tracing::warn!(
                sys_id,
                char_id,
                ship_id,
                "ESS gate decloak failed to emit OnSpecialFX off destiny event"
            );
        }
    }

    for &(mid, mtid, is_covert) in &plan.fallback_godma_cloaks {
        emit_ess_fallback_cloak_deactivation(ctx, sys_id, char_id, ship_id, mid, mtid, is_covert);
    }

    if plan.emit_jump_cloak_cancelled {
        crate::services::notify_emitters_space_dungeons::emit_warp_cloak_or_invuln_cancelled(
            ctx, char_id, ship_id, true, false,
        );
    }

    let cloak_recorded = ctx.db.with_snapshot(|snap| {
        crate::services::mobile_deployables::read_deployable_state_snap(snap)
            .cloak_activated_unix
            .contains_key(&ship_id)
    });
    if cloak_recorded {
        crate::services::mobile_deployables_ext::clear_ship_cloak_activated(ctx, ship_id);
    }
    if plan.emit_proximity_force_deactivated {
        crate::services::notify_emitters_space_dungeons::emit_cloak_module_force_deactivated(
            ctx,
            char_id,
            ESS_DECLOAK_PROXIMITY_REASON,
            ESS_DECLOAK_PROXIMITY_DISTANCE_M,
        );
    }
    Ok(())
}

fn ess_system_unavailable_err(message: String) -> BridgeRpcError {
    BridgeRpcError::with_client_error(
        "SystemUnavailable",
        message,
        eve_proto::ClientError::CustomInfo(
            "Solar system simulation is temporarily unavailable".to_owned(),
        ),
    )
}

pub async fn try_activate_ess_acceleration_gate(
    ctx: &ServerContext,
    char_id: CharacterId,
    sys_id: SolarSystemId,
    ship_id: ItemId,
    gate_id: ItemId,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if !is_kspace_nullsec(&ctx.sde, sys_id) || gate_id != ESS_GATE_ID_BASE + i64::from(sys_id) {
        return None;
    }
    ensure_ess_intrusion_site_balls(ctx, sys_id).await;
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return Some(Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(sys_id),
            "ess_reserve_bank",
            "Ship is not in space",
        )));
    };
    let Some((current_tick, ship_ball)) = sys_handle.get_ball_snapshot(ship_id).await.ok().flatten() else {
        return Some(Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(sys_id),
            "ess_reserve_bank",
            "Ship is not in space",
        )));
    };
    if crate::services::space_destiny::check_session_change_timer_active(
        ctx,
        char_id,
        ctx.now_unix(),
        Some((sys_id, current_tick)),
    )
    .is_some()
    {
        return Some(Err(BridgeRpcError::user_error("SessionChangeInProgress")));
    }
    if let Err(e) = ctx
        .validate_ship_movement(
            char_id,
            ship_id,
            crate::services::space_nav_movement_guard::MovementIntent::AccelerationGate {
                sys_id,
                kind: crate::services::space_nav_movement_guard::AccelerationGateKind::EssBank,
            },
        )
        .await
    {
        return Some(Err(e));
    }
    let Some((_, gate_ball)) = sys_handle.get_ball_snapshot(gate_id).await.ok().flatten() else {
        return Some(Err(BridgeRpcError {
            code: "GateNotFound".into(),
            message: format!("ESS acceleration gate {gate_id} is not present in system {sys_id}"),
            client_error: None,
        }));
    };
    let dist = ship_ball.position.distance(gate_ball.position);
    if dist > 2_500.0 {
        return Some(Err(BridgeRpcError {
            code: "OutsideGateActivationRange".into(),
            message: format!("Ship is {dist:.1} m from ESS gate (must be <= 2500 m)"),
            client_error: None,
        }));
    }
    if !is_ess_gate_eligible_hull(&ctx.sde, ship_ball.type_id) {
        return Some(Err(BridgeRpcError {
            code: "ShipRestrictedByEssGate".into(),
            message: "ESS acceleration gate admits only eligible combat Tactical Destroyer, Cruiser, Battlecruiser, and Battleship hulls".into(),
            client_error: None,
        }));
    }
    if let Err(err) =
        force_decloak_on_ess_gate_activation(ctx, &sys_handle, sys_id, char_id, ship_id).await
    {
        return Some(Err(err));
    }
    let balls = match sys_handle.list_balls().await {
        Ok(balls) => balls,
        Err(err) => {
            return Some(Err(ess_system_unavailable_err(format!(
                "Failed to inspect ESS gate grid balls for ship {ship_id}: {err}"
            ))));
        }
    };
    let ess_pos = balls
        .iter()
        .find(|b| is_ess_beacon_ball(b, sys_id))
        .map(|b| b.position)
        .unwrap_or_else(|| gate_ball.position - DVec3::new(200_000.0, 0.0, 0.0));
    let landing_pos = ess_pos + DVec3::new(1_500.0, 0.0, 0.0);
    let mut warp_mode = MovementMode::new_warp(ship_ball.position, landing_pos, 3.0);
    if let MovementMode::Warp { ref mut phase, .. } = warp_mode {
        *phase = eve_destiny::WarpPhase::Accelerating;
    }
    if let Err(err) = sys_handle
        .set_warp_movement_mode(
            ship_id,
            warp_mode,
            crate::system_actor::WarpProvenance::PlayerOrFleetWarp,
        )
        .await
    {
        if let Some(warp_err) = crate::services::nav_warp_interdiction::map_actor_warp_rejection(
            eve_proto::WarpCommand::WarpTo,
            Some(ship_id),
            "ActivateEssGate",
            None,
            &err,
        ) {
            return Some(Err(warp_err));
        }
        let mapped = match crate::services::inventory_fitting::fitting_module_cycles::classify_actor_rejection(&err) {
            crate::services::inventory_fitting::fitting_module_cycles::ActorRejectionKind::WarpScrambled => {
                BridgeRpcError::with_client_error(
                    "WarpScrambled",
                    err,
                    eve_proto::ClientError::user(eve_proto::UserErrorKey::WarpScrambled),
                )
            }
            crate::services::inventory_fitting::fitting_module_cycles::ActorRejectionKind::CloakedCannotWarp => {
                BridgeRpcError::with_client_error(
                    "CloakedCannotWarp",
                    err,
                    eve_proto::ClientError::user(eve_proto::UserErrorKey::ShipCloaked),
                )
            }
            crate::services::inventory_fitting::fitting_module_cycles::ActorRejectionKind::ShipNotInSpace => {
                BridgeRpcError::ship_not_in_space(
                    ship_id,
                    Some(char_id),
                    Some(sys_id),
                    "ActivateEssGate",
                    err,
                )
            }
            _ => ess_system_unavailable_err(format!(
                "Failed to initiate ESS gate warp for ship {ship_id}: {err}"
            )),
        };
        return Some(Err(mapped));
    }
    crate::services::space_destiny::track_player_or_fleet_warp(&sys_handle, ship_id, char_id);
    Some(Ok(PyRep::keyval([
        ("success", PyRep::Bool(true)),
        ("gateID", PyRep::Integer(gate_id)),
        ("destinationX", PyRep::Real(landing_pos.x)),
        ("destinationY", PyRep::Real(landing_pos.y)),
        ("destinationZ", PyRep::Real(landing_pos.z)),
    ])))
}

/// Blocks direct warps from outside onto the 75 km ESS intrusion grid without using the ESS
/// acceleration gate (`feat:pve.ess-grid-warp-mwd-restrictions`).
pub async fn check_ess_warp_destination_allowed(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    anchor_pos: DVec3,
    landing_pos: DVec3,
) -> Result<(), BridgeRpcError> {
    if !is_kspace_nullsec(&ctx.sde, sys_id) {
        return Ok(());
    }
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return Ok(());
    };
    let balls = sys_handle.list_balls().await.unwrap_or_default();
    let hits_bubble = balls.iter().any(|b| {
        is_ess_beacon_ball(b, sys_id)
            && (b.position.distance(anchor_pos) <= ESS_INTRUSION_BUBBLE_RADIUS_M
                || b.position.distance(landing_pos) <= ESS_INTRUSION_BUBBLE_RADIUS_M)
    });
    if hits_bubble {
        return Err(BridgeRpcError {
            code: "EssIntrusionBubbleWarpBlocked".into(),
            message: "Cannot warp directly onto the 75 km ESS intrusion grid; use the ESS acceleration gate".into(),
            client_error: None,
        });
    }
    Ok(())
}

/// Checks if a ship is inside the ESS intrusion bubble (`75 km` for warp/MWD/MJD/cyno/filament,
/// `500 km` for cloaking; `feat:pve.ess-grid-warp-mwd-restrictions`).
pub async fn check_ess_intrusion_bubble_restriction(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    ship_id: ItemId,
    action: &str,
) -> Result<(), BridgeRpcError> {
    if !is_kspace_nullsec(&ctx.sde, sys_id) {
        return Ok(());
    }
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return Ok(());
    };
    let Some((_, ship_ball)) = sys_handle.get_ball_snapshot(ship_id).await.ok().flatten() else {
        return Ok(());
    };
    let radius = if action == "cloak" {
        ESS_NO_CLOAK_RADIUS_M
    } else {
        ESS_INTRUSION_BUBBLE_RADIUS_M
    };
    let balls = sys_handle.list_balls().await.unwrap_or_default();
    let in_bubble = balls.iter().any(|b| {
        is_ess_beacon_ball(b, sys_id) && b.position.distance(ship_ball.position) <= radius
    });
    if !in_bubble {
        return Ok(());
    }
    let (code, msg) = match action {
        "warp" => (
            "EssIntrusionBubbleWarpBlocked",
            "Warping is disabled inside the 75 km ESS intrusion bubble",
        ),
        "mwd" => (
            "EssIntrusionBubbleMwdBlocked",
            "Microwarpdrives are disabled inside the 75 km ESS intrusion bubble",
        ),
        "mjd" => (
            "EssIntrusionBubbleMjdBlocked",
            "Micro Jump Drives are disabled inside the 75 km ESS intrusion bubble",
        ),
        "cloak" => (
            "EssIntrusionBubbleCloakBlocked",
            "Cloaking is disabled within 500 km of the ESS beacon",
        ),
        "cyno" => (
            "EssIntrusionBubbleCynoBlocked",
            "Cynosural fields cannot be lit inside the 75 km ESS intrusion bubble",
        ),
        _ => (
            "EssIntrusionBubbleRestricted",
            "Action is disabled inside the 75 km ESS intrusion bubble",
        ),
    };
    Err(BridgeRpcError {
        code: code.into(),
        message: msg.into(),
        client_error: None,
    })
}

pub async fn check_ess_module_activation_allowed(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    ship_id: ItemId,
    mod_type: &eve_sde::InvType,
    effect_name: &str,
) -> Result<(), BridgeRpcError> {
    let class = crate::services::inventory_fitting::fitting_module_cycles::classify_module_cycle(
        &ctx.sde, mod_type,
    );
    let action = if class.is_cloaking_device {
        Some("cloak")
    } else if class.is_cyno_generator {
        Some("cyno")
    } else if class.is_mjd {
        Some("mjd")
    } else if class.is_mwd || effect_name == "moduleBonusMicrowarpdrive" {
        Some("mwd")
    } else {
        None
    };
    if let Some(act) = action {
        check_ess_intrusion_bubble_restriction(ctx, sys_id, ship_id, act).await?;
    }
    Ok(())
}

pub fn record_ess_main_bank_contribution(
    st: &mut eve_db::SystemDynamicState,
    char_id: CharacterId,
    added_cents: i64,
    now_unix: u64,
) {
    if added_cents <= 0 {
        return;
    }
    if st.ess_cycle_started_unix == 0 {
        st.ess_cycle_started_unix = now_unix;
    }
    let entry = st.ess_main_bank_contributors.entry(char_id).or_insert(0);
    *entry = entry.saturating_add(added_cents);
}

/// Distributes accumulated ESS Main Bank ISK every 2h45m (`9_900` s) when not currently being hacked
/// (`feat:pve.ess-main-bank-autopayout`), conserving 100% of ISK cents across valid contributors.
pub fn tick_ess_main_bank_autopayout(ctx: &ServerContext, now_unix: u64) -> usize {
    let has_due = ctx.db.with_snapshot(|snap| {
        snap.system_states.values().any(|st| {
            !st.ess_main_bank_contributors.is_empty()
                && st.ess_cycle_started_unix > 0
                && now_unix.saturating_sub(st.ess_cycle_started_unix)
                    >= ESS_MAIN_BANK_AUTOPAYOUT_SECS
        })
    });
    if !has_due {
        return 0;
    }
    let (paid_events, _acct_changes): (Vec<(SolarSystemId, f64, f64)>, Vec<(CharacterId, f64)>) =
        ctx.db.with_mut_snapshot(|snap| {
            let sys_ids: Vec<SolarSystemId> = snap
                .system_states
                .iter()
                .filter(|(_, st)| {
                    !st.ess_main_bank_contributors.is_empty()
                        && st.ess_cycle_started_unix > 0
                        && now_unix.saturating_sub(st.ess_cycle_started_unix) >= ESS_MAIN_BANK_AUTOPAYOUT_SECS
                })
                .map(|(&sid, _)| sid)
                .collect();
            let mut events = Vec::new();
            let mut changes = Vec::new();
            for sys_id in sys_ids {
                let valid_chars = |cid: CharacterId| snap.characters.contains_key(&cid);
                let existing_contribs: Vec<(CharacterId, i64)> = snap
                    .system_states
                    .get(&sys_id)
                    .map(|st| {
                        st.ess_main_bank_contributors
                            .iter()
                            .filter(|(&cid, &c)| c > 0 && valid_chars(cid))
                            .map(|(&cid, &c)| (cid, c))
                            .collect()
                    })
                    .unwrap_or_default();
                let total_contrib: i128 = existing_contribs.iter().map(|&(_, c)| i128::from(c)).sum();
                let Some((pool, post_reserve)) = snap.system_states.get_mut(&sys_id).and_then(|st| {
                    if st.ess_linked_character_id.is_some() || st.ess_main_bank.0 <= 0 {
                        return None;
                    }
                    if total_contrib <= 0 {
                        st.ess_main_bank_contributors.clear();
                        st.ess_cycle_started_unix = 0;
                        return None;
                    }
                    let pool = st.ess_main_bank.0;
                    st.ess_main_bank = IskCents(0);
                    let post_reserve = st.ess_reserve_bank.to_wire_f64();
                    st.ess_main_bank_contributors.clear();
                    st.ess_cycle_started_unix = 0;
                    Some((pool, post_reserve))
                }) else {
                    continue;
                };

                let mut payouts: Vec<(CharacterId, i64)> = existing_contribs
                    .iter()
                    .map(|&(cid, contrib)| {
                        let share = ((i128::from(pool) * i128::from(contrib)) / total_contrib) as i64;
                        (cid, share)
                    })
                    .collect();
                let distributed: i64 = payouts.iter().map(|&(_, s)| s).sum();
                let rem = pool.saturating_sub(distributed);
                if rem > 0 {
                    if let Some((top_idx, _)) = existing_contribs
                        .iter()
                        .enumerate()
                        .max_by_key(|&(_, &(cid, c))| (c, Reverse(cid)))
                    {
                        payouts[top_idx].1 = payouts[top_idx].1.saturating_add(rem);
                    }
                }

                for (cid, share) in payouts {
                    if share > 0 {
                        if let Some(ch) = snap.characters.get_mut(&cid) {
                            ch.balance = ch.balance.checked_add(IskCents(share)).unwrap_or(ch.balance);
                            let bal_after = ch.balance;
                            snap.append_journal(
                                cid,
                                "ESSMainBankPayout",
                                IskCents(share),
                                bal_after,
                                format!("ESS Main Bank 2h45m autopayout in system {sys_id}"),
                            );
                            changes.push((cid, bal_after.to_wire_f64()));
                        }
                    }
                }
                events.push((sys_id, 0.0, post_reserve));
            }
            (events, changes)
        });
    for &(sys_id, post_main, post_reserve) in &paid_events {
        let ess_data = PyRep::Dict(vec![
            (PyRep::String("solarSystemID".into()), PyRep::Integer(sys_id as i64)),
            (PyRep::String("mainBank".into()), PyRep::Real(post_main)),
            (PyRep::String("reserveBank".into()), PyRep::Real(post_reserve)),
        ]);
        super::notify_emitters_combat_ess_progression::emit_system_ess_data_changed(
            ctx,
            sys_id as i64,
            ess_data,
        );
    }
    paid_events.len()
}

/// Rejects `essMgr.RequestUnlockReserveBank` while an unlock window or active Reserve Bank link is open.
pub fn ensure_ess_reserve_bank_not_already_unlocked(
    snap: &WorldStateSnapshot,
    sys_id: SolarSystemId,
    now_unix: u64,
    rt_until: u64,
) -> Result<(), BridgeRpcError> {
    let pulse_st = super::space_destiny::get_ess_reserve_pulses(snap, sys_id);
    let eff_until = pulse_st.unlocked_until_unix.max(rt_until);
    let window_active = eff_until > now_unix;
    // An expired unlock window does not count as an active link even before the periodic
    // tick sweeps stale link state.
    let active_link =
        pulse_st.reserve_linked_character_id.is_some() && (eff_until == 0 || window_active);
    if active_link
        || (window_active && pulse_st.pulses_remaining > 0)
        || (rt_until > now_unix && pulse_st.unlocked_until_unix == 0)
    {
        return Err(BridgeRpcError {
            code: "EssReserveBankAlreadyUnlocked".into(),
            message: "ESS Reserve Bank is already unlocked or has an active link".into(),
            client_error: None,
        });
    }
    Ok(())
}

// DERIVED: EVE Uni Wiki (`Encounter_Surveillance_System.wiki`) states Reserve Bank ISK is
// "paid out over time at a rate that spools up and then drops down" without publishing exact
// per-minute curve weights. Weight `w(i, N)` ramps linearly from `100` at pulse `1` up to `300`
// at `peak = (4 * N) / 5` (80% through the window) and tapers down to `150` at pulse `N`.
// Telescoping ratio `available * w(k, N) / sum_{j=k..=N} w(j, N)` spools up (`pulse_2 > pulse_1`),
// drops down after peak, and conserves 100% of remaining integer `IskCents` on pulse `N`.
pub fn ess_reserve_pulse_weight(pulse_idx_1based: u32, pulses_total: u32) -> u64 {
    let n = pulses_total.max(1) as u64;
    let i = pulse_idx_1based.clamp(1, pulses_total.max(1)) as u64;
    let peak = ((4 * n) / 5).max(1);
    if i <= peak {
        if peak <= 1 {
            300
        } else {
            100 + (200 * (i - 1)) / (peak - 1)
        }
    } else {
        let tail_len = (n - peak).max(1);
        300 - (150 * (i - peak)) / tail_len
    }
}

pub fn compute_ess_reserve_pulse_payout_cents(
    available_cents: i64,
    pulses_total: u32,
    pulses_remaining: u32,
) -> i64 {
    if available_cents <= 0 || pulses_remaining == 0 {
        return 0;
    }
    let total = pulses_total.max(pulses_remaining).max(1);
    let current_idx = total.saturating_sub(pulses_remaining).saturating_add(1);
    let cur_w = ess_reserve_pulse_weight(current_idx, total) as i128;
    let rem_sum: i128 = (current_idx..=total)
        .map(|idx| ess_reserve_pulse_weight(idx, total) as i128)
        .sum();
    if rem_sum <= 0 {
        return available_cents;
    }
    let raw = ((available_cents as i128) * cur_w) / rem_sum;
    (raw as i64).clamp(1, available_cents)
}

/// Streams 60-second ESS Reserve Bank pulses from `tick_background_cluster` while verifying
/// active `<= 2,500 m` ship proximity to the ESS beacon and emitting `OnReserveBankPlayerLinkDisconnected`
/// strictly upon link termination (`feat:pve.ess-reserve-bank-key-tiers`).
pub async fn tick_ess_reserve_bank_links(ctx: &ServerContext, now_unix: u64) -> usize {
    let _ = super::encounter_surveillance_system::tick_ess_main_bank_links(ctx).await;
    // Sweep expired unlocked Reserve Bank windows even when no pilot is currently linked so
    // stale pulse/unlock fields cannot persist across window boundaries.
    let expired_unlinked: Vec<SolarSystemId> = ctx.db.with_snapshot(|snap| {
        let mut sids = Vec::new();
        for (&sid, st) in &snap.mining_and_ess_state.ess_reserve_pulses {
            if st.reserve_linked_character_id.is_some() {
                continue;
            }
            let rt_until = snap
                .combat_crimewatch_state
                .ess_reserve_unlocked_until
                .get(&sid)
                .copied()
                .unwrap_or(0);
            let eff_until = st.unlocked_until_unix.max(rt_until);
            if eff_until > 0 && now_unix >= eff_until {
                sids.push(sid);
            }
        }
        for (&sid, &rt_until) in &snap.combat_crimewatch_state.ess_reserve_unlocked_until {
            if rt_until > 0
                && now_unix >= rt_until
                && !sids.contains(&sid)
                && snap
                    .mining_and_ess_state
                    .ess_reserve_pulses
                    .get(&sid)
                    .map_or(true, |st| st.reserve_linked_character_id.is_none())
            {
                sids.push(sid);
            }
        }
        sids
    });
    if !expired_unlinked.is_empty() {
        ctx.db.with_mut_snapshot(|snap| {
            for sid in expired_unlinked {
                let mut pulse_st = super::space_destiny::get_ess_reserve_pulses(snap, sid);
                let rt_until = snap
                    .combat_crimewatch_state
                    .ess_reserve_unlocked_until
                    .get(&sid)
                    .copied()
                    .unwrap_or(0);
                let eff_until = pulse_st.unlocked_until_unix.max(rt_until);
                if pulse_st.reserve_linked_character_id.is_none()
                    && eff_until > 0
                    && now_unix >= eff_until
                {
                    pulse_st.unlocked_until_unix = 0;
                    pulse_st.pulses_remaining = 0;
                    pulse_st.pulses_total = 0;
                    pulse_st.last_pulse_sec = None;
                    super::space_destiny::set_ess_reserve_pulses(snap, sid, &pulse_st);
                    snap.combat_crimewatch_state
                        .ess_reserve_unlocked_until
                        .remove(&sid);
                }
            }
        });
    }
    let active_systems: Vec<(SolarSystemId, CharacterId)> = ctx.db.with_snapshot(|snap| {
        snap.mining_and_ess_state
            .ess_reserve_pulses
            .iter()
            .filter_map(|(&sid, st)| st.reserve_linked_character_id.map(|cid| (sid, cid)))
            .collect()
    });
    let mut processed = 0usize;
    for (sys_id, char_id) in active_systems {
        let ship_id_opt = ctx.db.with_snapshot(|snap| {
            let ch = snap.characters.get(&char_id)?;
            if ch.solar_system_id != sys_id || ch.station_id.is_some() || ch.structure_id.is_some() || ch.active_ship_id <= 0 {
                return None;
            }
            Some(ch.active_ship_id)
        });
        let mut range_ok = false;
        if let Some(ship_id) = ship_id_opt {
            if let Some(sys_h) = ctx.systems.get_handle(sys_id) {
                if let Some((_, ship_ball)) = sys_h.get_ball_snapshot(ship_id).await.ok().flatten() {
                    if !matches!(ship_ball.mode, MovementMode::Warp { .. }) {
                        let balls = sys_h.list_balls().await.unwrap_or_default();
                        if let Some(ess) = balls.into_iter().find(|b| {
                            b.type_id == ESS_BEACON_TYPE_ID || b.type_id == 56002 || b.id == ESS_BEACON_ID_BASE + sys_id as i64
                        }) {
                            range_ok = ship_ball.position.distance(ess.position) <= 2_500.0;
                        }
                    }
                }
            }
        }
        if !range_ok {
            let (severed, expired_cleared) = ctx.db.with_mut_snapshot(|snap| {
                let mut pulse_st = super::space_destiny::get_ess_reserve_pulses(snap, sys_id);
                if pulse_st.reserve_linked_character_id != Some(char_id) {
                    return (false, false);
                }
                let rt_until = snap
                    .combat_crimewatch_state
                    .ess_reserve_unlocked_until
                    .get(&sys_id)
                    .copied()
                    .unwrap_or(0);
                let eff_until = pulse_st.unlocked_until_unix.max(rt_until);
                let window_expired = eff_until > 0 && now_unix >= eff_until;
                pulse_st.reserve_linked_character_id = None;
                pulse_st.reserve_link_started_tick = None;
                pulse_st.link_started_unix = None;
                if pulse_st.pulses_remaining == 0 || window_expired {
                    pulse_st.unlocked_until_unix = 0;
                    pulse_st.pulses_remaining = 0;
                    pulse_st.pulses_total = 0;
                    pulse_st.last_pulse_sec = None;
                    snap.combat_crimewatch_state
                        .ess_reserve_unlocked_until
                        .remove(&sys_id);
                }
                super::space_destiny::set_ess_reserve_pulses(snap, sys_id, &pulse_st);
                (true, window_expired)
            });
            if severed {
                let disconnect_reason = if expired_cleared { 0 } else { 1 };
                super::notify_emitters_combat_ess_progression::emit_reserve_bank_player_link_disconnected(ctx, char_id, sys_id, disconnect_reason);
            }
            continue;
        }

        let (pulse_payouts, _bal_wire, post_banks, terminated) =
            ctx.db.with_mut_snapshot(|snap| {
                let rt_until = snap
                    .combat_crimewatch_state
                    .ess_reserve_unlocked_until
                    .get(&sys_id)
                    .copied()
                    .unwrap_or(0);
                let mut pulse_st = super::space_destiny::get_ess_reserve_pulses(snap, sys_id);
                if pulse_st.reserve_linked_character_id != Some(char_id) {
                    return (Vec::new(), None, None, false);
                }
                let eff_until = pulse_st.unlocked_until_unix.max(rt_until);
                let link_start = pulse_st.link_started_unix.unwrap_or(now_unix);
                let mut anchor = pulse_st
                    .last_pulse_sec
                    .map(|l| l.max(link_start))
                    .unwrap_or(link_start);
                let cap_now = if eff_until > 0 { now_unix.min(eff_until) } else { now_unix };
                let due_count = ((cap_now.saturating_sub(anchor)) / 60)
                    .min(u64::from(pulse_st.pulses_remaining))
                    .min(45) as u32;
                let mut payouts = Vec::new();
                let mut last_bal_wire = None;
                for _ in 0..due_count {
                    let avail = snap
                        .system_states
                        .get(&sys_id)
                        .map(|s| s.ess_reserve_bank.0)
                        .unwrap_or(0);
                    if avail <= 0 || pulse_st.pulses_remaining == 0 {
                        break;
                    }
                    let p = compute_ess_reserve_pulse_payout_cents(
                        avail,
                        pulse_st.pulses_total,
                        pulse_st.pulses_remaining,
                    );
                    if let Some(st) = snap.system_states.get_mut(&sys_id) {
                        st.ess_reserve_bank = IskCents(st.ess_reserve_bank.0.saturating_sub(p));
                    }
                    pulse_st.pulses_remaining = pulse_st.pulses_remaining.saturating_sub(1);
                    anchor = anchor.saturating_add(60);
                    pulse_st.last_pulse_sec = Some(anchor);
                    if let Some(ch) = snap.characters.get_mut(&char_id) {
                        ch.balance = ch.balance.checked_add(IskCents(p)).unwrap_or(ch.balance);
                        let bal_after = ch.balance;
                        last_bal_wire = Some(bal_after.to_wire_f64());
                        let j_id = snap.append_journal(
                            char_id,
                            "ESSReserveBankPayout",
                            IskCents(p),
                            bal_after,
                            format!("ESS Reserve Bank pulse payout in system {sys_id}"),
                        );
                        snap.wallet_journal_timestamps.insert(j_id, anchor);
                    }
                    payouts.push((IskCents(p).to_wire_f64(), anchor));
                }
                let rem_bank = snap
                    .system_states
                    .get(&sys_id)
                    .map(|s| s.ess_reserve_bank.0)
                    .unwrap_or(0);
                let window_expired = eff_until > 0 && now_unix >= eff_until;
                let term = pulse_st.pulses_remaining == 0 || rem_bank <= 0 || window_expired;
                if term {
                    pulse_st.reserve_linked_character_id = None;
                    pulse_st.reserve_link_started_tick = None;
                    pulse_st.link_started_unix = None;
                    if pulse_st.pulses_remaining == 0 || window_expired {
                        pulse_st.unlocked_until_unix = 0;
                        pulse_st.pulses_remaining = 0;
                        pulse_st.pulses_total = 0;
                        pulse_st.last_pulse_sec = None;
                        snap.combat_crimewatch_state
                            .ess_reserve_unlocked_until
                            .remove(&sys_id);
                    }
                }
                super::space_destiny::set_ess_reserve_pulses(snap, sys_id, &pulse_st);
                if !payouts.is_empty() {
                    let list = snap
                        .combat_crimewatch_state
                        .ess_reserve_bank_thefts
                        .entry(sys_id)
                        .or_default();
                    for &(amt, ts) in &payouts {
                        list.push((char_id, amt, ts));
                    }
                }
                let banks = snap
                    .system_states
                    .get(&sys_id)
                    .map(|s| (s.ess_main_bank.to_wire_f64(), s.ess_reserve_bank.to_wire_f64()));
                (payouts, last_bal_wire, banks, term)
            });

        if !pulse_payouts.is_empty() {
            processed += pulse_payouts.len();
            let suspect_until = now_unix.saturating_add(900);
            let weapon_until = now_unix.saturating_add(60);
            {
                let mut cw = ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner());
                let st = cw.get_or_create(char_id);
                st.suspect_flag_until_unix = st.suspect_flag_until_unix.max(suspect_until);
                st.pvp_timer_until_unix = st.pvp_timer_until_unix.max(suspect_until);
                st.weapon_timer_until_unix = st.weapon_timer_until_unix.max(weapon_until);
            }
            super::combat_crimewatch::emit_crimewatch_timer_notifications(ctx, char_id, now_unix);
            if let Some((post_main, post_reserve)) = post_banks {
                let ess_data = PyRep::Dict(vec![
                    (PyRep::String("solarSystemID".into()), PyRep::Integer(sys_id as i64)),
                    (PyRep::String("mainBank".into()), PyRep::Real(post_main)),
                    (PyRep::String("reserveBank".into()), PyRep::Real(post_reserve)),
                ]);
                super::notify_emitters_combat_ess_progression::emit_system_ess_data_changed(
                    ctx,
                    sys_id as i64,
                    ess_data,
                );
            }
        }
        if terminated {
            super::notify_emitters_combat_ess_progression::emit_reserve_bank_player_link_disconnected(ctx, char_id, sys_id, 0);
        }
    }
    processed
}

/// Checked variant of [`credit_ballpark_npc_bounty_with_ess_split`] that validates all wallet and
/// ESS additions before mutating `snap` so any overflow fails closed and rolls back cleanly.
pub fn try_credit_ballpark_npc_bounty_with_ess_split(
    sde: &SdeRegistry,
    snap: &mut WorldStateSnapshot,
    sys_id: SolarSystemId,
    killer_char_id: CharacterId,
    raw_bounty_isk: f64,
    base_entity_bounty_isk: f64,
    supp_mult: f64,
    npc_type_id: TypeId,
    now_unix: u64,
) -> Result<(), eve_db::DbError> {
    use eve_db::DbError;

    let Some(char_snap) = snap.characters.get(&killer_char_id) else {
        return Ok(());
    };
    if !raw_bounty_isk.is_finite() || raw_bounty_isk <= 0.0 {
        return Ok(());
    }
    let char_corp_id = char_snap.corporation_id;
    let cur_char_bal = char_snap.balance;

    let apply_sec_gain = |snap: &mut WorldStateSnapshot| {
        let Some(old_sec) = snap.characters.get(&killer_char_id).map(|c| c.security_status) else {
            return;
        };
        if old_sec < 5.0 {
            let gain = crate::combat::compute_sec_status_gain(old_sec, base_entity_bounty_isk) * supp_mult;
            if gain.is_finite() && gain > 0.0 {
                let new_sec = (old_sec + gain).min(5.0).clamp(-10.0, 10.0);
                if let Some(ch) = snap.characters.get_mut(&killer_char_id) {
                    ch.security_status = new_sec;
                }
                snap.combat_crimewatch_state.sec_status_transactions.entry(killer_char_id).or_default().push(
                    eve_db::PersistedSecStatusTransaction {
                        timestamp_unix: now_unix, old_sec, new_sec, delta: new_sec - old_sec,
                        reason: "NPC Pirate Bounty".into(), solar_system_id: sys_id,
                        event_type_id: 378, other_owner_id: None, other_type_id: Some(npc_type_id),
                    },
                );
            }
        }
    };
    let is_kspace_nullsec = is_kspace_nullsec(sde, sys_id);
    if !is_kspace_nullsec {
        let bounty_cents = IskCents::from_f64_isk(raw_bounty_isk);
        let bal_after = cur_char_bal
            .checked_add(bounty_cents)
            .ok_or_else(|| DbError::ValidationError("pilot wallet balance overflow".into()))?;
        if let Some(ch) = snap.characters.get_mut(&killer_char_id) {
            ch.balance = bal_after;
        }
        apply_sec_gain(snap);
        let jid = snap.append_journal(
            killer_char_id,
            "bounty_payout",
            bounty_cents,
            bal_after,
            format!("NPC bounty award for destruction of {npc_type_id}"),
        );
        snap.wallet_journal_timestamps.insert(jid, now_unix);
        return Ok(());
    }

    let dbs_mult = snap
        .system_states
        .get(&sys_id)
        .map(|st| st.dbs_multiplier)
        .filter(|&m| m.is_finite() && m > 0.0)
        .unwrap_or(1.35)
        .clamp(0.35, 2.00);
    let (is_player_corp, resolved_tax_rate) = match snap.corporations.get(&char_corp_id) {
        Some(c) => (
            true,
            if c.tax_rate.is_finite() {
                c.tax_rate.clamp(0.0, 1.0)
            } else {
                0.0
            },
        ),
        None => (false, 0.11),
    };
    let modified_gross = raw_bounty_isk * dbs_mult;
    if !modified_gross.is_finite() {
        return Err(DbError::ValidationError("non-finite bounty payout".into()));
    }
    let effective_tax_rate = if !is_player_corp && modified_gross < 100_000.0 {
        0.0
    } else {
        resolved_tax_rate
    };
    let (pilot_isk, tax_isk, main_ess, reserve_ess) =
        crate::formulas::compute_dbs_and_ess_bounty_split(raw_bounty_isk, dbs_mult, effective_tax_rate);
    if !pilot_isk.is_finite()
        || !tax_isk.is_finite()
        || !main_ess.is_finite()
        || !reserve_ess.is_finite()
    {
        return Err(DbError::ValidationError("non-finite bounty split".into()));
    }
    let pilot_cents = IskCents::from_f64_isk(pilot_isk);
    let tax_cents = IskCents::from_f64_isk(tax_isk);
    let main_cents = IskCents::from_f64_isk(main_ess);
    let reserve_cents = IskCents::from_f64_isk(reserve_ess);

    let bal_after = cur_char_bal
        .checked_add(pilot_cents)
        .ok_or_else(|| DbError::ValidationError("pilot wallet balance overflow".into()))?;
    let next_corp_bal = if is_player_corp && tax_cents.raw_cents() > 0 {
        if let Some(corp) = snap.corporations.get(&char_corp_id) {
            Some(
                corp.division_balance(1)
                    .checked_add(tax_cents)
                    .ok_or_else(|| {
                        DbError::ValidationError("corporation wallet balance overflow".into())
                    })?,
            )
        } else {
            None
        }
    } else {
        None
    };
    let (cur_main_bank, cur_reserve_bank) = snap
        .system_states
        .get(&sys_id)
        .map(|st| (st.ess_main_bank, st.ess_reserve_bank))
        .unwrap_or((IskCents::ZERO, IskCents::ZERO));
    let next_main_bank = cur_main_bank
        .checked_add(main_cents)
        .ok_or_else(|| DbError::ValidationError("ESS main bank balance overflow".into()))?;
    let next_reserve_bank = cur_reserve_bank
        .checked_add(reserve_cents)
        .ok_or_else(|| DbError::ValidationError("ESS reserve bank balance overflow".into()))?;

    if let Some(ch) = snap.characters.get_mut(&killer_char_id) {
        ch.balance = bal_after;
    }
    apply_sec_gain(snap);
    if let Some(next_corp) = next_corp_bal {
        if let Some(corp) = snap.corporations.get_mut(&char_corp_id) {
            corp.set_division_balance(1, next_corp);
        }
    }
    let st = crate::services::combat_crimewatch::combat_legacy_ess::ensure_system_dynamic_state_in_snap(
        snap, sys_id,
    );
    // Repair any pre-existing uninitialized entry whose dbs_multiplier defaulted to <= 0.0.
    if !st.dbs_multiplier.is_finite() || st.dbs_multiplier <= 0.0 {
        st.dbs_multiplier = dbs_mult;
    }
    st.ess_main_bank = next_main_bank;
    record_ess_main_bank_contribution(st, killer_char_id, main_cents.0, now_unix);
    st.ess_reserve_bank = next_reserve_bank;

    let jid = snap.append_journal(
        killer_char_id,
        "bounty_prizes",
        pilot_cents,
        bal_after,
        format!("NPC bounty award for destruction of {npc_type_id} in system {sys_id} (DBS {dbs_mult:.2}x)"),
    );
    snap.wallet_journal_timestamps.insert(jid, now_unix);
    if tax_cents.raw_cents() > 0 {
        let tjid = snap.append_journal(
            killer_char_id,
            "bounty_prize_corporation_tax",
            IskCents::from_raw_cents(-tax_cents.raw_cents()),
            bal_after,
            format!("Corporation tax ({:.0}%) on NPC bounty in {sys_id}", effective_tax_rate * 100.0),
        );
        snap.wallet_journal_timestamps.insert(tjid, now_unix);
    }
    Ok(())
}

/// Applies the canonical K-space null-sec DBS & ESS Main/Reserve Bank bounty split for 1 Hz
/// `NpcSpawnManager` ballpark NPC kills while preserving direct full-bounty payout in non-nullsec space.
pub fn credit_ballpark_npc_bounty_with_ess_split(
    sde: &SdeRegistry,
    snap: &mut WorldStateSnapshot,
    sys_id: SolarSystemId,
    killer_char_id: CharacterId,
    raw_bounty_isk: f64,
    base_entity_bounty_isk: f64,
    supp_mult: f64,
    npc_type_id: TypeId,
    now_unix: u64,
) {
    if let Err(err) = try_credit_ballpark_npc_bounty_with_ess_split(
        sde,
        snap,
        sys_id,
        killer_char_id,
        raw_bounty_isk,
        base_entity_bounty_isk,
        supp_mult,
        npc_type_id,
        now_unix,
    ) {
        tracing::warn!(
            sys_id,
            killer_char_id,
            error = %err,
            "Skipped ballpark NPC bounty credit due to validation/overflow"
        );
    }
}

#[cfg(test)]
use std::collections::HashMap;

#[cfg(test)]
#[path = "pve_ess_reserve_banks_tests.rs"]
mod pve_ess_reserve_banks_tests;
#[cfg(test)]
#[path = "pve_ess_reserve_banks_edges2_tests.rs"]
mod pve_ess_reserve_banks_edges2_tests;

#[cfg(test)]
mod location_classification_regression_tests {
    use super::*;

    fn real_v24_sde() -> SdeRegistry {
        if let Some(sde) = crate::with_default_sde_db_path(|def| {
            def.exists()
                .then(|| SdeRegistry::open(def).expect("open default V24 evomu_sde.sqlite"))
        }) {
            return sde;
        }
        let mut dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        for _ in 0..6 {
            let candidate = dir.join("data/evomu_sde.sqlite");
            if candidate.exists() {
                return SdeRegistry::open(&candidate).expect("open V24 evomu_sde.sqlite");
            }
            if !dir.pop() {
                break;
            }
        }
        panic!("data/evomu_sde.sqlite not found");
    }

    #[test]
    fn ess_reserve_bank_nullsec_preserves_legacy_v24_boundaries() {
        let sde = real_v24_sde();
        assert!(!is_kspace_nullsec(&sde, 30_000_142)); // HighSec
        assert!(!is_kspace_nullsec(&sde, 30_002_086)); // LowSec
        assert!(is_kspace_nullsec(&sde, 30_004_759));  // NullSec
        assert!(is_kspace_nullsec(&sde, 30_000_021));  // Pochven (preserved)
        assert!(is_kspace_nullsec(&sde, 30_100_000));  // Zarzakh (preserved)
        assert!(is_kspace_nullsec(&sde, 30_000_420));  // Special UUA-F4 (preserved)
        assert!(!is_kspace_nullsec(&sde, 31_000_001)); // Wormhole
        assert!(!is_kspace_nullsec(&sde, 32_000_001)); // Abyssal
        assert!(!is_kspace_nullsec(&sde, 34_000_001)); // Void V-001
        assert!(!is_kspace_nullsec(&sde, 36_000_001)); // Void GPMS-01
    }
}
