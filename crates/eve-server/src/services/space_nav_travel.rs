//! `space_nav_travel` — Upwell tethering, jump-drive range/fuel/fatigue rules and `beyonce.CmdGotoPoint`.
//!
//! Every limit is read from SDE dogma attributes (looked up by attribute name):
//! `tetheringRange`, `disallowTethering`, `canJump`, `jumpDriveRange`, `jumpDriveConsumptionType`,
//! `jumpDriveConsumptionAmount`, `disallowInHighSec`, `jumpFatigueMultiplier`.

#![forbid(unsafe_code)]

use crate::router::notify_registry::OnJumpTimersUpdated;
use crate::router::{BoundObjectEntry, NotificationTarget, ServerContext};
use eve_db::types::UpwellStructureRecord;
use eve_destiny::{DestinyEvent, MovementMode};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::classification::{
    is_abyssal_system, is_non_void_solar_system_id_range, is_wormhole_system,
};
use glam::DVec3;
use std::collections::HashMap;

/// Security status at or above which a system counts as high-sec for jump-drive restrictions.
const HIGH_SEC_THRESHOLD: f64 = 0.45;
/// Jump Activation cooldown cap (EVE wiki `Jump_drives.md:232`).
const JUMP_ACTIVATION_CAP_MIN: f64 = 30.0;

fn err(code: &str, message: String) -> BridgeRpcError {
    BridgeRpcError {
        code: code.into(),
        message,
        client_error: None,
    }
}

fn unix_to_filetime(u: u64) -> i64 {
    if u == 0 {
        0
    } else {
        (u as i64 + 11_644_473_600) * 10_000_000
    }
}

/// Resolves a dogma attribute ID by its SDE name.
pub(crate) fn attr_id_by_name(ctx: &ServerContext, name: &str) -> Option<eve_sde::AttributeId> {
    ctx.sde
        .attributes
        .iter()
        .find(|(_, a)| a.name == name)
        .map(|(id, _)| *id)
}

/// Reads a type's SDE default attribute by attribute name.
pub(crate) fn type_attr(ctx: &ServerContext, type_id: u32, name: &str) -> Option<f64> {
    let attr_id = attr_id_by_name(ctx, name)?;
    ctx.sde
        .types
        .get(&type_id)
        .and_then(|t| t.default_attributes.get(&attr_id).copied())
}

/// Unified Upwell structure access check shared across docking, tethering, and Ansiblex jump gates.
pub(crate) fn structure_access_allowed(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    _char_corp_id: i64,
    st: &UpwellStructureRecord,
) -> bool {
    crate::services::station_structure::structure_upwell_ops::evaluate_character_structure_access_in_snap(
        snap,
        st.structure_id,
        char_id,
    )
}

/// Re-evaluates the Upwell tether of `ship_id` (`feat:navigation.tether`, `feat:navigation.tether-break`).
///
/// Tethered when within `tetheringRange` of the docking ring (DERIVED: ring approximated by the
/// structure type's SDE radius) of a cored, accessible structure, with no weapons timer, no warp
/// scramble, no target locks, no active module carrying `disallowTethering` (cyno, siege, triage,
/// bastion, command bursts, ...) and not in warp. While tethered the ship is invulnerable
/// (`CombatState::is_invulnerable`) and repaired; DERIVED repair step: 25% of each layer per sync.
pub async fn sync_tether(ctx: &ServerContext, char_id: i64, sys_id: u32, ship_id: i64) {
    let disallow_attr = attr_id_by_name(ctx, "disallowTethering");
    let now = ctx.now_unix();
    let corp_id = ctx
        .db
        .get_character(char_id)
        .map(|c| c.corporation_id)
        .unwrap_or(0);
    let fit_active_ids: std::collections::HashSet<i64> = ctx
        .ship_fittings
        .read()
        .ok()
        .and_then(|fits| {
            fits.get(&ship_id).map(|fit| {
                fit.modules
                    .values()
                    .filter(|m| matches!(m.state, eve_dogma::ModuleState::Active | eve_dogma::ModuleState::Overloaded))
                    .map(|m| m.item_id)
                    .collect()
            })
        })
        .unwrap_or_default();
    let immobilizing_disallow = crate::services::space_navigation_advanced::check_immobilizing_module_active(
        ctx, ship_id, "tether",
    )
    .is_err()
        || crate::services::tactical_modules::check_ship_navigation_lock(ctx, ship_id, "tether").is_err()
        || crate::services::pve_crab_beacons::is_ship_crab_linked(ctx, ship_id, now);
    let (anchors, disallow_active, is_piloted) = ctx.db.with_snapshot(|snap| {
        let ext = crate::services::station_structure::structure_upwell_ops::load_ext_state(snap);
        let piloted = char_id > 0
            && snap
                .characters
                .get(&char_id)
                .is_some_and(|c| c.active_ship_id == ship_id && c.station_id.is_none() && c.structure_id.is_none());
        let anchors: Vec<(DVec3, f64)> = snap
            .structures
            .values()
            .filter(|st| {
                st.solar_system_id == sys_id
                    && st.quantum_core_installed
                    && crate::services::station_structure::structure_lifecycle::is_operational(&st.state)
                    && crate::services::station_structure::structure_lifecycle::power_state(ctx, snap, &ext, st, now)
                        != crate::services::station_structure::structure_lifecycle::PowerState::Abandoned
                    && structure_access_allowed(snap, char_id, corp_id, st)
            })
            .filter_map(|st| {
                let range = crate::services::station_structure::structure_lifecycle::tether_range_m(ctx, st.type_id);
                (range > 0.0).then(|| (DVec3::from_array(st.position), range))
            })
            .collect();
        let disallow = immobilizing_disallow
            || snap.items.items_in_location(ship_id).any(|it| {
                if !snap.module_active_states.contains(&it.item_id) && !fit_active_ids.contains(&it.item_id) {
                    return false;
                }
                let Some(ty) = ctx.sde.types.get(&it.type_id) else { return false };
                matches!(ty.group_id, 515 | 658 | 842 | 1770)
                    || disallow_attr
                        .and_then(|a| ty.default_attributes.get(&a).copied())
                        .is_some_and(|v| v != 0.0)
            });
        (anchors, disallow, piloted)
    });
    let Some(handle) = ctx.systems.get_handle(sys_id) else {
        return;
    };
    let Some(cs_probe) = handle.get_combat_state(ship_id).await.ok().flatten() else {
        return;
    };
    if anchors.is_empty() && !cs_probe.is_tethered {
        return;
    }
    let Some((_, ball)) = handle.get_ball_snapshot(ship_id).await.ok().flatten() else {
        return;
    };
    let weapons_timer = ctx
        .crimewatch
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .states
        .get(&char_id)
        .is_some_and(|st| st.is_weapon_timer_active(now) || st.is_pvp_active(now));
    let jump_timer = ctx.db.with_snapshot(|snap| {
        snap.characters.get(&char_id).is_some_and(|c| c.jump_cooldown_until_unix > now)
    });
    let scrambled = handle.is_ball_scrambled(ship_id).await.unwrap_or(false);
    let has_locks = handle
        .get_target_locks(ship_id)
        .await
        .map(|l| !l.is_empty())
        .unwrap_or(false);
    ctx.systems.ensure_live_fighters_hydrated_if_unlocked_async(sys_id, &handle).await;
    let has_fighters = handle
        .view()
        .fighters
        .active_fighters
        .values()
        .any(|f| f.parent_ship_id == ship_id && !f.is_abandoned);
    let in_range = anchors
        .iter()
        .any(|(pos, reach)| ball.position.distance(*pos) <= *reach);
    let base_should = is_piloted
        && in_range
        && !weapons_timer
        && !jump_timer
        && !scrambled
        && !has_locks
        && !has_fighters
        && !disallow_active
        && !matches!(ball.mode, MovementMode::Warp { .. });
    let tether_toggled_arc = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let tether_toggled_flag = tether_toggled_arc.clone();
    let tether_now_arc = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let tether_now_flag = tether_now_arc.clone();
    // Mutate only tether and repair fields atomically inside the actor so concurrent
    // weapon damage, capacitor changes, or timer ticks are never overwritten.
    let updated = handle
        .modify_combat_state(ship_id, move |cs| {
            let should = base_should && cs.lance_disrupted_remaining_s <= 0.0;
            if cs.is_tethered != should {
                tether_toggled_flag.store(true, std::sync::atomic::Ordering::Release);
            }
            tether_now_flag.store(should, std::sync::atomic::Ordering::Release);
            cs.is_tethered = should;
            if should
                && (cs.shield_hp < cs.max_shield_hp
                    || cs.armor_hp < cs.max_armor_hp
                    || cs.structure_hp < cs.max_structure_hp
                    || cs.capacitor < cs.max_capacitor)
            {
                cs.shield_hp = (cs.shield_hp + cs.max_shield_hp * 0.25).min(cs.max_shield_hp);
                cs.armor_hp = (cs.armor_hp + cs.max_armor_hp * 0.25).min(cs.max_armor_hp);
                cs.structure_hp =
                    (cs.structure_hp + cs.max_structure_hp * 0.25).min(cs.max_structure_hp);
                cs.capacitor = (cs.capacitor + cs.max_capacitor * 0.25).min(cs.max_capacitor);
            }
        })
        .await;
    if !matches!(updated, Ok(Some(_))) {
        return;
    }
    let should = tether_now_arc.load(std::sync::atomic::Ordering::Acquire);
    let tether_toggled = tether_toggled_arc.load(std::sync::atomic::Ordering::Acquire);
    if should {
        handle.cancel_ship_nanite_repairs_sync(ship_id, true);
    }
    if tether_toggled {
        let dbuffs = if should {
            // DERIVED: tether invulnerability dbuff collection (dbuffCollectionID 60) with 1h expiry
            vec![(60, 1.0, unix_to_filetime(now + 3600))]
        } else {
            Vec::new()
        };
        let _ = handle
            .emit_destiny_event(
                ship_id,
                DestinyEvent::OnDbuffUpdated {
                    ball_id: ship_id,
                    dbuffs,
                },
            )
            .await;
    }
}

/// Emits `CloakBall` and `OnShipStateUpdate` to the grid when the fitted cloak toggles (`destiny:CloakBall`, `destiny:OnShipStateUpdate`).
async fn ensure_ship_not_immobilized(
    ctx: &ServerContext,
    handle: &crate::system_actor::SystemHandle,
    ship_id: i64,
) -> Result<(), BridgeRpcError> {
    if crate::services::tactical_modules::has_lance_caster_lock(ctx, ship_id) {
        return Err(BridgeRpcError {
            code: "CantMoveWhileModuleActive".into(),
            message: "Ship is immobilized while superweapon warmup or 5-minute Lance caster lock is active".into(),
            client_error: None,
        });
    }
    if let Ok(Some((_, b))) = handle.get_ball_snapshot(ship_id).await {
        if b.max_velocity <= 1e-9
            && (crate::services::tactical_modules::has_lance_caster_lock(ctx, ship_id)
                || crate::services::space_navigation_advanced::check_immobilizing_module_active(
                    ctx, ship_id, "maneuver",
                )
                .is_err()
                || crate::services::inventory_fitting::fitting_cyno_portal::is_ship_cyno_active(
                    ctx, ship_id,
                ))
        {
            return Err(BridgeRpcError {
                code: "CantMoveWhileModuleActive".into(),
                message: "Ship is immobilized while superweapon warmup, siege/bastion, or cynosural field is active".into(),
                client_error: None,
            });
        }
    }
    Ok(())
}

pub(crate) async fn ensure_not_mjd_spooling(
    handle: &crate::system_actor::SystemHandle,
    ship_id: i64,
) -> Result<(), BridgeRpcError> {
    let cap_mjfg_spooling = handle
        .get_combat_state(ship_id)
        .await
        .ok()
        .flatten()
        .is_some_and(|cs| cs.mjfg_spool_remaining_s > 0.0);
    if handle.has_active_mjd_or_mjfg_spool_sync(ship_id) || cap_mjfg_spooling {
        return Err(BridgeRpcError {
            code: "CantMoveWhileModuleActive".into(),
            message: "Cannot steer ship while Micro Jump Drive or Micro Jump Field Generator is spooling".into(),
            client_error: None,
        });
    }
    Ok(())
}

pub(crate) async fn emit_cloak_transition(ctx: &ServerContext, sys_id: u32, ship_id: i64, cloaked: bool) {
    let Some(handle) = ctx.systems.get_handle(sys_id) else {
        return;
    };
    let _ = handle
        .emit_destiny_event(
            ship_id,
            DestinyEvent::CloakBall {
                ball_id: ship_id,
                cloaked: u8::from(cloaked),
            },
        )
        .await;
    let _ = handle
        .emit_destiny_event(
            ship_id,
            DestinyEvent::OnSpecialFX {
                ball_id: ship_id,
                module_id: None,
                guid: "effects.Cloak".to_string(),
                is_active: cloaked,
            },
        )
        .await;
    if cloaked {
        let time_ft = ctx.now_system_sim_filetime_ticks(Some(sys_id));
        let module_states: Vec<(i64, i64, u32, i64, f64, f64)> = ctx.db.with_snapshot(|snap| {
            snap.items
                .items_in_location(ship_id)
                .filter(|i| {
                    ctx.sde.types.get(&i.type_id).is_some_and(|t| t.group_id == 330)
                })
                .map(|i| (i.owner_id, i.item_id, 2, time_ft, 1.0, 0.0))
                .collect()
        });
        if !module_states.is_empty() {
            let _ = handle
                .emit_destiny_event(ship_id, DestinyEvent::OnShipStateUpdate { module_states })
                .await;
        }
    }
}

pub(crate) fn map_destiny_nav_err(e: String) -> BridgeRpcError {
    crate::services::nav_warp_interdiction::map_actor_warp_rejection(
        eve_proto::WarpCommand::WarpTo,
        None,
        "DestinyCommand",
        None,
        &e,
    )
    .unwrap_or_else(|| BridgeRpcError {
        code: "DestinyCommandFailed".into(),
        message: e,
        client_error: None,
    })
}

/// Propagates an atomic movement-plus-protection actor result and emits break notifications only on `Ok`.
pub(crate) fn finish_movement_breaking_protection(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    res: Result<(u64, crate::system_actor::ProtectionBreakEvents), String>,
) -> Result<u64, BridgeRpcError> {
    let (tick, events) = res.map_err(map_destiny_nav_err)?;
    crate::services::space_destiny::emit_protection_break_notifications(
        ctx, char_id, ship_id, &events,
    );
    Ok(tick)
}

async fn set_mode_breaking_protection_and_throttle(
    ctx: &ServerContext,
    handle: &crate::system_actor::SystemHandle,
    char_id: i64,
    ship_id: i64,
    mode: MovementMode,
    ensure_full_speed: bool,
) -> Result<u64, BridgeRpcError> {
    let tick = finish_movement_breaking_protection(
        ctx,
        char_id,
        ship_id,
        handle
            .set_movement_mode_breaking_protection(
                ship_id,
                Some(char_id),
                mode,
                crate::system_actor::ProtectionBreakReason::SubwarpMovement,
                ctx.now_unix(),
            )
            .await,
    )?;
    if ensure_full_speed {
        let _ = handle.set_speed_fraction(ship_id, 1.0).await;
    }
    Ok(tick)
}

fn cancel_pending_warp_align_if_needed(
    handle: &crate::system_actor::SystemHandle,
    ship_id: i64,
    prev_mode: &MovementMode,
) {
    if matches!(
        prev_mode,
        MovementMode::Warp {
            phase: eve_destiny::WarpPhase::Aligning,
            ..
        }
    ) {
        crate::services::space_destiny::clear_warp_tracking(handle, ship_id);
    }
}

/// `beyonce.CmdGotoPoint(x, y, z)`: steer toward an absolute point and emit `GotoPoint`.
pub(crate) async fn handle_cmd_goto_point(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    if let Some(ship_id) = session.ship_id {
        crate::services::structure_control_ops::reject_if_controlling_structure(ctx, ship_id, "steer structure")?;
    }
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(err("NotInSpace", "Cannot steer ship while docked".into()));
    }
    let sys_id = ServerContext::require_bound_system(bound_entry, super::BEYONCE_SVC)?;
    let ship_id = session
        .ship_id
        .ok_or_else(|| err("NoActiveShip", "Session has no active ship".into()))?;
    crate::services::tourney_service::check_tourney_move_restricted(ctx, sys_id, char_id)?;
    let coord = |i: usize| args.get(i).and_then(|a| a.as_f64()).filter(|v| v.is_finite());
    let (Some(x), Some(y), Some(z)) = (coord(0), coord(1), coord(2)) else {
        return Err(err("InvalidArguments", "CmdGotoPoint expects finite (x, y, z)".into()));
    };
    let Some(handle) = ctx.systems.get_handle(sys_id) else {
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(sys_id),
            "CmdGotoPoint",
            "Active ship is not spawned in Ballpark",
        ));
    };
    let Some((snap_tick, current_ball)) = handle
        .get_ball_snapshot(ship_id)
        .await
        .map_err(|e| err("DestinyCommandFailed", e))?
    else {
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(sys_id),
            "CmdGotoPoint",
            "Active ship is not spawned in Ballpark",
        ));
    };
    let warp_decision = crate::services::nav_warp_interdiction::evaluate_warp_command_decision(
        Some(&handle),
        &current_ball,
        eve_proto::WarpCommand::GotoPoint,
        "CmdGotoPoint",
        true,
    )?;
    ensure_ship_not_immobilized(ctx, &handle, ship_id).await?;
    ensure_not_mjd_spooling(&handle, ship_id).await?;
    match warp_decision {
        crate::services::nav_warp_interdiction::WarpCommandCheck::NoopSuccess => {
            return Ok(PyRep::Integer(snap_tick as i64));
        }
        crate::services::nav_warp_interdiction::WarpCommandCheck::DeferredUntilWarpEnd => {
            crate::services::nav_warp_interdiction::commit_deferred_warp_command(
                &handle,
                ship_id,
                eve_proto::WarpPhaseKind::Decelerating,
                "CmdGotoPoint",
                crate::system_actor::PendingPostWarpAction::GotoPoint {
                    point: DVec3::new(x, y, z),
                },
            )
            .await?;
            return Ok(PyRep::Integer(snap_tick as i64));
        }
        crate::services::nav_warp_interdiction::WarpCommandCheck::Proceed => {}
    }
    let tick = finish_movement_breaking_protection(
        ctx,
        char_id,
        ship_id,
        handle
            .goto_point_breaking_protection(
                ship_id,
                Some(char_id),
                DVec3::new(x, y, z),
                crate::system_actor::ProtectionBreakReason::SubwarpMovement,
                ctx.now_unix(),
            )
            .await,
    )?;
    let res = PyRep::Integer(tick as i64);
    sync_ship_cloak_and_mjfg_after_movement(ctx, char_id, sys_id, ship_id).await;
    cancel_pending_warp_align_if_needed(&handle, ship_id, &current_ball.mode);
    let _ = crate::services::pve_dungeon_runtime::on_dungeon_approach(
        ctx, char_id, sys_id, ship_id, None,
    )
    .await;
    Ok(res)
}

/// Jump-drive plan for one jump (`feat:navigation.jump-drive`).
#[derive(Debug, Clone)]
pub struct JumpDrivePlan {
    pub distance_ly: f64,
    pub fuel_type_id: u32,
    pub fuel_units: i32,
    pub fatigue_multiplier: f64,
}

fn skill_level(ctx: &ServerContext, char_id: i64, skill_name: &str) -> f64 {
    let Some(skill_id) = ctx
        .sde
        .types
        .values()
        .find(|t| t.name == skill_name)
        .map(|t| t.type_id)
    else {
        return 0.0;
    };
    ctx.db.with_snapshot(|snap| {
        snap.skills
            .get(&char_id)
            .and_then(|m| m.get(&skill_id))
            .map(|s| f64::from(s.level.min(5)))
            .unwrap_or(0.0)
    })
}

/// Light-year distance between two systems from SDE galactic coordinates.
pub fn distance_ly(ctx: &ServerContext, a: u32, b: u32) -> f64 {
    let pos = |s: u32| {
        ctx.sde
            .solar_systems
            .get(&s)
            .map(|x| x.galactic_pos_ly)
            .unwrap_or([0.0; 3])
    };
    let (p, q) = (pos(a), pos(b));
    ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt()
}

/// Validates a jump-drive jump of `ship_type_id` from `cur_sys` to `tgt_sys` and computes its fuel.
///
/// Range = `jumpDriveRange` x (1 + 20% x Jump Drive Calibration); fuel = `jumpDriveConsumptionAmount`
/// x LY x (1 - 10% x Jump Fuel Conservation), rounded up, of type `jumpDriveConsumptionType`
/// (EVE wiki `Jump_drives.md:44-47`). Ships with `disallowInHighSec` cannot jump into high-sec.
pub fn plan_jump_drive(
    ctx: &ServerContext,
    char_id: i64,
    ship_type_id: u32,
    cur_sys: u32,
    tgt_sys: u32,
) -> Result<JumpDrivePlan, BridgeRpcError> {
    if is_wormhole_system(&ctx.sde, cur_sys) || is_wormhole_system(&ctx.sde, tgt_sys) {
        return Err(err(
            "JumpDriveForbiddenInWormholeSpace",
            format!("Jump drives cannot operate in or into wormhole space ({cur_sys} -> {tgt_sys})"),
        ));
    }
    if is_abyssal_system(&ctx.sde, cur_sys) || is_abyssal_system(&ctx.sde, tgt_sys) {
        return Err(err(
            "JumpDriveForbiddenInAbyssalSpace",
            format!("Jump drives cannot operate in or into Abyssal Deadspace ({cur_sys} -> {tgt_sys})"),
        ));
    }
    if cur_sys == crate::services::space_warp_jump::SOLAR_SYSTEM_ZARZAKH
        || tgt_sys == crate::services::space_warp_jump::SOLAR_SYSTEM_ZARZAKH
    {
        return Err(err(
            "JumpDriveForbiddenInZarzakh",
            format!("Jump drives cannot operate in or into Zarzakh ({cur_sys} -> {tgt_sys})"),
        ));
    }
    if ctx.sde.solar_systems.get(&tgt_sys).map(|s| s.region_id) == Some(10_000_070) {
        return Err(err(
            "CannotJumpToPochven",
            format!("Region-wide cyno jammer prevents jump drives from entering Pochven system {tgt_sys}"),
        ));
    }
    if ctx.sde.solar_systems.get(&cur_sys).map(|s| s.region_id) == Some(10_000_070) {
        return Err(err(
            "JumpDriveForbiddenInPochven",
            format!("Jump drives cannot initiate from Pochven system {cur_sys}"),
        ));
    }
    if type_attr(ctx, ship_type_id, "canJump").unwrap_or(0.0) == 0.0 {
        return Err(err(
            "ShipHasNoJumpDrive",
            format!("Ship type {ship_type_id} has no jump drive (canJump = 0)"),
        ));
    }
    let tgt_sec = ctx
        .sde
        .solar_systems
        .get(&tgt_sys)
        .map(|s| s.security_status)
        .unwrap_or(0.0);
    if type_attr(ctx, ship_type_id, "disallowInHighSec").unwrap_or(0.0) != 0.0
        && tgt_sec >= HIGH_SEC_THRESHOLD
    {
        return Err(err(
            "JumpDriveHighSecForbidden",
            format!("Ship type {ship_type_id} may not jump into high-sec system {tgt_sys} ({tgt_sec:.2})"),
        ));
    }
    let base_range = type_attr(ctx, ship_type_id, "jumpDriveRange").unwrap_or(0.0);
    let max_range_ly = base_range * (1.0 + 0.20 * skill_level(ctx, char_id, "Jump Drive Calibration"));
    let distance_ly = distance_ly(ctx, cur_sys, tgt_sys);
    if distance_ly > max_range_ly {
        return Err(err(
            "JumpDistanceOutOfRange",
            format!("Distance {distance_ly:.2} LY exceeds jump range {max_range_ly:.2} LY"),
        ));
    }
    let fuel_type_id = type_attr(ctx, ship_type_id, "jumpDriveConsumptionType").unwrap_or(0.0) as u32;
    let per_ly = type_attr(ctx, ship_type_id, "jumpDriveConsumptionAmount").unwrap_or(0.0);
    let conservation = 1.0 - 0.10 * skill_level(ctx, char_id, "Jump Fuel Conservation");
    let fuel_units = (per_ly * distance_ly * conservation).ceil() as i32;
    let fatigue_multiplier = 1.0 - ship_fatigue_reduction_bonus(ctx, ship_type_id);
    Ok(JumpDrivePlan {
        distance_ly,
        fuel_type_id,
        fuel_units,
        fatigue_multiplier,
    })
}

fn collect_jump_fuel_ids(
    snap: &eve_db::WorldStateSnapshot,
    ship_id: i64,
    plan: &JumpDrivePlan,
) -> Result<Vec<i64>, BridgeRpcError> {
    use eve_db::InventoryFlag;
    let ids: Vec<i64> = snap
        .items
        .items_in_location(ship_id)
        .filter(|i| {
            i.type_id == plan.fuel_type_id
                && matches!(i.flag, InventoryFlag::SpecializedFuelBay | InventoryFlag::Cargo)
        })
        .map(|i| i.item_id)
        .collect();
    let avail: i32 = ids.iter().filter_map(|id| snap.items.get(id)).map(|i| i.quantity).sum();
    if avail < plan.fuel_units {
        return Err(err(
            "InsufficientFuel",
            format!(
                "Jump requires {} units of type {}, only {avail} available",
                plan.fuel_units, plan.fuel_type_id
            ),
        ));
    }
    Ok(ids)
}

/// Verifies read-only that `ship_id` holds at least `plan.fuel_units` of `plan.fuel_type_id`
/// in its fuel bay or cargo before waking a cold destination system.
pub(crate) fn check_jump_fuel(
    ctx: &ServerContext,
    ship_id: i64,
    plan: &JumpDrivePlan,
) -> Result<(), BridgeRpcError> {
    ctx.db
        .with_snapshot(|snap| collect_jump_fuel_ids(snap, ship_id, plan).map(|_| ()))
}

/// Consumes `plan.fuel_units` of `plan.fuel_type_id` from the ship's fuel bay / cargo.
pub(crate) fn consume_jump_fuel(
    ctx: &ServerContext,
    ship_id: i64,
    plan: &JumpDrivePlan,
) -> Result<(), BridgeRpcError> {
    ctx.db.try_with_mut_snapshot(|snap| {
        let ids = collect_jump_fuel_ids(snap, ship_id, plan)?;
        let mut rem = plan.fuel_units;
        for id in ids {
            if rem <= 0 {
                break;
            }
            if let Some(item) = snap.items.get_mut(&id) {
                let take = item.quantity.min(rem);
                item.quantity -= take;
                item.version += 1;
                rem -= take;
            }
        }
        snap.items.retain(|_, i| !(i.type_id == plan.fuel_type_id && i.location_id == ship_id && i.quantity <= 0));
        Ok(())
    })
}

/// Evaluates `jumpDriveCapacitorNeed` (`attr 898`) with `Jump Drive Operation` (`3456`) and dogma
/// modifiers, verifies sufficient capacitor on `ship_id` before mutating world state, and returns
/// the pre-jump `CombatState` with post-deduction `capacitor` ready to store before departure.
pub(crate) async fn validate_and_prepare_jump_capacitor(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    cur_sys_id: u32,
    ship_type_id: u32,
) -> Result<Option<eve_destiny::CombatState>, BridgeRpcError> {
    let raw_cap_need = type_attr(ctx, ship_type_id, "jumpDriveCapacitorNeed").unwrap_or(0.0);
    let (eval_vals, _) = crate::services::inventory_fitting::fitting_cyno_portal::evaluated_attrs(
        ctx,
        char_id,
        ship_id,
        &[898],
        None,
    );
    let eval_cap_need = eval_vals.first().copied().unwrap_or(0.0);
    let jdo_lvl = ctx.db.with_snapshot(|s| {
        s.skills.get(&char_id).and_then(|m| m.get(&3456)).map(|r| r.level).unwrap_or(0)
    });
    let base_cap_need = if eval_cap_need > 0.0 { eval_cap_need } else { raw_cap_need };
    let cap_frac = if jdo_lvl > 0 && (eval_cap_need <= 0.0 || eval_cap_need >= raw_cap_need) {
        (base_cap_need * (1.0 - 0.05 * (jdo_lvl.min(5) as f64))).max(0.0)
    } else {
        base_cap_need.max(0.0)
    };
    let Some(origin_handle) = ctx.systems.get_handle(cur_sys_id) else {
        return Ok(None);
    };
    let Ok(Some(mut cs)) = origin_handle.get_combat_state(ship_id).await else {
        return Ok(None);
    };
    let now_unix = ctx.now_unix();
    let last_jump = ctx.db.with_snapshot(|s| s.character_last_jump_unix.get(&char_id).copied().unwrap_or(0));
    if last_jump > 0 && now_unix > last_jump && cs.capacitor > 0.0 && cs.max_capacitor > 0.0 {
        cs.capacitor = eve_destiny::combat::compute_passive_recharge(
            cs.capacitor,
            cs.max_capacitor,
            cs.capacitor_recharge_time_ms,
            now_unix.saturating_sub(last_jump).saturating_mul(1_000) as f64,
        );
    }
    let max_cap = cs.max_capacitor.max(0.0);
    let cap_needed = max_cap * cap_frac;
    if cs.capacitor + 1e-4 < cap_needed {
        return Err(BridgeRpcError::jump_not_enough_capacitor(
            Some(ship_id),
            cap_needed,
            cs.capacitor,
            format!("Jump requires {cap_needed:.1} GJ capacitor, ship has {:.1} GJ", cs.capacitor),
        ));
    }
    cs.capacitor = (cs.capacitor - cap_needed).clamp(0.0, max_cap);
    Ok(Some(cs))
}

/// Returns the hull's self-jump fatigue reduction bonus (`0.75` for Black Ops, `0.90` for
/// industrial / Industrial Command Ship / JF / Rorqual / capsule / shuttle, or `1.0 - jumpFatigueMultiplier` from SDE).
pub fn ship_fatigue_reduction_bonus(ctx: &ServerContext, ship_type_id: u32) -> f64 {
    if let Some(mult) = type_attr(ctx, ship_type_id, "jumpFatigueMultiplier") {
        if mult > 0.0 && mult <= 1.0 {
            return (1.0 - mult).clamp(0.0, 0.95);
        }
    }
    let group_id = ctx.sde.types.get(&ship_type_id).map(|t| t.group_id).unwrap_or(0);
    match group_id {
        898 => 0.75,
        902 | 883 | 28 | 380 | 1202 | 513 | 29 | 31 | 941 => 0.90,
        _ => 0.0,
    }
}

/// Current decayed jump fatigue (minutes) for `char_id` at `now`.
pub(crate) fn current_fatigue_min(ctx: &ServerContext, char_id: i64, now: u64) -> f64 {
    ctx.db.with_snapshot(|snap| {
        let raw = snap
            .characters
            .get(&char_id)
            .map(|c| c.jump_fatigue_minutes)
            .unwrap_or(0.0);
        let last = snap.character_last_jump_unix.get(&char_id).copied().unwrap_or(now);
        (raw - now.saturating_sub(last) as f64 / 60.0).max(0.0)
    })
}

/// Applies jump fatigue and the Jump Activation cooldown for a jump of `effective_ly`
/// (`feat:navigation.jump-fatigue`, `notify:OnJumpTimersUpdated`, EVE wiki `Jump_drives.md:215-233`);
/// returns `(cooldown_min, fatigue_min)`.
pub(crate) fn apply_jump_fatigue(ctx: &ServerContext, char_id: i64, distance_ly: f64) -> (f64, f64) {
    let now = ctx.now_unix();
    let before = current_fatigue_min(ctx, char_id, now);
    let ship_type_id = ctx.db.with_snapshot(|snap| {
        snap.characters
            .get(&char_id)
            .map(|c| c.active_ship_id)
            .and_then(|sid| snap.items.get(&sid))
            .map(|i| i.type_id)
            .unwrap_or(0)
    });
    let bonus = ship_fatigue_reduction_bonus(ctx, ship_type_id);
    let (cd, fat) = crate::formulas::compute_jump_fatigue_and_cooldown_minutes(before, distance_ly, bonus);
    let cd = cd.min(JUMP_ACTIVATION_CAP_MIN);
    let cd_until = now + (cd * 60.0).round() as u64;
    let fat_until = now + (fat * 60.0).round() as u64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.jump_fatigue_minutes = fat;
            ch.jump_cooldown_until_unix = cd_until;
            ch.jump_fatigue_until_unix = fat_until;
        }
        snap.character_last_jump_unix.insert(char_id, now);
    });
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnJumpTimersUpdated {
            jump_activation: ctx.wall_unix_to_filetime(cd_until),
            jump_fatigue: ctx.wall_unix_to_filetime(fat_until),
            last_updated: ctx.wall_unix_to_filetime(now),
            do_alert: true,
        },
    );
    (cd, fat)
}

/// Rejects a jump while the Jump Activation cooldown is still running.
pub(crate) fn check_jump_activation(ctx: &ServerContext, char_id: i64) -> Result<(), BridgeRpcError> {
    let now = ctx.now_unix();
    let until = ctx.db.with_snapshot(|snap| {
        snap.characters
            .get(&char_id)
            .map(|c| c.jump_cooldown_until_unix)
            .unwrap_or(0)
    });
    if now < until {
        return Err(err(
            "JumpCooldownActive",
            format!("Jump activation timer active for {} more seconds", until - now),
        ));
    }
    Ok(())
}

/// `jumpTimers.GetTimers(charID)`: returns `(jumpActivation, jumpFatigue, lastUpdated)` in Windows FILETIME ticks
/// as consumed by `CrimewatchService.GetJumpTimers` (`eve/client/script/ui/services/crimewatchSvc.pyj:151`).
pub(crate) fn handle_get_jump_timers(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    if let Some(first) = args.first() {
        let Some(req_char) = first.as_i64() else {
            return Err(err("InvalidArguments", "GetTimers expects optional charID integer".into()));
        };
        if req_char != char_id {
            return Err(err(
                "CharacterNotInSession",
                format!("Requested charID {req_char} does not match session character {char_id}"),
            ));
        }
    }
    let (cd_until, fat_until, last_updated) = ctx.db.with_snapshot(|snap| {
        let (cd, fat) = snap
            .characters
            .get(&char_id)
            .map(|c| (c.jump_cooldown_until_unix, c.jump_fatigue_until_unix))
            .unwrap_or((0, 0));
        let last = snap.character_last_jump_unix.get(&char_id).copied().unwrap_or(0);
        (cd, fat, last)
    });
    Ok(PyRep::Tuple(vec![
        PyRep::Integer(unix_to_filetime(cd_until)),
        PyRep::Integer(unix_to_filetime(fat_until)),
        PyRep::Integer(unix_to_filetime(last_updated)),
    ]))
}

const BEYONCE_SVC: &str = "beyonce";

/// Resolves the in-space position of a navigation target within the specified solar system.
/// Looks up dynamic ballpark balls, SDE stations, SDE stargates, SDE celestials,
/// player structures, and character bookmarks.
pub(crate) async fn resolve_system_target_position(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    target_id: i64,
) -> Option<DVec3> {
    if target_id <= 0 {
        return None;
    }
    if let Some(handle) = ctx.systems.get_handle(sys_id) {
        if let Ok(Some((_, tb))) = handle.get_ball_snapshot(target_id).await {
            return Some(tb.position);
        }
    }
    if let Some(sys_rec) = ctx.sde.solar_systems.get(&sys_id) {
        if let Some(st) = sys_rec.stations.iter().find(|st| st.station_id == target_id) {
            return Some(st.position);
        }
    }
    if let Some(st) = ctx.sde.stations.get(&target_id).filter(|st| st.solar_system_id == sys_id) {
        return Some(st.position);
    }
    if let Some(jump) = ctx.sde.jumps.get(&target_id).filter(|j| j.from_solar_system_id == sys_id) {
        return Some(jump.position);
    }
    if let Some(c) = ctx.sde.celestials_in_system(sys_id).into_iter().find(|c| c.celestial_id == target_id) {
        return Some(c.position);
    }
    ctx.db.with_snapshot(|snap| {
        if let Some(b) = snap
            .bookmarks
            .get(&target_id)
            .filter(|b| b.owner_id == char_id && b.solar_system_id == sys_id)
        {
            return Some(DVec3::new(b.x, b.y, b.z));
        }
        if let Some(st) = snap.structures.get(&target_id).filter(|st| st.solar_system_id == sys_id) {
            return Some(DVec3::from_array(st.position));
        }
        None
    })
}

pub(crate) async fn handle_cmd_goto_direction(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    if let Some(ship_id) = session.ship_id {
        crate::services::structure_control_ops::reject_if_controlling_structure(ctx, ship_id, "steer structure")?;
    }
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(BridgeRpcError {
            code: "NotInSpace".into(),
            message: "Cannot steer ship while docked".into(),
            client_error: None,
        });
    }
    let sys_id = ServerContext::require_bound_system(bound_entry, BEYONCE_SVC)?;
    let Some(ship_id) = session.ship_id else {
        return Err(BridgeRpcError {
            code: "NoActiveShip".into(),
            message: "Session has no active ship".into(),
            client_error: None,
        });
    };
    crate::services::tourney_service::check_tourney_move_restricted(ctx, sys_id, char_id)?;
    let raw_dir = crate::router::RpcArgs::positional(args)
        .req_finite_vec3(0)
        .map_err(|e| BridgeRpcError {
            code: "InvalidArguments".into(),
            message: e.message,
            client_error: None,
        })?;
    let dir = raw_dir.normalize_or_zero();
    let direction = if dir.length_squared() > 1e-6 { dir } else { DVec3::X };
    let Some(handle) = ctx.systems.get_handle(sys_id) else {
        return Err(BridgeRpcError::ship_not_in_space(ship_id, Some(char_id), Some(sys_id), "CmdGotoDirection", "Active ship is not spawned in Ballpark"));
    };
    let Some((snap_tick, current_ball)) = handle.get_ball_snapshot(ship_id).await.map_err(|e| BridgeRpcError {
        code: "DestinyCommandFailed".into(),
        message: e,
        client_error: None,
    })? else {
        return Err(BridgeRpcError::ship_not_in_space(ship_id, Some(char_id), Some(sys_id), "CmdGotoDirection", "Active ship is not spawned in Ballpark"));
    };
    let warp_decision = crate::services::nav_warp_interdiction::evaluate_warp_command_decision(
        Some(&handle),
        &current_ball,
        eve_proto::WarpCommand::GotoDirection,
        "CmdGotoDirection",
        true,
    )?;
    ensure_ship_not_immobilized(ctx, &handle, ship_id).await?;
    ensure_not_mjd_spooling(&handle, ship_id).await?;
    match warp_decision {
        crate::services::nav_warp_interdiction::WarpCommandCheck::NoopSuccess => {
            return Ok(PyRep::Integer(snap_tick as i64));
        }
        crate::services::nav_warp_interdiction::WarpCommandCheck::DeferredUntilWarpEnd => {
            crate::services::nav_warp_interdiction::commit_deferred_warp_command(
                &handle,
                ship_id,
                eve_proto::WarpPhaseKind::Decelerating,
                "CmdGotoDirection",
                crate::system_actor::PendingPostWarpAction::GotoDirection { direction },
            )
            .await?;
            return Ok(PyRep::Integer(snap_tick as i64));
        }
        crate::services::nav_warp_interdiction::WarpCommandCheck::Proceed => {}
    }
    if current_ball.speed_fraction > 0.0 {
        if let MovementMode::GotoDirection { direction: cur_dir } = &current_ball.mode {
            if crate::router::destiny_delivery_policy::directions_within_duplicate_threshold(
                *cur_dir, direction,
            ) {
                return Ok(PyRep::Integer(snap_tick as i64));
            }
        }
    }
    let tick = set_mode_breaking_protection_and_throttle(
        ctx,
        &handle,
        char_id,
        ship_id,
        MovementMode::GotoDirection { direction },
        current_ball.speed_fraction <= 0.0,
    )
    .await?;
    sync_ship_cloak_and_mjfg_after_movement(ctx, char_id, sys_id, ship_id).await;
    cancel_pending_warp_align_if_needed(&handle, ship_id, &current_ball.mode);
    Ok(PyRep::Integer(tick as i64))
}

pub(crate) async fn handle_cmd_stop(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    if let Some(ship_id) = session.ship_id {
        crate::services::structure_control_ops::reject_if_controlling_structure(ctx, ship_id, "stop structure")?;
    }
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(BridgeRpcError {
            code: "NotInSpace".into(),
            message: "Cannot issue stop command while docked".into(),
            client_error: None,
        });
    }
    let sys_id = ServerContext::require_bound_system(bound_entry, BEYONCE_SVC)?;
    let Some(ship_id) = session.ship_id else {
        return Err(BridgeRpcError {
            code: "NoActiveShip".into(),
            message: "Session has no active ship".into(),
            client_error: None,
        });
    };
    let Some(handle) = ctx.systems.get_handle(sys_id) else {
        return Err(BridgeRpcError::ship_not_in_space(ship_id, Some(char_id), Some(sys_id), "CmdStop", "Active ship is not spawned in Ballpark"));
    };
    ensure_not_mjd_spooling(&handle, ship_id).await?;
    let Some((snap_tick, current_ball)) = handle.get_ball_snapshot(ship_id).await.map_err(|e| BridgeRpcError {
        code: "DestinyCommandFailed".into(),
        message: e,
        client_error: None,
    })? else {
        return Err(BridgeRpcError::ship_not_in_space(ship_id, Some(char_id), Some(sys_id), "CmdStop", "Active ship is not spawned in Ballpark"));
    };
    if !matches!(
        crate::services::nav_warp_interdiction::evaluate_ball_warp_command(
            Some(&handle),
            &current_ball,
            eve_proto::WarpCommand::Stop,
            "CmdStop",
            Some(crate::system_actor::PendingPostWarpAction::Stop),
            false,
        )
        .await?,
        crate::services::nav_warp_interdiction::WarpCommandCheck::Proceed
    ) {
        return Ok(PyRep::Integer(snap_tick as i64));
    }
    let was_stationary_stop = matches!(current_ball.mode, MovementMode::Stop)
        && current_ball.speed_fraction <= 0.0;
    let tick = set_mode_breaking_protection_and_throttle(
        ctx,
        &handle,
        char_id,
        ship_id,
        MovementMode::Stop,
        false,
    )
    .await?;
    sync_ship_cloak_and_mjfg_after_movement(ctx, char_id, sys_id, ship_id).await;
    cancel_pending_warp_align_if_needed(&handle, ship_id, &current_ball.mode);
    // Live TCP sessions (`!session.address.is_empty()`) receive `[SetSpeedFraction, Stop, SetBallVelocity]`
    // via `macho_listener` / `main` draining `observer_events` into a single `DoDestinyUpdate`.
    if session.address.is_empty() && !was_stationary_stop {
        let pre_stop_vel = current_ball.velocity;
        let stop_updates = vec![
            PyRep::Tuple(vec![
                PyRep::Integer(tick as i64),
                PyRep::Tuple(vec![
                    PyRep::String("SetSpeedFraction".into()),
                    PyRep::Tuple(vec![PyRep::Integer(ship_id), PyRep::Real(0.0)]),
                ]),
            ]),
            PyRep::Tuple(vec![
                PyRep::Integer(tick as i64),
                PyRep::Tuple(vec![
                    PyRep::String("Stop".into()),
                    PyRep::Tuple(vec![PyRep::Integer(ship_id)]),
                ]),
            ]),
            PyRep::Tuple(vec![
                PyRep::Integer(tick as i64),
                PyRep::Tuple(vec![
                    PyRep::String("SetBallVelocity".into()),
                    PyRep::Tuple(vec![
                        PyRep::Integer(ship_id),
                        PyRep::Real(pre_stop_vel.x),
                        PyRep::Real(pre_stop_vel.y),
                        PyRep::Real(pre_stop_vel.z),
                    ]),
                ]),
            ]),
        ];
        crate::services::notify_emitters_space_dungeons::emit_destiny_updates(
            ctx,
            char_id,
            vec![PyRep::Tuple(vec![
                PyRep::List(stop_updates),
                PyRep::Bool(false),
            ])],
        );
    }
    let res = PyRep::Integer(tick as i64);
    let _ = crate::services::pve_dungeon_runtime::on_dungeon_approach(
        ctx, char_id, sys_id, ship_id, None,
    )
    .await;
    Ok(res)
}

pub(crate) async fn handle_cmd_set_speed_fraction(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    if let Some(ship_id) = session.ship_id {
        crate::services::structure_control_ops::reject_if_controlling_structure(ctx, ship_id, "change structure speed")?;
    }
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(BridgeRpcError {
            code: "NotInSpace".into(),
            message: "Cannot change speed fraction while docked".into(),
            client_error: None,
        });
    }
    let sys_id = ServerContext::require_bound_system(bound_entry, BEYONCE_SVC)?;
    let Some(ship_id) = session.ship_id else {
        return Err(BridgeRpcError {
            code: "NoActiveShip".into(),
            message: "Session has no active ship".into(),
            client_error: None,
        });
    };
    crate::services::tourney_service::check_tourney_move_restricted(ctx, sys_id, char_id)?;
    let fraction = crate::router::RpcArgs::positional(args)
        .req_non_negative_f64(0, "speedFraction")
        .map_err(|e| BridgeRpcError {
            code: "InvalidSpeedFraction".into(),
            message: e.message,
            client_error: None,
        })?;
    let Some(handle) = ctx.systems.get_handle(sys_id) else {
        return Err(BridgeRpcError::ship_not_in_space(ship_id, Some(char_id), Some(sys_id), "CmdSetSpeedFraction", "Active ship is not spawned in Ballpark"));
    };
    ensure_not_mjd_spooling(&handle, ship_id).await?;
    let Some((snap_tick, current_ball)) = handle.get_ball_snapshot(ship_id).await.map_err(|e| BridgeRpcError {
        code: "DestinyCommandFailed".into(),
        message: e,
        client_error: None,
    })? else {
        return Err(BridgeRpcError::ship_not_in_space(ship_id, Some(char_id), Some(sys_id), "CmdSetSpeedFraction", "Active ship is not spawned in Ballpark"));
    };
    let warp_exit_deferred_or_noop = matches!(
        crate::services::nav_warp_interdiction::evaluate_ball_warp_command(
            Some(&handle),
            &current_ball,
            eve_proto::WarpCommand::SetSpeedFraction,
            "CmdSetSpeedFraction",
            (fraction <= 0.0).then_some(crate::system_actor::PendingPostWarpAction::Stop),
            fraction > 0.0,
        )
        .await?,
        crate::services::nav_warp_interdiction::WarpCommandCheck::NoopSuccess
            | crate::services::nav_warp_interdiction::WarpCommandCheck::DeferredUntilWarpEnd
    );
    if fraction > 0.0 {
        ensure_ship_not_immobilized(ctx, &handle, ship_id).await?;
    }
    if warp_exit_deferred_or_noop {
        // Autopilot `CmdSetSpeedFraction(>0)` is a no-op during decel skew (`#1439`); `0.0` defers within 1 tick of exit.
        return Ok(PyRep::Integer(snap_tick as i64));
    }
    let clamped = fraction.clamp(0.0, 1.0);
    let warp_tick = if let MovementMode::Warp {
        destination,
        phase: eve_destiny::WarpPhase::Aligning,
        ..
    } = current_ball.mode
    {
        if clamped <= 0.0 {
            let tick = set_mode_breaking_protection_and_throttle(
                ctx,
                &handle,
                char_id,
                ship_id,
                MovementMode::Stop,
                false,
            )
            .await?;
            cancel_pending_warp_align_if_needed(&handle, ship_id, &current_ball.mode);
            Some(tick)
        } else if clamped < 0.75 {
            let dir = (destination - current_ball.position).normalize_or_zero();
            let direction = if dir.length_squared() > 1e-6 { dir } else { DVec3::X };
            let _ = set_mode_breaking_protection_and_throttle(
                ctx,
                &handle,
                char_id,
                ship_id,
                MovementMode::GotoDirection { direction },
                false,
            )
            .await?;
            cancel_pending_warp_align_if_needed(&handle, ship_id, &current_ball.mode);
            Some(
                handle
                    .set_speed_fraction(ship_id, clamped)
                    .await
                    .map_err(map_destiny_nav_err)?,
            )
        } else {
            None
        }
    } else {
        None
    };
    let tick = match warp_tick {
        Some(t) => t,
        None => finish_movement_breaking_protection(
            ctx,
            char_id,
            ship_id,
            handle
                .set_speed_fraction_breaking_protection(
                    ship_id,
                    Some(char_id),
                    clamped,
                    crate::system_actor::ProtectionBreakReason::SubwarpMovement,
                    ctx.now_unix(),
                )
                .await,
        )?,
    };
    sync_ship_cloak_and_mjfg_after_movement(ctx, char_id, sys_id, ship_id).await;
    Ok(PyRep::Integer(tick as i64))
}

pub(crate) async fn handle_cmd_orbit_or_follow(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    method: &str,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    if let Some(ship_id) = session.ship_id {
        crate::services::structure_control_ops::reject_if_controlling_structure(ctx, ship_id, "orbit or follow")?;
    }
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(BridgeRpcError {
            code: "NotInSpace".into(),
            message: "Cannot orbit, approach, or keep at range while docked".into(),
            client_error: None,
        });
    }
    let sys_id = ServerContext::require_bound_system(bound_entry, BEYONCE_SVC)?;
    let Some(ship_id) = session.ship_id else {
        return Err(BridgeRpcError {
            code: "NoActiveShip".into(),
            message: "Session has no active ship".into(),
            client_error: None,
        });
    };
    crate::services::tourney_service::check_tourney_move_restricted(ctx, sys_id, char_id)?;
    let rpc = crate::router::RpcArgs::positional(args);
    let target_id = rpc
        .req_positive_i64(0, "targetID")
        .map_err(|e| BridgeRpcError::invalid_navigation_target(None, "invalid_target_id", e.message))?;
    if target_id == ship_id {
        return Err(BridgeRpcError::invalid_target_self(
            ship_id,
            "self_orbit_or_follow",
            "Cannot orbit, approach, or follow own ship",
        ));
    }
    let Some(handle) = ctx.systems.get_handle(sys_id) else {
        return Err(BridgeRpcError::ship_not_in_space(ship_id, Some(char_id), Some(sys_id), method, "Active ship is not spawned in Ballpark"));
    };
    let Some((snap_tick, current_ball)) = handle.get_ball_snapshot(ship_id).await.map_err(|e| BridgeRpcError {
        code: "DestinyCommandFailed".into(),
        message: e,
        client_error: None,
    })? else {
        return Err(BridgeRpcError::ship_not_in_space(ship_id, Some(char_id), Some(sys_id), method, "Active ship is not spawned in Ballpark"));
    };
    let warp_cmd = if method == "CmdFollowBall" {
        eve_proto::WarpCommand::FollowBall
    } else {
        eve_proto::WarpCommand::Orbit
    };
    let warp_decision = crate::services::nav_warp_interdiction::evaluate_warp_command_decision(
        Some(&handle),
        &current_ball,
        warp_cmd,
        method,
        true,
    )?;
    let Some(_) = resolve_system_target_position(ctx, sys_id, char_id, target_id).await else {
        return Err(BridgeRpcError {
            code: "TargetNotFound".into(),
            message: format!("Target {target_id} not found in system {sys_id}"),
            client_error: None,
        });
    };
    let default_range = if method == "CmdFollowBall" {
        0.0
    } else {
        2_500.0
    };
    let range = rpc
        .opt_non_negative_f64(1, "range")
        .map_err(|e| BridgeRpcError {
            code: "InvalidRange".into(),
            message: e.message,
            client_error: None,
        })?
        .unwrap_or(default_range);
    let mode = if method == "CmdOrbit" {
        MovementMode::Orbit { target_id, range }
    } else {
        MovementMode::Follow { target_id, range }
    };
    ensure_ship_not_immobilized(ctx, &handle, ship_id).await?;
    ensure_not_mjd_spooling(&handle, ship_id).await?;
    match warp_decision {
        crate::services::nav_warp_interdiction::WarpCommandCheck::NoopSuccess => {
            let _ = ctx.systems.ensure_stargate_destination_loaded_for_intent(
                sys_id, target_id, ctx.now_machonet_wallclock_ms(),
            );
            return Ok(PyRep::Integer(snap_tick as i64));
        }
        crate::services::nav_warp_interdiction::WarpCommandCheck::DeferredUntilWarpEnd => {
            let deferred_action = crate::system_actor::PendingPostWarpAction::Orbit {
                target_id,
                range,
            };
            crate::services::nav_warp_interdiction::commit_deferred_warp_command(
                &handle,
                ship_id,
                eve_proto::WarpPhaseKind::Decelerating,
                method,
                deferred_action,
            )
            .await?;
            let _ = ctx.systems.ensure_stargate_destination_loaded_for_intent(
                sys_id, target_id, ctx.now_machonet_wallclock_ms(),
            );
            return Ok(PyRep::Integer(snap_tick as i64));
        }
        crate::services::nav_warp_interdiction::WarpCommandCheck::Proceed => {}
    }
    let needs_full_speed =
        !matches!(mode, MovementMode::Follow { .. }) && current_ball.speed_fraction <= 0.0;
    let tick = set_mode_breaking_protection_and_throttle(
        ctx,
        &handle,
        char_id,
        ship_id,
        mode,
        needs_full_speed,
    )
    .await?;
    sync_ship_cloak_and_mjfg_after_movement(ctx, char_id, sys_id, ship_id).await;
    let res = PyRep::Integer(tick as i64);
    let _ = ctx.systems.ensure_stargate_destination_loaded_for_intent(
        sys_id,
        target_id,
        ctx.now_machonet_wallclock_ms(),
    );
    cancel_pending_warp_align_if_needed(&handle, ship_id, &current_ball.mode);
    let _ = crate::services::pve_dungeon_runtime::on_dungeon_approach(
        ctx,
        char_id,
        sys_id,
        ship_id,
        Some(target_id),
    )
    .await;
    Ok(res)
}

pub(crate) async fn handle_cmd_align_to(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    if let Some(ship_id) = session.ship_id {
        crate::services::structure_control_ops::reject_if_controlling_structure(ctx, ship_id, "align structure")?;
    }
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(BridgeRpcError {
            code: "NotInSpace".into(),
            message: "Cannot align while docked".into(),
            client_error: None,
        });
    }
    let sys_id = ServerContext::require_bound_system(bound_entry, BEYONCE_SVC)?;
    let Some(ship_id) = session.ship_id else {
        return Err(BridgeRpcError {
            code: "NoActiveShip".into(),
            message: "Session has no active ship".into(),
            client_error: None,
        });
    };
    crate::services::tourney_service::check_tourney_move_restricted(ctx, sys_id, char_id)?;
    let bookmark_id = kwargs.get("bookmarkID").and_then(|v| v.as_i64());
    let target_id = kwargs
        .get("dstID")
        .and_then(|v| v.as_i64())
        .or_else(|| args.first().and_then(|a| a.as_i64()))
        .unwrap_or(0);
    if bookmark_id.is_none() && target_id <= 0 {
        return Err(BridgeRpcError::invalid_navigation_target(
            None,
            "invalid_align_target_id",
            "Align target ID must be a positive integer",
        ));
    }
    if bookmark_id.is_none() && target_id == ship_id {
        return Err(BridgeRpcError::invalid_target_self(
            ship_id,
            "self_align",
            "Cannot align to own ship",
        ));
    }
    let Some(handle) = ctx.systems.get_handle(sys_id) else {
        return Err(BridgeRpcError::ship_not_in_space(ship_id, Some(char_id), Some(sys_id), "CmdAlignTo", "Active ship is not spawned in Ballpark"));
    };
    let Some((snap_tick, current_ball)) = handle.get_ball_snapshot(ship_id).await.map_err(|e| BridgeRpcError {
        code: "DestinyCommandFailed".into(),
        message: e,
        client_error: None,
    })? else {
        return Err(BridgeRpcError::ship_not_in_space(ship_id, Some(char_id), Some(sys_id), "CmdAlignTo", "Active ship is not spawned in Ballpark"));
    };
    let warp_decision = crate::services::nav_warp_interdiction::evaluate_warp_command_decision(
        Some(&handle),
        &current_ball,
        eve_proto::WarpCommand::AlignTo,
        "CmdAlignTo",
        true,
    )?;
    let target_pos_opt = if let Some(bm_id) = bookmark_id {
        if is_abyssal_system(&ctx.sde, sys_id) {
            return Err(BridgeRpcError {
                code: "CannotWarpInAbyssalSpace".into(),
                message: "Bookmarks and warp navigation are disabled inside Abyssal Deadspace".into(),
                client_error: None,
            });
        }
        if sys_id == crate::services::space_warp_jump::SOLAR_SYSTEM_ZARZAKH {
            return Err(BridgeRpcError::from_user_key(eve_proto::UserErrorKey::DunBlacklistCannotWarp));
        }
        ctx.db.with_snapshot(|snap| {
            snap.bookmarks
                .get(&bm_id)
                .filter(|b| b.owner_id == char_id && b.solar_system_id == sys_id)
                .map(|b| DVec3::new(b.x, b.y, b.z))
        })
    } else {
        resolve_system_target_position(ctx, sys_id, char_id, target_id).await
    };
    let Some(target_pos) = target_pos_opt else {
        let reported_target = bookmark_id.unwrap_or(target_id);
        return Err(BridgeRpcError {
            code: "TargetNotFound".into(),
            message: format!("Target {reported_target} not found in system {sys_id}"),
            client_error: None,
        });
    };
    let dir = (target_pos - current_ball.position).normalize_or_zero();
    let direction = if dir.length_squared() > 1e-6 { dir } else { DVec3::X };
    ensure_ship_not_immobilized(ctx, &handle, ship_id).await?;
    ensure_not_mjd_spooling(&handle, ship_id).await?;
    match warp_decision {
        crate::services::nav_warp_interdiction::WarpCommandCheck::NoopSuccess => {
            return Ok(PyRep::Integer(snap_tick as i64));
        }
        crate::services::nav_warp_interdiction::WarpCommandCheck::DeferredUntilWarpEnd => {
            crate::services::nav_warp_interdiction::commit_deferred_warp_command(
                &handle,
                ship_id,
                eve_proto::WarpPhaseKind::Decelerating,
                "CmdAlignTo",
                crate::system_actor::PendingPostWarpAction::AlignToPoint { target_pos },
            )
            .await?;
            return Ok(PyRep::Integer(snap_tick as i64));
        }
        crate::services::nav_warp_interdiction::WarpCommandCheck::Proceed => {}
    }
    let tick = set_mode_breaking_protection_and_throttle(
        ctx,
        &handle,
        char_id,
        ship_id,
        MovementMode::GotoDirection { direction },
        true,
    )
    .await?;
    sync_ship_cloak_and_mjfg_after_movement(ctx, char_id, sys_id, ship_id).await;
    let res = PyRep::Integer(tick as i64);
    if target_id > 0 {
        let _ = ctx.systems.ensure_stargate_destination_loaded_for_intent(
            sys_id,
            target_id,
            ctx.now_machonet_wallclock_ms(),
        );
    }
    cancel_pending_warp_align_if_needed(&handle, ship_id, &current_ball.mode);
    let _ = crate::services::pve_dungeon_runtime::on_dungeon_approach(
        ctx,
        char_id,
        sys_id,
        ship_id,
        (target_id > 0).then_some(target_id),
    )
    .await;
    Ok(res)
}

const TYPE_ID_CAPITAL_MJFG: u32 = 83485;

pub(crate) async fn sync_ship_cloak_and_mjfg_from_fitting(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: u32,
    ship_id: i64,
) {
    sync_ship_cloak_and_mjfg_with_options(ctx, char_id, sys_id, ship_id, false).await;
}

/// Passive post-movement / warp cloak & MJFG reconciliation that respects an active
/// proximity/forced actor decloak window (`!cs.is_cloaked && decloak_targeting_delay > 0`
/// with no fresh cloak cycle velocity multiplier) and cleans up stale `module_active_states`
/// without interfering with explicit `dogmaIM.Activate` re-cloaking (`F-OWN-1`, `RT-80`).
pub(crate) async fn sync_ship_cloak_and_mjfg_after_movement(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: u32,
    ship_id: i64,
) {
    sync_ship_cloak_and_mjfg_with_options(ctx, char_id, sys_id, ship_id, true).await;
}

async fn sync_ship_cloak_and_mjfg_with_options(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: u32,
    ship_id: i64,
    respect_actor_decloak_delay: bool,
) {
    #[derive(Default)]
    struct CloakSyncOutcome {
        cloak_before: bool,
        cloak_now: bool,
        new_max_velocity: Option<f64>,
        record_cloak_db: Option<bool>,
        clear_stale_cloak_db: bool,
    }

    let (has_cloak_mod, active_cloak, active_cap_mjfg, db_ship_type_id) =
        ctx.db.with_snapshot(|snap| {
            let mut has_cloak = false;
            let mut active_cloak: Option<(i64, u32)> = None;
            let mut cap_mjfg = false;
            let ship_tid = snap.items.get(&ship_id).map(|i| i.type_id);
            for item in snap.items.items_in_location(ship_id) {
                if item.owner_id == char_id
                    && matches!(item.flag as u16, 11..=34 | 125..=132)
                {
                    let is_active = snap.module_active_states.contains(&item.item_id);
                    let is_cloak = ctx
                        .sde
                        .types
                        .get(&item.type_id)
                        .map(|t| t.group_id == 330)
                        .unwrap_or(false);
                    if is_cloak {
                        has_cloak = true;
                        if is_active {
                            active_cloak = Some((item.item_id, item.type_id));
                        }
                    }
                    if item.type_id == TYPE_ID_CAPITAL_MJFG && is_active {
                        cap_mjfg = true;
                    }
                }
            }
            (has_cloak, active_cloak, cap_mjfg, ship_tid)
        });

    sync_tether(ctx, char_id, sys_id, ship_id).await;

    let Some(handle) = ctx.systems.get_handle(sys_id) else {
        return;
    };
    let Some(cs_probe) = handle.get_combat_state(ship_id).await.ok().flatten() else {
        return;
    };
    if !has_cloak_mod && !active_cap_mjfg && !cs_probe.is_cloaked {
        return;
    }
    let Some((_, ball)) = handle.get_ball_snapshot(ship_id).await.ok().flatten() else {
        return;
    };

    let ship_type_id = db_ship_type_id.unwrap_or(ball.type_id);
    let in_abyssal = is_abyssal_system(&ctx.sde, sys_id);
    let cloak_params = active_cloak
        .filter(|_| !in_abyssal)
        .map(|(cloak_item_id, cloak_type_id)| {
            let is_covert = ctx
                .sde
                .types
                .get(&cloak_type_id)
                .map(|t| {
                    t.effect_ids.iter().any(|&eid| {
                        ctx.sde
                            .effects
                            .get(&eid)
                            .is_some_and(|e| e.name == "cloakingWarpSafe" || e.is_warp_safe)
                    })
                })
                .unwrap_or(false);
            let vel_attr_id =
                crate::services::space_navigation_advanced::max_velocity_cloak_attr_id(&ctx.sde);
            let vel_mult = if is_covert {
                1.0
            } else {
                vel_attr_id
                    .and_then(|aid| {
                        ctx.sde
                            .types
                            .get(&cloak_type_id)
                            .and_then(|t| t.default_attributes.get(&aid).copied())
                    })
                    .unwrap_or(1.0)
            };
            let cloaking_skill = ctx
                .character_skill_levels(char_id)
                .get(&11579)
                .copied()
                .unwrap_or(0);
            let targeting_delay_s =
                crate::services::space_navigation_advanced::compute_decloak_targeting_delay_for_module(
                    ctx,
                    char_id,
                    ship_id,
                    ship_type_id,
                    Some(cloak_item_id),
                    cloak_type_id,
                    cloaking_skill as u8,
                );
            (is_covert, vel_mult, targeting_delay_s)
        });
    let cloak_recorded = ctx.db.with_snapshot(|snap| {
        crate::services::mobile_deployables::read_deployable_state_snap(snap)
            .cloak_activated_unix
            .contains_key(&ship_id)
    });

    let outcome_arc = std::sync::Arc::new(std::sync::Mutex::new(CloakSyncOutcome::default()));
    let outcome_for_closure = outcome_arc.clone();
    // Apply only cloak and MJFG mutations inside the actor so concurrent damage,
    // capacitor drain/recharge, and unrelated timers are never clobbered.
    let modified = handle
        .modify_combat_state(ship_id, move |cs| {
            let mut ball_scratch = ball;
            let mut ball_changed = false;
            let mut record_cloak_db = None;
            let cloak_before = cs.is_cloaked;
            // Only suppress stale DB cloak state during passive post-movement syncs when
            // `decloak_targeting_delay_remaining_s > 0` and no active cloak cycle multiplier
            // has been staged by `dogmaIM.Activate` (`F-OWN-1`, `RT-80`).
            let actor_recently_decloaked = respect_actor_decloak_delay
                && !cs.is_cloaked
                && cs.decloak_targeting_delay_remaining_s > 0.0
                && cs.cloak_velocity_multiplier.is_none();

            if let Some((is_covert, vel_mult, targeting_delay_s)) =
                cloak_params.filter(|_| !actor_recently_decloaked)
            {
                if !cs.is_cloaked {
                    cs.capture_missing_baselines(&ball_scratch);
                    cs.cloak_velocity_multiplier = Some(vel_mult);
                    cs.recompute_attributes(&mut ball_scratch);
                    cs.is_cloaked = true;
                    cs.is_covert_cloak = is_covert;
                    cs.cloak_stabilization_remaining_s = 900.0;
                    cs.cloak_configured_targeting_delay_s = targeting_delay_s;
                    if !cloak_recorded {
                        record_cloak_db = Some(true);
                    }
                    ball_changed = true;
                } else {
                    if cs.is_covert_cloak != is_covert {
                        cs.is_covert_cloak = is_covert;
                    }
                    if cs.cloak_stabilization_remaining_s <= 0.0 && !cloak_recorded {
                        cs.cloak_stabilization_remaining_s = 900.0;
                    }
                    if !cloak_recorded {
                        record_cloak_db = Some(true);
                    }
                    if (cs.cloak_configured_targeting_delay_s - targeting_delay_s).abs() > 1e-6 {
                        cs.cloak_configured_targeting_delay_s = targeting_delay_s;
                    }
                }
            } else if cs.is_cloaked && (cs.gate_cloak_remaining_ticks == 0 || in_abyssal) {
                cs.is_cloaked = false;
                cs.is_covert_cloak = false;
                cs.cloak_stabilization_remaining_s = 0.0;
                record_cloak_db = Some(false);
                cs.decloak_targeting_delay_remaining_s = cs
                    .decloak_targeting_delay_remaining_s
                    .max(cs.cloak_configured_targeting_delay_s);
                if cs.cloak_velocity_multiplier.take().is_some() {
                    cs.recompute_attributes(&mut ball_scratch);
                    ball_changed = true;
                }
            } else if !cs.is_cloaked {
                if in_abyssal && cs.cloak_velocity_multiplier.take().is_some() {
                    cs.recompute_attributes(&mut ball_scratch);
                    ball_changed = true;
                }
                if cloak_recorded {
                    record_cloak_db = Some(false);
                }
            }

            if active_cap_mjfg && cs.mjfg_spool_remaining_s <= 0.0 && cs.mjfg_sig_multiplier.is_none() {
                cs.capture_missing_baselines(&ball_scratch);
                cs.mjfg_spool_remaining_s = 9.0;
                cs.mjfg_sig_multiplier = Some(2.5);
                cs.recompute_attributes(&mut ball_scratch);
            }

            if let Ok(mut out) = outcome_for_closure.lock() {
                out.cloak_before = cloak_before;
                out.cloak_now = cs.is_cloaked;
                out.new_max_velocity = ball_changed.then_some(ball_scratch.max_velocity);
                out.record_cloak_db = record_cloak_db;
                out.clear_stale_cloak_db = actor_recently_decloaked && cloak_params.is_some();
            }
        })
        .await;
    if !matches!(modified, Ok(Some(_))) {
        return;
    }

    let (cloak_before, cloak_now, new_max_velocity, record_cloak_db, clear_stale_cloak_db) =
        outcome_arc
            .lock()
            .map(|out| {
                (
                    out.cloak_before,
                    out.cloak_now,
                    out.new_max_velocity,
                    out.record_cloak_db,
                    out.clear_stale_cloak_db,
                )
            })
            .unwrap_or((false, false, None, None, false));

    match record_cloak_db {
        Some(true) => crate::services::mobile_deployables_ext::record_ship_cloak_activated(ctx, ship_id),
        Some(false) => crate::services::mobile_deployables_ext::clear_ship_cloak_activated(ctx, ship_id),
        None => {}
    }

    if let Some(max_velocity) = new_max_velocity {
        // Update `max_velocity` in-place via `SetMaxSpeed` rather than calling `spawn_ball`,
        // which would remove and re-add the ball, wiping `CombatState` and breaking target locks.
        let _ = handle.set_ball_max_velocity(ship_id, max_velocity).await;
    }
    if cloak_now != cloak_before {
        emit_cloak_transition(ctx, sys_id, ship_id, cloak_now).await;
        if cloak_before && !cloak_now && in_abyssal && active_cloak.is_some() {
            crate::services::notify_emitters_channel_events::emit_cloak_module_force_deactivated(
                ctx,
                char_id,
                "AbyssalDeadspaceCloakBlocked",
                0.0,
            );
        }
    }
    if in_abyssal || clear_stale_cloak_db {
        if let Some((cloak_item_id, _)) = active_cloak {
            let mut removed = false;
            let _: Result<(), ()> = ctx.db.try_with_mut_snapshot(|snap| {
                removed = snap.module_active_states.remove(&cloak_item_id);
                Ok(())
            });
            if removed {
                let _ = ctx.invalidate_and_push_fit(ship_id);
            }
        }
    }
}

/// Returns `true` when `container_loc_id` lies in a non-void solar system ID range.
pub(crate) fn is_non_void_container_space_location(container_loc_id: i64) -> bool {
    is_non_void_solar_system_id_range(container_loc_id)
}

/// Extracts an integer `itemID` from a bare `PyRep::Integer` or EVE item descriptor
/// (`KeyVal`, `Dict`, `DBRow`, `Object`, or `ObjectEx` carrying an integer `"itemID"` field).
fn extract_container_item_id(rep: &PyRep) -> Option<i64> {
    match rep {
        PyRep::Integer(id) => Some(*id),
        PyRep::KeyVal(_)
        | PyRep::Dict(_)
        | PyRep::DBRow { .. }
        | PyRep::Object { .. }
        | PyRep::ObjectEx { .. } => match rep.dict_get("itemID") {
            Some(PyRep::Integer(id)) => Some(*id),
            _ => None,
        },
        _ => None,
    }
}

/// Enforces in-space 2,500m edge-to-edge proximity when opening a cargo or secure container
/// in space (`feat:inventory.jetcan-capacity-and-despawn`).
pub async fn verify_in_space_container_proximity(
    ctx: &ServerContext,
    char_id: i64,
    container_loc_id: i64,
    container_id: i64,
) -> Result<(), BridgeRpcError> {
    if !is_non_void_container_space_location(container_loc_id) {
        return Ok(());
    }
    let sys_id = container_loc_id as u32;
    let (char_sys, docked, ship_id) = ctx.db.with_snapshot(|snap| {
        let ch = snap.characters.get(&char_id);
        (
            ch.map(|c| c.solar_system_id).unwrap_or(0),
            ch.and_then(|c| c.station_id.or(c.structure_id)),
            ch.map(|c| c.active_ship_id).unwrap_or(0),
        )
    });
    if docked.is_some() || char_sys != sys_id {
        return Err(BridgeRpcError::new(
            "NotInSameSolarSystem",
            format!("Caller must be in space in solar system {sys_id} to open container {container_id}"),
        ));
    }
    if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
        if let (Ok(Some((_, ship_ball))), Ok(Some((_, cont_ball)))) = (
            sys_handle.get_ball_snapshot(ship_id).await,
            sys_handle.get_ball_snapshot(container_id).await,
        ) {
            let edge_dist = ((ship_ball.position - cont_ball.position).length()
                - ship_ball.radius
                - cont_ball.radius)
                .max(0.0);
            if edge_dist > 2_500.0 {
                return Err(BridgeRpcError::new(
                    "OutOfRange",
                    format!("Container {container_id} is out of 2,500m range ({edge_dist:.1}m)"),
                ));
            }
        }
    }
    Ok(())
}

/// Post-hook after inventory, fitting, and trade item operations: registers newly jettisoned
/// in-space container lifetimes, refreshes accessed anchored container timestamps, and
/// reconciles in-space ship cloak / capital MJFG state from active fitting changes.
pub async fn post_inventory_fitting_hook(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    method: &str,
    args: &[PyRep],
) {
    let Some(char_id) = session.character_id else {
        return;
    };
    let now_unix = ctx.now_unix();

    match method {
        "Drop" => {
            use crate::services::fitting_containers_ships::{
                GROUP_AUDIT_LOG_SECURE_CONTAINER, GROUP_CARGO_CONTAINER,
                GROUP_SECURE_CARGO_CONTAINER,
            };
            let Some(sys_id) = session.solar_system_id else {
                return;
            };
            let new_containers: Vec<(i64, u32)> = ctx.db.with_mut_snapshot(|snap| {
                let candidates: Vec<(i64, u32)> = snap
                    .items
                    .items_in_location(sys_id as i64)
                    .filter(|i| {
                        i.flag == eve_db::InventoryFlag::None
                            && !snap.sp6_lifecycle.space_object_meta.contains_key(&i.item_id)
                            && ctx.sde.types.get(&i.type_id).is_some_and(|t| {
                                matches!(
                                    t.group_id,
                                    GROUP_CARGO_CONTAINER
                                        | GROUP_SECURE_CARGO_CONTAINER
                                        | GROUP_AUDIT_LOG_SECURE_CONTAINER
                                )
                            })
                    })
                    .map(|i| (i.item_id, i.type_id))
                    .collect();
                for &(iid, _) in &candidates {
                    crate::sp6_lifecycle::record_wreck_or_container_meta_in_snap(
                        snap, iid, now_unix, false,
                    );
                }
                candidates
            });
            for (iid, tid) in new_containers {
                crate::services::combat_crimewatch::register_container_lifetime(
                    ctx, iid, sys_id, tid, char_id, now_unix, false,
                );
            }
        }
        "ValidateItemCanBeOpened" | "ValidateItemListCanBeOpened" | "List" => {
            let mut opened_ids = Vec::new();
            if let Some(b) = bound_entry {
                opened_ids.push(b.object_id);
            }
            if let [first, ..] = args {
                if let Some(id) = extract_container_item_id(first).filter(|&id| id > 0) {
                    opened_ids.push(id);
                } else if let PyRep::List(l) | PyRep::Tuple(l) = first {
                    for el in l {
                        if let Some(id) = extract_container_item_id(el).filter(|&id| id > 0) {
                            opened_ids.push(id);
                        }
                    }
                }
            }
            let mut valid_ids = Vec::new();
            for cid in opened_ids {
                let loc_opt = ctx.db.with_snapshot(|s| s.items.get(&cid).map(|i| i.location_id));
                if let Some(loc_id) = loc_opt {
                    if verify_in_space_container_proximity(ctx, char_id, loc_id, cid)
                        .await
                        .is_ok()
                    {
                        valid_ids.push(cid);
                    }
                }
            }
            if !valid_ids.is_empty() {
                ctx.db.with_mut_snapshot(|snap| {
                    for cid in valid_ids {
                        if let Some(meta) = snap.sp6_lifecycle.space_object_meta.get_mut(&cid) {
                            if meta.anchor_start_unix.is_some() {
                                meta.anchor_start_unix = Some(now_unix);
                                meta.created_unix = Some(now_unix);
                            }
                        }
                    }
                });
            }
        }
        "Activate"
        | "Overload"
        | "Deactivate"
        | "TakeModuleOffline"
        | "DestroyFitting"
        | "Add"
        | "MultiAdd" => {
            if session.station_id.is_none() && session.structure_id.is_none() {
                if let (Some(sys_id), Some(ship_id)) = (session.solar_system_id, session.ship_id) {
                    sync_ship_cloak_and_mjfg_from_fitting(ctx, char_id, sys_id, ship_id).await;
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
#[path = "space_nav_travel_tests.rs"]
mod space_nav_travel_tests;

