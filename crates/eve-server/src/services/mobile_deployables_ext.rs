//! `mobile_deployables_ext` — Extended V24.01 Mobile Deployable Mechanics (`feat:structures.mobile-cyno-beacon`,
//! `feat:structures.mobile-micro-jump-unit`, `feat:structures.mobile-observatory`,
//! `feat:structures.mobile-observatory-decloak-ping`, `feat:structures.mobile-scan-inhibitor`,
//! `feat:structures.mobile-siphon`).

#![forbid(unsafe_code)]

use crate::rng::MechanicRng;
use crate::router::{NotificationTarget, ServerContext};
use crate::services::mobile_deployables::{
    read_deployable_state, read_deployable_state_snap, write_deployable_state,
    write_deployable_state_snap, MmjuSpoolEntry, PendingDecloakNotice,
    COVERT_CYNO_BEACON_DURATION_SECS, CYNO_BEACON_DURATION_SECS, DEPOT_LIFETIME_SECS,
    GROUP_MOBILE_CYNO_BEACON, GROUP_MOBILE_DEPOT, GROUP_MOBILE_MICRO_JUMP_UNIT,
    GROUP_MOBILE_TRACTOR, MMJU_JUMP_DISTANCE_M, MMJU_LIFETIME_SECS, MMJU_MAX_SHIP_MASS_KG,
    MMJU_SPOOL_TIME_SECS, MTU_LIFETIME_SECS, TYPE_COVERT_MOBILE_CYNO_BEACON,
};
#[cfg(test)]
use crate::services::mobile_deployables::MobileDeployableRecord;
use crate::system_actor::deployables_actor_ops::{
    apply_step_siphons_in_snap, is_siphon_target_pos_group,
};
#[allow(unused_imports)]
pub(crate) use crate::system_actor::deployables_actor_ops::step_ext_deployables_in_actor_collecting;
use crate::system_actor::post_unlock::{
    execute_post_unlock_ops_for_standalone, PostUnlockOps,
};
#[cfg(test)]
use eve_db::{InventoryFlag, InventoryItemRecord};
#[cfg(test)]
use eve_destiny::MovementMode;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::{attr_ids, SdeRegistry};
use eve_sde::classification::{
    classify_system, is_pochven_system, is_wormhole_system, is_zarzakh_system, SystemClass,
};
use glam::DVec3;

pub use crate::system_actor::deployables_actor_ops::{
    CLOAK_STABILIZATION_SECS, GROUP_MOBILE_OBSERVATORY, GROUP_MOBILE_SIPHON,
    MMJU_ACTIVATION_RANGE_M, OBSERVATORY_DECLOAK_PROB, OBSERVATORY_PING_INTERVAL_SECS,
    OBSERVATORY_TOTAL_PINGS, SIPHON_CYCLE_SECS, SIPHON_MAX_GRID_DIST_M,
};
pub const GROUP_MOBILE_CYNO_INHIBITOR: u32 = 1249;
pub const GROUP_MOBILE_SCAN_INHIBITOR: u32 = 1275;

pub const TYPE_HIGHSEC_AUTH_CYNO_BEACON: u32 = 58906;
pub const TYPE_MOBILE_OBSERVATORY: u32 = 58904;
pub const TYPE_MOBILE_SCAN_INHIBITOR: u32 = 33589;

pub const OBSERVATORY_DEPLOY_DELAY_SECS: u64 = 600; // 10 minutes
pub const OBSERVATORY_ACTIVE_SECS: u64 = 7_200; // 2 hours

pub const SCAN_INHIBITOR_DEPLOY_SECS: u64 = 60; // 1 minute
pub const SCAN_INHIBITOR_ACTIVE_SECS: u64 = 3_600; // 1 hour (SDE description)
pub const SCAN_INHIBITOR_RADIUS_M: f64 = 30_000.0; // 30 km
pub const SCAN_INHIBITOR_MIN_SAME_DIST_M: f64 = 100_000.0; // 100 km
pub const SCAN_INHIBITOR_MIN_INFRA_DIST_M: f64 = 75_000.0; // 75 km

pub const MMJU_MIN_SAME_DIST_M: f64 = 6_000.0; // 6 km
pub const MMJU_SPOOL_SECS_U64: u64 = 12;

pub const SIPHON_LIFETIME_SECS: u64 = 30 * 86_400; // persistent until unanchored/destroyed

fn err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError {
        code: code.into(),
        message: message.into(),
        client_error: None,
    }
}

/// Returns `true` if `group_id` is a single-use personal deployable that cannot be unanchored or scooped.
pub fn is_single_use_deployable(group_id: u32) -> bool {
    matches!(
        group_id,
        GROUP_MOBILE_MICRO_JUMP_UNIT
            | GROUP_MOBILE_CYNO_BEACON
            | GROUP_MOBILE_SCAN_INHIBITOR
            | GROUP_MOBILE_OBSERVATORY
            | GROUP_MOBILE_CYNO_INHIBITOR
    )
}

/// Resolves default anchoring/activation delay (seconds) when SDE dogma attribute `556` is absent.
pub fn default_deploy_delay_secs(sde: &SdeRegistry, type_id: u32, group_id: u32) -> f64 {
    if let Some(ms) = sde
        .types
        .get(&type_id)
        .and_then(|t| t.default_attributes.get(&556).copied())
    {
        return (ms / 1_000.0).max(1.0);
    }
    match group_id {
        GROUP_MOBILE_TRACTOR => 10.0,
        GROUP_MOBILE_OBSERVATORY => OBSERVATORY_DEPLOY_DELAY_SECS as f64,
        _ => 60.0,
    }
}

/// Resolves total lifetime (from `anchor_start_unix` until automatic decay) for a mobile deployable.
pub fn total_lifetime_secs(type_id: u32, group_id: u32, anchor_duration_secs: u64) -> u64 {
    match group_id {
        GROUP_MOBILE_DEPOT => DEPOT_LIFETIME_SECS,
        GROUP_MOBILE_TRACTOR => MTU_LIFETIME_SECS,
        GROUP_MOBILE_MICRO_JUMP_UNIT => anchor_duration_secs.saturating_add(MMJU_LIFETIME_SECS),
        GROUP_MOBILE_CYNO_BEACON => {
            let active = if type_id == TYPE_COVERT_MOBILE_CYNO_BEACON {
                COVERT_CYNO_BEACON_DURATION_SECS
            } else {
                CYNO_BEACON_DURATION_SECS
            };
            anchor_duration_secs.saturating_add(active)
        }
        GROUP_MOBILE_OBSERVATORY => anchor_duration_secs.saturating_add(OBSERVATORY_ACTIVE_SECS),
        GROUP_MOBILE_SCAN_INHIBITOR => anchor_duration_secs.saturating_add(SCAN_INHIBITOR_ACTIVE_SECS),
        GROUP_MOBILE_CYNO_INHIBITOR => 3_600,
        GROUP_MOBILE_SIPHON => SIPHON_LIFETIME_SECS,
        _ => 2 * 86_400,
    }
}

/// Resolves the pilot's active fleet ID from session or snapshot state.
pub fn caller_fleet_id(session: &SessionState, snap: &eve_db::WorldStateSnapshot, char_id: i64) -> Option<i64> {
    session.fleet_id.or_else(|| {
        snap.fleets
            .values()
            .find(|f| f.members.contains(&char_id))
            .map(|f| f.fleet_id)
    })
}

fn is_abyssal_or_void_system(sde: &eve_sde::SdeRegistry, sys_id: u32) -> bool {
    matches!(
        classify_system(sde, sys_id),
        SystemClass::Abyssal | SystemClass::Void
    )
}

/// Validates type-specific security, space-class, inhibitor/jammer, and proximity rules (`Step 4B`).
pub fn validate_ext_deployment_restrictions(
    ctx: &ServerContext,
    session: &SessionState,
    item_id: i64,
    type_id: u32,
    group_id: u32,
    sys_id: u32,
    anchor_pos: DVec3,
) -> Result<(), BridgeRpcError> {
    let char_id = session.character_id.unwrap_or(0);
    let sec = ctx
        .sde
        .solar_systems
        .get(&sys_id)
        .map(|s| s.security_status)
        .unwrap_or(1.0);

    match group_id {
        GROUP_MOBILE_CYNO_BEACON => {
            let in_fleet = ctx
                .db
                .with_snapshot(|snap| caller_fleet_id(session, snap, char_id).is_some());
            if !in_fleet {
                return Err(err(
                    "MustBeInFleet",
                    "Deploying a Mobile Cynosural Beacon requires active fleet membership",
                ));
            }
            if is_zarzakh_system(&ctx.sde, sys_id) {
                return Err(err(
                    "CynoDisallowedInZarzakh",
                    "Mobile Cynosural Beacons cannot be deployed in Zarzakh",
                ));
            }
            if is_wormhole_system(&ctx.sde, sys_id) {
                return Err(err(
                    "CantAnchorInWormhole",
                    "Mobile Cynosural Beacons cannot be deployed in wormhole space",
                ));
            }
            if is_pochven_system(&ctx.sde, sys_id) {
                return Err(err(
                    "CynoJammedInPochven",
                    "Region-wide Triglavian cyno jammer prevents deploying cynosural beacons in Pochven",
                ));
            }
            if is_abyssal_or_void_system(&ctx.sde, sys_id) {
                return Err(err(
                    "CantAnchorInAbyssal",
                    "Mobile Cynosural Beacons cannot be deployed in Abyssal space",
                ));
            }
            if sec >= 0.45 && type_id != TYPE_HIGHSEC_AUTH_CYNO_BEACON {
                return Err(err(
                    "CannotLightCynoInSystem",
                    format!("Mobile Cynosural Beacons cannot be deployed in high-security system {sys_id}"),
                ));
            }
            let is_covert = type_id == TYPE_COVERT_MOBILE_CYNO_BEACON
                || ctx
                    .sde
                    .types
                    .get(&type_id)
                    .and_then(|t| t.default_attributes.get(&1252).copied())
                    .unwrap_or(0.0)
                    > 0.0;
            if !is_covert {
                if crate::services::inventory_fitting::fitting_cyno_portal::active_cyno_jammer(ctx, sys_id)
                    .is_some()
                {
                    return Err(err(
                        "CynoJammed",
                        format!("A system-wide cynosural jammer blocks Mobile Cynosural Beacon deployment in system {sys_id}"),
                    ));
                }
                let inhibited = ctx.db.with_snapshot(|snap| {
                    crate::services::structure_acl_defense_rules::is_cyno_inhibited(
                        ctx,
                        snap,
                        sys_id,
                        Some(anchor_pos),
                    )
                });
                if inhibited {
                    return Err(err(
                        "CynoInhibited",
                        "A Mobile Cynosural Inhibitor within 100 km blocks Mobile Cynosural Beacon deployment",
                    ));
                }
            }
        }
        GROUP_MOBILE_OBSERVATORY => {
            if is_zarzakh_system(&ctx.sde, sys_id) {
                return Err(err(
                    "CantAnchorInZarzakh",
                    "Mobile Observatories cannot be deployed in Zarzakh",
                ));
            }
            if is_wormhole_system(&ctx.sde, sys_id) {
                return Err(err(
                    "CannotDeployInWormhole",
                    "Mobile Observatories cannot be deployed in wormhole space",
                ));
            }
            if is_pochven_system(&ctx.sde, sys_id) {
                return Err(err(
                    "CannotDeployInPochven",
                    "Mobile Observatories cannot be deployed in Pochven",
                ));
            }
            if is_abyssal_or_void_system(&ctx.sde, sys_id) {
                return Err(err(
                    "CannotDeployInAbyssalSpace",
                    "Mobile Observatories cannot be deployed in Abyssal space",
                ));
            }
            if sec >= 0.45 {
                return Err(err(
                    "CannotDeployInHighSec",
                    format!("Mobile Observatories cannot be deployed in high-security system {sys_id}"),
                ));
            }
            let in_deadspace = crate::services::pve_exploration::with_pve_exploration_reg(ctx, |reg| {
                reg.sites_by_system.get(&sys_id).is_some_and(|sites| {
                    sites.iter().any(|s| {
                        s.dungeon_id > 0
                            && (anchor_pos - DVec3::from_array(s.position)).length() <= 150_000.0
                    })
                })
            });
            if in_deadspace {
                return Err(err(
                    "CannotDeployInDeadspace",
                    "Mobile Observatory cannot be deployed in deadspace",
                ));
            }
        }
        GROUP_MOBILE_SCAN_INHIBITOR => {
            if is_zarzakh_system(&ctx.sde, sys_id) || is_abyssal_or_void_system(&ctx.sde, sys_id) {
                return Err(err(
                    "RestrictionsInEffect",
                    "Mobile Scan Inhibitors cannot be deployed in Zarzakh or Abyssal space",
                ));
            }
            for gate in ctx.sde.stargates().values() {
                if gate.from_solar_system_id == sys_id
                    && (anchor_pos - gate.position).length() < SCAN_INHIBITOR_MIN_INFRA_DIST_M
                {
                    return Err(err(
                        "DeploymentTooCloseToGate",
                        "Mobile Scan Inhibitor cannot be deployed within 75 km of a stargate",
                    ));
                }
            }
            for station in ctx.sde.stations.values() {
                if station.solar_system_id == sys_id
                    && (anchor_pos - station.position).length() < SCAN_INHIBITOR_MIN_INFRA_DIST_M
                {
                    return Err(err(
                        "DeploymentTooCloseToStation",
                        "Mobile Scan Inhibitor cannot be deployed within 75 km of a station",
                    ));
                }
            }
            ctx.db.with_snapshot(|snap| {
                for st in snap.structures.values() {
                    if st.solar_system_id == sys_id && st.state != "Destroyed" {
                        if let Some(p) = snap.item_positions.get(&st.structure_id) {
                            if (anchor_pos - DVec3::from_array(*p)).length() < SCAN_INHIBITOR_MIN_INFRA_DIST_M {
                                return Err(err(
                                    "DeploymentTooCloseToStructure",
                                    "Mobile Scan Inhibitor cannot be deployed within 75 km of an Upwell structure",
                                ));
                            }
                        }
                    }
                }
                for it in snap.items.items_in_location(sys_id as i64) {
                    if it.item_id != item_id {
                        let grp = ctx.sde.types.get(&it.type_id).map(|t| t.group_id).unwrap_or(0);
                        if grp == GROUP_MOBILE_SCAN_INHIBITOR {
                            if let Some(p) = snap.item_positions.get(&it.item_id) {
                                if (anchor_pos - DVec3::from_array(*p)).length() < SCAN_INHIBITOR_MIN_SAME_DIST_M {
                                    return Err(err(
                                        "DeploymentTooCloseToSameType",
                                        "Mobile Scan Inhibitor cannot be deployed within 100 km of another Mobile Scan Inhibitor",
                                    ));
                                }
                            }
                        }
                    }
                }
                Ok(())
            })?;
        }
        GROUP_MOBILE_MICRO_JUMP_UNIT => {
            if is_abyssal_or_void_system(&ctx.sde, sys_id) {
                return Err(err(
                    "RestrictionsInEffect",
                    "Mobile Micro Jump Units cannot be deployed in Abyssal space",
                ));
            }
            ctx.db.with_snapshot(|snap| {
                for it in snap.items.items_in_location(sys_id as i64) {
                    if it.item_id != item_id {
                        let grp = ctx.sde.types.get(&it.type_id).map(|t| t.group_id).unwrap_or(0);
                        if grp == GROUP_MOBILE_MICRO_JUMP_UNIT {
                            if let Some(p) = snap.item_positions.get(&it.item_id) {
                                if (anchor_pos - DVec3::from_array(*p)).length() < MMJU_MIN_SAME_DIST_M {
                                    return Err(err(
                                        "DeploymentTooCloseToSameType",
                                        "Mobile Micro Jump Unit cannot be deployed within 6 km of another Mobile Micro Jump Unit",
                                    ));
                                }
                            }
                        }
                    }
                }
                Ok(())
            })?;
        }
        GROUP_MOBILE_SIPHON => {
            if is_zarzakh_system(&ctx.sde, sys_id)
                || is_pochven_system(&ctx.sde, sys_id)
                || is_abyssal_or_void_system(&ctx.sde, sys_id)
            {
                return Err(err(
                    "RestrictionsInEffect",
                    "Mobile Siphon Units cannot be deployed in Pochven, Zarzakh, or Abyssal space",
                ));
            }
            let max_sec = ctx
                .sde
                .types
                .get(&type_id)
                .and_then(|t| t.default_attributes.get(&1032).copied())
                .unwrap_or(0.4);
            if sec >= max_sec + 0.05 {
                return Err(err(
                    "CantAnchorInHighSec",
                    format!("Mobile Siphon Unit cannot be deployed in high-security system {sys_id} (sec {sec:.2})"),
                ));
            }
            let has_target = ctx.db.with_snapshot(|snap| {
                snap.items.items_in_location(sys_id as i64).any(|it| {
                    ctx.sde
                        .types
                        .get(&it.type_id)
                        .is_some_and(|t| is_siphon_target_pos_group(t.group_id))
                        && snap
                            .item_positions
                            .get(&it.item_id)
                            .is_some_and(|p| (anchor_pos - DVec3::from_array(*p)).length() <= SIPHON_MAX_GRID_DIST_M)
                })
            });
            if !has_target {
                return Err(err(
                    "NoSiphonTargetInRange",
                    "Mobile Siphon Unit must be anchored within 150 km of an operational Starbase silo or reactor",
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

/// Records cloak activation timestamp (`now_unix`) on `ship_id` for the 15-minute Cloak Stabilization window.
pub fn record_ship_cloak_activated(ctx: &ServerContext, ship_id: i64) {
    let now_unix = ctx.now_unix();
    write_deployable_state(ctx, |st| {
        st.cloak_activated_unix.insert(ship_id, now_unix);
    });
}

/// Clears cloak activation timestamp when `ship_id` decloaks.
pub fn clear_ship_cloak_activated(ctx: &ServerContext, ship_id: i64) {
    write_deployable_state(ctx, |st| {
        st.cloak_activated_unix.remove(&ship_id);
    });
}

/// Returns `(item_id, position)` for all active (post-spool, pre-expiry) Mobile Scan Inhibitors (`33589`) in `sys_id`.
pub fn active_scan_inhibitor_positions(ctx: &ServerContext, sys_id: u32) -> Vec<(i64, DVec3)> {
    let now_unix = ctx.now_unix();
    ctx.db.with_snapshot(|snap| {
        let st = read_deployable_state_snap(snap);
        st.deployables
            .values()
            .filter(|r| {
                r.solar_system_id == sys_id
                    && r.group_id == GROUP_MOBILE_SCAN_INHIBITOR
                    && !r.is_unanchored
                    && snap.items.contains_key(&r.item_id)
                    && now_unix < r.expires_at_unix
                    && (r.anchor_completed
                        || (r.anchor_start_unix > 0
                            && now_unix >= r.anchor_start_unix.saturating_add(r.anchor_duration_secs)))
            })
            .map(|r| {
                let pos = snap
                    .item_positions
                    .get(&r.item_id)
                    .copied()
                    .map(DVec3::from_array)
                    .unwrap_or_else(|| DVec3::from_array(r.position));
                (r.item_id, pos)
            })
            .collect()
    })
}

/// Returns `true` if `pos` lies within `30 km` of any active Mobile Scan Inhibitor in `inhibitors`.
pub fn is_pos_scan_inhibited(inhibitors: &[(i64, DVec3)], pos: DVec3) -> bool {
    inhibitors
        .iter()
        .any(|(_, ipos)| ipos.distance(pos) <= SCAN_INHIBITOR_RADIUS_M)
}

/// Handles `beyonce.CallComponentFromClient(unit_id, "microJumpDriver", "StartMicroJumpDriveForShip")`.
pub async fn handle_mmju_activate(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    ship_id: i64,
    sys_id: u32,
    unit_id: i64,
) -> Result<PyRep, BridgeRpcError> {
    sync_system_deployables(ctx, sys_id).await;
    let now_unix = ctx.now_unix();

    let (rec, unit_pos, unit_radius) = ctx.db.with_snapshot(|snap| {
        let st = read_deployable_state_snap(snap);
        let rec = st.deployables.get(&unit_id).cloned()?;
        let it = snap.items.get(&unit_id)?;
        if it.location_id != sys_id as i64 || rec.group_id != GROUP_MOBILE_MICRO_JUMP_UNIT {
            return None;
        }
        let pos = snap
            .item_positions
            .get(&unit_id)
            .copied()
            .map(DVec3::from_array)
            .unwrap_or_else(|| DVec3::from_array(rec.position));
        let radius = ctx.sde.types.get(&it.type_id).map(|t| t.radius).unwrap_or(150.0);
        Some((rec, pos, radius))
    }).ok_or_else(|| err("ItemNotFound", format!("Mobile Micro Jump Unit {unit_id} is not present in system {sys_id}")))?;

    let is_active = !rec.is_unanchored
        && now_unix < rec.expires_at_unix
        && (rec.anchor_completed
            || (rec.anchor_start_unix > 0
                && now_unix >= rec.anchor_start_unix.saturating_add(rec.anchor_duration_secs)));
    if !is_active {
        return Err(err(
            "DeployableAnchoring",
            "Mobile Micro Jump Unit has not yet completed its 60-second activation cycle",
        ));
    }

    let Some(handle) = ctx.systems.get_handle(sys_id) else {
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(sys_id),
            "ActivateMMJU",
            "Active ship is not spawned in space",
        ));
    };
    let (_, ship_ball) = handle
        .get_ball_snapshot(ship_id)
        .await
        .map_err(|e| err("DestinyCommandFailed", e))?
        .ok_or_else(|| BridgeRpcError::ship_not_in_space(ship_id, Some(char_id), Some(sys_id), "ActivateMMJU", "Active ship is not spawned in space"))?;

    crate::services::nav_warp_interdiction::enforce_ball_warp_reject_or_accept(
        Some(&handle),
        &ship_ball,
        eve_proto::WarpCommand::ActivateDeployable,
        "ActivateMMJU",
        true,
    )?;

    let surface_dist = ((ship_ball.position - unit_pos).length() - ship_ball.radius - unit_radius).max(0.0);
    if surface_dist > MMJU_ACTIVATION_RANGE_M {
        return Err(err(
            "OutOfRange",
            format!(
                "Ship is {surface_dist:.0} m from Mobile Micro Jump Unit (must be within {MMJU_ACTIVATION_RANGE_M:.0} m)"
            ),
        ));
    }

    let (ship_type_id, dyn_mass_add) = ctx.db.with_snapshot(|snap| {
        let tid = snap.items.get(&ship_id).map(|i| i.type_id).unwrap_or(ship_ball.type_id);
        let plate_add: f64 = snap
            .items
            .items_in_location(ship_id)
            .filter(|i| {
                matches!(i.flag as u16, 11..=34 | 92..=99 | 125..=132)
                    && snap.module_online_states.get(&i.item_id).copied().unwrap_or(true)
            })
            .filter_map(|i| {
                let t = ctx.sde.types.get(&i.type_id)?;
                let m_act = snap.module_active_states.contains(&i.item_id);
                let base = if t.group_id == 46 && !m_act { 0.0 } else { t.default_attributes.get(&796).copied().unwrap_or(0.0) };
                let active_add = if m_act { t.default_attributes.get(&67).copied().unwrap_or(0.0) } else { 0.0 };
                Some(base + active_add)
            })
            .sum();
        (tid, plate_add)
    });
    let base_hull_mass = ctx.sde.types.get(&ship_type_id).map(|t| t.mass).unwrap_or(ship_ball.mass);
    let eval_mass = ctx
        .get_or_rebuild_ship_fitting(char_id, ship_id)
        .ok()
        .map(|f| {
            f.evaluated_context(&ctx.sde)
                .ship
                .get_attribute(attr_ids::MASS, &ctx.sde)
                .max(ship_ball.mass)
                .max(base_hull_mass + dyn_mass_add)
        })
        .unwrap_or_else(|| ship_ball.mass.max(base_hull_mass + dyn_mass_add));
    if eval_mass >= MMJU_MAX_SHIP_MASS_KG {
        return Err(err(
            "ShipTooHeavy",
            format!(
                "Ship mass {eval_mass:.0} kg reaches or exceeds the 1,000,000,000 kg Mobile Micro Jump Unit limit"
            ),
        ));
    }

    let ship_cs = handle.get_combat_state(ship_id).await.ok().flatten();
    if ship_cs.as_ref().is_some_and(|cs| cs.is_cloaked) {
        return Err(err("ShipCloaked", "Cannot activate Mobile Micro Jump Unit while cloaked"));
    }
    let is_scrambled = handle.is_ball_scrambled(ship_id).await.unwrap_or(false)
        || ship_cs.is_some_and(|cs| cs.is_mwd_mjd_disabled);
    if is_scrambled {
        return Err(err(
            "WarpScrambled",
            "Cannot activate Mobile Micro Jump Unit while warp scrambled or propulsion-jammed",
        ));
    }
    crate::services::tactical_modules::check_ship_navigation_lock(ctx, ship_id, "jump")?;
    crate::services::space_navigation_advanced::check_immobilizing_module_active(ctx, ship_id, "jump")?;

    let dir = crate::services::mobile_deployables::mmju_jump_dir(&ship_ball);
    let dest_pos = ship_ball.position + dir * MMJU_JUMP_DISTANCE_M;
    crate::services::inventory_fitting::fitting_ship_forcefield::check_pos_forcefield_coverage(
        ctx,
        sys_id,
        char_id,
        ship_id,
        &[ship_ball.position, dest_pos],
    )
    .await?;
    let complete_at = now_unix.saturating_add(MMJU_SPOOL_SECS_U64);
    write_deployable_state(ctx, |st| {
        st.mmju_spools.insert(
            ship_id,
            MmjuSpoolEntry {
                ship_id,
                char_id,
                unit_id,
                solar_system_id: sys_id,
                started_unix: now_unix,
                complete_at_unix: complete_at,
                direction: dir.to_array(),
            },
        );
    });
    let _ = session;
    Ok(PyRep::keyval([
        ("unitID", PyRep::Integer(unit_id)),
        ("shipID", PyRep::Integer(ship_id)),
        ("spoolSeconds", PyRep::Real(MMJU_SPOOL_TIME_SECS)),
        ("completeAtUnix", PyRep::Integer(complete_at as i64)),
        ("jumpDistanceMeters", PyRep::Real(MMJU_JUMP_DISTANCE_M)),
    ]))
}

/// Processes pending Observatory pings, MMJU 12s spools, and Siphon cycles inside the solar system actor.
#[allow(unused_imports)]
pub(crate) use crate::system_actor::deployables_actor_ops::{apply_mobile_ext_in_snap, MobileExtDbOp};

/// Runs BEFORE the expiry sweep in `step_mobile_deployables_in_actor` so final boundary pings/cycles execute cleanly.
/// Standalone/test wrapper that executes collected post-unlock ops immediately (`assert_no_actor_locks_before_db_tx`).
#[allow(clippy::too_many_arguments)]
pub fn step_ext_deployables_in_actor(
    ballpark: &mut eve_destiny::Ballpark,
    active_module_cycles: Option<&mut Vec<crate::system_actor::ActiveModuleCycle>>,
    deactivation_hook: Option<&crate::system_actor::ModuleDeactivationHook>,
    sde: &SdeRegistry,
    db: &std::sync::Arc<eve_db::WorldRepository>,
    rng_opt: Option<&MechanicRng>,
    solar_system_id: u32,
    now_unix: u64,
) {
    let mut ops = PostUnlockOps::default();
    step_ext_deployables_in_actor_collecting(
        ballpark,
        active_module_cycles,
        sde,
        db,
        rng_opt,
        solar_system_id,
        now_unix,
        None,
        None,
        &mut ops,
    );
    execute_post_unlock_ops_for_standalone(
        Some(&**db),
        Some(db),
        Some(sde),
        ops,
        Some(ballpark),
        deactivation_hook,
    );
}

/// Flushes pending decloak notifications (`OnCloakModuleForceDeactivated`) and invalidates ship fittings.
pub fn flush_deployable_side_effects(ctx: &ServerContext) {
    let has_pending = ctx.db.with_snapshot(|snap| {
        !snap.deployable_state.pending_decloak_notifications.is_empty()
            || snap.owner_notes
                .values()
                .any(|n| n.note.contains("\"pending_decloak_notifications\":[{"))
    });
    if !has_pending {
        return;
    }
    let notices: Vec<PendingDecloakNotice> = write_deployable_state(ctx, |st| {
        std::mem::take(&mut st.pending_decloak_notifications)
    });
    for n in notices {
        ctx.invalidate_ship_fitting(n.ship_id);
        ctx.emit_typed(
            NotificationTarget::Character(n.char_id),
            crate::router::notify_registry::OnCloakModuleForceDeactivated {
                notify_msg: "CloakDeactivatedByObservatory".into(),
                notify_args: PyRep::Dict(vec![
                    (PyRep::String("shipID".into()), PyRep::Integer(n.ship_id)),
                    (PyRep::String("moduleID".into()), PyRep::Integer(n.module_id)),
                ]),
            },
        );
    }
}

/// Synchronous deployable step invoked during `ctx.advance_secs` before `cluster_tick` sweeps expired items.
pub fn step_system_deployables_sync(ctx: &ServerContext, solar_system_id: u32) {
    let now_unix = ctx.now_unix();
    let needs_work = ctx.db.with_snapshot(|snap| {
        if snap.deployable_state.deployables.is_empty()
            && !snap.owner_notes.values().any(|n| n.note.contains("\"deployables\""))
        {
            return false;
        }
        let st = read_deployable_state_snap(snap);
        let due_spool = st
            .mmju_spools
            .values()
            .any(|e| e.solar_system_id == solar_system_id && now_unix >= e.complete_at_unix);
        let due_obs_or_siphon = st.deployables.values().any(|r| {
            if r.solar_system_id != solar_system_id || r.is_unanchored {
                return false;
            }
            let t0 = r.anchor_start_unix.saturating_add(r.anchor_duration_secs);
            if now_unix < t0 {
                return false;
            }
            if r.group_id == GROUP_MOBILE_OBSERVATORY {
                let due = (((now_unix.min(r.expires_at_unix.saturating_sub(1)).saturating_sub(t0))
                    / OBSERVATORY_PING_INTERVAL_SECS) as u32
                    + 1)
                    .min(OBSERVATORY_TOTAL_PINGS);
                return due > st.observatory_pings_done.get(&r.item_id).copied().unwrap_or(0);
            }
            if r.group_id == GROUP_MOBILE_SIPHON && now_unix < r.expires_at_unix {
                let last_t = st.siphon_last_cycle_unix.get(&r.item_id).copied().unwrap_or(t0).max(t0);
                return now_unix.saturating_sub(last_t) >= SIPHON_CYCLE_SECS;
            }
            false
        });
        due_spool || due_obs_or_siphon
    });
    if !needs_work {
        return;
    }
    let blocked_due_ships: Vec<i64> = read_deployable_state(ctx)
        .mmju_spools
        .values()
        .filter(|e| {
            e.solar_system_id == solar_system_id
                && now_unix >= e.complete_at_unix
                && (crate::services::tactical_modules::check_ship_navigation_lock(ctx, e.ship_id, "jump").is_err()
                    || crate::services::space_navigation_advanced::check_immobilizing_module_active(ctx, e.ship_id, "jump").is_err())
        })
        .map(|e| e.ship_id)
        .collect();
    if !blocked_due_ships.is_empty() {
        write_deployable_state(ctx, |st| {
            for sid in blocked_due_ships {
                st.mmju_spools.remove(&sid);
            }
        });
    }
    if let Some(handle) = ctx.systems.get_handle(solar_system_id) {
        if let Err(err) = handle.step_ext_deployables_sync(
            std::sync::Arc::clone(&ctx.sde),
            std::sync::Arc::clone(&ctx.db),
            std::sync::Arc::clone(&ctx.mechanic_rng),
            now_unix,
        ) {
            tracing::warn!(
                solar_system_id,
                error = %err,
                "step_system_deployables_sync actor command failed"
            );
        }
    } else {
        ctx.db.with_mut_snapshot(|snap| {
            write_deployable_state_snap(snap, |st| {
                st.mmju_spools.retain(|_, e| {
                    !(e.solar_system_id == solar_system_id && now_unix >= e.complete_at_unix)
                });
            });
            apply_step_siphons_in_snap(snap, &ctx.sde, solar_system_id, None, now_unix);
        });
    }
    flush_deployable_side_effects(ctx);
}

/// Checks if `solar_system_id` has any due MMJU spools, Observatory pings, Siphon cycles, or expired deployables,
/// and if so steps the system deployable state and flushes notifications.
pub async fn sync_system_deployables(ctx: &ServerContext, solar_system_id: u32) {
    let now_unix = ctx.now_unix();
    let needs_actor_step = {
        let st = read_deployable_state(ctx);
        let due_spool = st
            .mmju_spools
            .values()
            .any(|e| e.solar_system_id == solar_system_id && now_unix >= e.complete_at_unix);
        let due_obs = st.deployables.values().any(|r| {
            if r.solar_system_id != solar_system_id || r.group_id != GROUP_MOBILE_OBSERVATORY || r.is_unanchored {
                return false;
            }
            let t0 = r.anchor_start_unix.saturating_add(r.anchor_duration_secs);
            if now_unix < t0 {
                return false;
            }
            let due = (((now_unix.min(r.expires_at_unix.saturating_sub(1)).saturating_sub(t0)) / OBSERVATORY_PING_INTERVAL_SECS)
                as u32
                + 1)
                .min(OBSERVATORY_TOTAL_PINGS);
            due > st.observatory_pings_done.get(&r.item_id).copied().unwrap_or(0)
        });
        let due_expiry = st
            .deployables
            .values()
            .any(|r| r.solar_system_id == solar_system_id && now_unix >= r.expires_at_unix);
        due_spool || due_obs || due_expiry
    };
    if needs_actor_step {
        if let Some(handle) = ctx.systems.get_handle(solar_system_id) {
            let _ = handle.step_manual(0.0).await;
        }
    }
    flush_deployable_side_effects(ctx);
}

#[cfg(test)] #[path = "mobile_deployables_ext_tests.rs"] mod mobile_deployables_ext_tests;
#[cfg(test)]
#[path = "mobile_deployables_ext_edges_tests.rs"]
mod mobile_deployables_ext_edges_tests;

#[cfg(test)]
mod location_classification_regression_tests {
    use super::*;

    fn real_v24_sde() -> eve_sde::SdeRegistry {
        if let Some(sde) = crate::with_default_sde_db_path(|def| {
            def.exists()
                .then(|| eve_sde::SdeRegistry::open(def).expect("open default V24 evomu_sde.sqlite"))
        }) {
            return sde;
        }
        let mut dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        for _ in 0..6 {
            let candidate = dir.join("data/evomu_sde.sqlite");
            if candidate.exists() {
                return eve_sde::SdeRegistry::open(&candidate).expect("open V24 evomu_sde.sqlite");
            }
            if !dir.pop() {
                break;
            }
        }
        panic!("data/evomu_sde.sqlite not found");
    }

    #[test]
    fn mobile_deployable_system_restrictions_preserve_exact_v24_classifications() {
        let sde = real_v24_sde();
        // Pochven (30_000_021), Zarzakh (30_100_000), Special UUA-F4 (30_000_420),
        // Wormhole (31_000_001), Abyssal (32_000_001), Void (34_000_001, 36_000_001).
        assert!(is_pochven_system(&sde, 30_000_021));
        assert!(!is_pochven_system(&sde, 30_100_000));

        assert!(is_zarzakh_system(&sde, 30_100_000));
        assert!(!is_zarzakh_system(&sde, 30_000_021));

        assert!(is_wormhole_system(&sde, 31_000_001));
        assert!(!is_wormhole_system(&sde, 32_000_001));
        assert!(!is_wormhole_system(&sde, 34_000_001));

        assert!(!is_abyssal_or_void_system(&sde, 30_000_021)); // Pochven
        assert!(!is_abyssal_or_void_system(&sde, 30_100_000)); // Zarzakh
        assert!(!is_abyssal_or_void_system(&sde, 30_000_420)); // Special UUA-F4
        assert!(!is_abyssal_or_void_system(&sde, 31_000_001)); // Wormhole
        assert!(is_abyssal_or_void_system(&sde, 32_000_001)); // Abyssal
        assert!(is_abyssal_or_void_system(&sde, 34_000_001)); // Void V-001
        assert!(is_abyssal_or_void_system(&sde, 36_000_001)); // Void GPMS-01
    }
}

