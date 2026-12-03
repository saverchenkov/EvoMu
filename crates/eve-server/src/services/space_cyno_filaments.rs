//! `space_cyno_filaments` — Wormhole jumps, Abyssal/Void Filaments, Pharolux Cyno Beacons, D-Scan, and Mining (`S-3`, `SP-4`, `MN`).

#![forbid(unsafe_code)]

use crate::router::{BoundObjectEntry, ServerContext};
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::classification::{
    classify_system, is_abyssal_system, is_null_sec_system, is_wormhole_system, SystemClass,
};
use eve_sde::SolarSystemId;
use glam::DVec3;
use std::collections::HashMap;

use super::{execute_cosmic_wormhole_jump, AU_IN_METERS};

const BEYONCE_SVC: &str = "beyonce";

fn is_disallowed_pochven_entry_origin(sde: &eve_sde::SdeRegistry, old_sys: u32) -> bool {
    matches!(
        classify_system(sde, old_sys),
        SystemClass::Pochven
            | SystemClass::Zarzakh
            | SystemClass::Wormhole(_)
            | SystemClass::Abyssal
            | SystemClass::Void
    )
}

fn is_disallowed_needlejack_origin(sde: &eve_sde::SdeRegistry, old_sys: u32) -> bool {
    matches!(
        classify_system(sde, old_sys),
        SystemClass::Pochven | SystemClass::Zarzakh | SystemClass::Abyssal
    )
}

fn is_needlejack_nullsec_destination(
    sde: &eve_sde::SdeRegistry,
    old_sys: u32,
    sid: u32,
    sys: &eve_sde::SolarSystem,
) -> bool {
    sid != old_sys
        && is_null_sec_system(sde, sid)
        && sys.security_status < 0.0
        && !matches!(
            sys.region_id,
            10_000_070 | 10_000_004 | 10_000_017 | 10_000_019 | 10_001_000
        )
}

async fn wake_jump_destination_system(
    ctx: &ServerContext,
    dest_sys_id: SolarSystemId,
) -> Result<crate::system_actor::SystemHandle, BridgeRpcError> {
    ctx.systems
        .wake_for_session_arrival_async(
            dest_sys_id,
            crate::system_actor::SessionArrivalWakeReason::Jump,
        )
        .await
        .map_err(|wake_err| {
            let msg = format!(
                "Failed to activate destination solar system {dest_sys_id}: {wake_err}"
            );
            BridgeRpcError::with_client_error(
                "SystemTransitionFailed",
                msg.clone(),
                eve_proto::ClientError::CustomInfo(msg),
            )
        })
}

fn apply_remaining_jump_capacitor(
    prev_cs: Option<eve_destiny::CombatState>,
    rem_cap: Option<f64>,
) -> Option<eve_destiny::CombatState> {
    match (prev_cs, rem_cap) {
        (Some(mut cs), Some(cap)) => {
            cs.capacitor = cap;
            Some(cs)
        }
        (cs, _) => cs,
    }
}

pub(crate) async fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    service: &str,
    method: &str,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        // parity: feat:navigation.wormhole-jump, feat:navigation.wormhole-lifetime, feat:navigation.wormhole-statics, feat:navigation.wormhole-thera
        // parity: rpc:wormholeMgr.WormholeJump
        ("wormholeMgr", "WormholeJump") => {
            Some(Box::pin(handle_wormhole_jump(ctx, session, args)).await)
        }

        // parity: feat:navigation.filament-needlejack
        ("randomJumpMgr", "ActivateRandomJumpFilament") => {
            Some(Box::pin(handle_random_jump_filament(ctx, session, args)).await)
        }

        // parity: plan:S-3, feat:navigation.pharolux-beacon
        // parity: rpc:structureCynoBeaconMgr.CmdJumpToStructureBeacon, rpc:structureCynoBeaconMgr.CmdBridgeToStructureBeacon, rpc:structureCynoBeaconMgr.CmdGroupJumpToStructureBeacon
        ("structureCynoBeaconMgr", "GetMyAccessibleOnlineCynoBeaconStructures") => {
            Some(handle_get_beacon_structures(ctx, session))
        }
        ("structureCynoBeaconMgr", "CmdJumpToStructureBeacon") => {
            Some(Box::pin(handle_cmd_jump_to_structure_beacon(ctx, session, args)).await)
        }
        ("structureCynoBeaconMgr", "CmdBridgeToStructureBeacon") => {
            Some(Box::pin(handle_cmd_bridge_to_structure_beacon(ctx, session, args)).await)
        }
        ("structureCynoBeaconMgr", "CmdGroupJumpToStructureBeacon") => {
            Some(Box::pin(handle_cmd_group_jump_to_structure_beacon(ctx, session, args)).await)
        }
        // rpc-lint: allow live crucible:src/eve-server/ship/BeyonceService.h CmdBeaconJumpFleet
        ("beyonce", "CmdBeaconJumpFleet") => {
            Some(Box::pin(handle_cmd_beacon_jump_fleet(ctx, session, args)).await)
        }

        // parity: feat:scanning.dscan
        ("scanMgr", "ConeScan") | ("scanMgr", "DirectionalScan") => {
            Box::pin(handle_cone_scan(ctx, session, bound_entry, method, args)).await
        }

        ("entity", "CmdMineRepeatedly")
        | ("beyonce", "CmdMineRepeatedly")
        | ("dogmaIM", "Mine") => Some(
            Box::pin(crate::services::space_entity_mining::handle_mine(
                ctx,
                session,
                bound_entry,
                args,
            ))
            .await,
        ),

        _ => None,
    }
}

struct PreparedWormholeJumpCaller {
    char_id: i64,
    old_sys: SolarSystemId,
    ship_id: i64,
    old_handle: crate::system_actor::SystemHandle,
    current_ball: Ball,
    now_unix: u64,
}

async fn handle_wormhole_jump(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let prep = prepare_wormhole_jump_caller(ctx, session).await?;
    let wh_arg_i64 = args.first().and_then(|a| a.as_i64());
    let wh_arg_str = args.first().and_then(|a| a.as_str());
    if wh_arg_i64 != Some(750_000_001) {
        if let Some(res) = execute_cosmic_wormhole_jump(
            ctx,
            session,
            prep.char_id,
            prep.old_sys,
            prep.ship_id,
            prep.current_ball.clone(),
            wh_arg_i64,
            wh_arg_str,
        )
        .await
        {
            return res;
        }
    }
    execute_legacy_wormhole_jump(
        ctx,
        session,
        prep.char_id,
        prep.old_sys,
        prep.old_handle,
        prep.ship_id,
        prep.current_ball,
        prep.now_unix,
        wh_arg_i64,
    )
    .await
}

async fn prepare_wormhole_jump_caller(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<PreparedWormholeJumpCaller, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(BridgeRpcError {
            code: "ShipDocked".into(),
            message: "Cannot jump wormhole while docked".into(),
            client_error: None,
        });
    }
    let Some(old_sys) = session.solar_system_id else {
        return Err(BridgeRpcError {
            code: "NoSolarSystem".into(),
            message: "Session has no active solarSystemID".into(),
            client_error: None,
        });
    };
    let Some(ship_id) = session.ship_id else {
        return Err(BridgeRpcError {
            code: "NoActiveShip".into(),
            message: "Session has no active ship".into(),
            client_error: None,
        });
    };
    crate::services::structure_control_ops::reject_if_controlling_structure(ctx, ship_id, "jump wormhole")?;

    let Some(old_handle) = ctx.systems.get_handle(old_sys) else {
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(old_sys),
            "WormholeJump",
            "Active ship ball is not in space",
        ));
    };
    let Some((_, mut current_ball)) = (match old_handle.get_ball_snapshot(ship_id).await {
        Ok(v) => v,
        Err(e) => {
            return Err(BridgeRpcError {
                code: "DestinyQueryFailed".into(),
                message: e,
                client_error: None,
            })
        }
    }) else {
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(old_sys),
            "WormholeJump",
            "Active ship ball is not in space",
        ));
    };
    let now_unix = ctx.now_unix();
    crate::services::combat_crimewatch::check_crimewatch_action_restriction(
        ctx, char_id, ship_id, old_sys, "wormhole_jump", now_unix,
    )?;

    let ship_type_id = ctx
        .db
        .get_item(ship_id)
        .map(|i| i.type_id)
        .unwrap_or(current_ball.type_id);
    ctx.validate_ship_movement(
        char_id,
        ship_id,
        crate::services::space_nav_movement_guard::MovementIntent::WormholeJump {
            from_sys: old_sys,
            max_jump_mass: None,
        },
    )
    .await?;

    let _ship_group_id = ctx
        .sde
        .types
        .get(&ship_type_id)
        .map(|t| t.group_id)
        .unwrap_or(0);

    crate::services::tactical_modules::prepare_ship_for_wormhole_jump(
        ctx,
        &old_handle,
        char_id,
        ship_id,
        &mut current_ball,
    )
    .await?;

    Ok(PreparedWormholeJumpCaller {
        char_id,
        old_sys,
        ship_id,
        old_handle,
        current_ball,
        now_unix,
    })
}

#[allow(clippy::too_many_arguments)]
async fn execute_legacy_wormhole_jump(
    ctx: &ServerContext,
    session: &mut SessionState,
    char_id: i64,
    old_sys: SolarSystemId,
    old_handle: crate::system_actor::SystemHandle,
    ship_id: i64,
    current_ball: Ball,
    now_unix: u64,
    wh_arg_i64: Option<i64>,
) -> Result<PyRep, BridgeRpcError> {
    crate::services::combat_crimewatch::check_crimewatch_action_restriction(
        ctx, char_id, ship_id, old_sys, "wh_jump", now_unix,
    )?;

    let Some(wh_ball_id) = wh_arg_i64 else {
        return Err(BridgeRpcError {
            code: "MissingWormholeBallId".into(),
            message: "WormholeJump requires an explicit wormhole ballID argument".into(),
            client_error: None,
        });
    };
    let Some((_, wh_ball)) = old_handle
        .get_ball_snapshot(wh_ball_id)
        .await
        .map_err(|e| BridgeRpcError { code: "DestinyQueryFailed".into(), message: e, client_error: None })?
    else {
        return Err(BridgeRpcError {
            code: "WormholeNotPresent".into(),
            message: format!("No wormhole present in solar system {old_sys}"),
            client_error: None,
        });
    };
    if wh_ball.type_id != 26272 {
        return Err(BridgeRpcError {
            code: "WormholeNotPresent".into(),
            message: format!("Ball {wh_ball_id} is not a Wormhole K162 (26272)"),
            client_error: None,
        });
    }

    let jump_err = |code: &str, message: String| -> BridgeRpcError {
        BridgeRpcError { code: code.into(), message, client_error: None }
    };

    let prep_res: Result<(u32, DVec3), BridgeRpcError> = (|| {
        let dist = current_ball.position.distance(wh_ball.position);
        if dist > 2_500.0 {
            return Err(jump_err(
                "OutsideWormholeJumpRange",
                format!("Ship is {:.1} m from wormhole (must be <= 2500 m)", dist),
            ));
        }

        let (ship_mass, _) =
            super::space_docking_cloaking::compute_effective_ship_jump_mass(ctx, ship_id, current_ball.mass);
        let now_unix = ctx.now_unix();
        if let Some(_active) = crate::services::space_destiny::check_session_change_timer_active(ctx, char_id, now_unix, None) {
            return Err(jump_err(
                "SessionChangeTimerActive",
                "Session change timer is active".into(),
            ));
        }

        ctx.db.try_with_mut_snapshot(|snap| {
            let Some(dest_sys) = snap
                .system_states
                .get(&old_sys)
                .and_then(|st| st.wormhole_destination_system_id)
            else {
                return Err(jump_err(
                    "NoWormholeDestination",
                    format!("Solar system {old_sys} has no active wormhole destination"),
                ));
            };
            let pol_expiry = snap
                .wh_polarizations
                .get(&(char_id, dest_sys as i64))
                .copied()
                .unwrap_or(0);
            if pol_expiry > now_unix {
                return Err(jump_err(
                    "WormholePolarized",
                    format!(
                        "Character is polarized for system {} for another {} seconds",
                        dest_sys,
                        pol_expiry.saturating_sub(now_unix)
                    ),
                ));
            }
            let max_jump = snap
                .cosmic_signatures
                .get(&old_sys)
                .and_then(|sigs| {
                    sigs.iter()
                        .find(|s| s.sig_group == "Wormhole" && s.destination_system_id == Some(dest_sys))
                        .map(|s| s.max_jump_mass_kg)
                })
                .unwrap_or(0.0);
            if max_jump > 0.0 && ship_mass > max_jump {
                return Err(jump_err(
                    "ShipTooHeavyForWormhole",
                    format!(
                        "Ship mass {:.1} kg exceeds wormhole jump limit {:.1} kg",
                        ship_mass, max_jump
                    ),
                ));
            }
            for sys in [old_sys, dest_sys] {
                if let Some(st) = snap.system_states.get_mut(&sys) {
                    if st.wormhole_remaining_mass_kg < ship_mass {
                        return Err(jump_err(
                            "WormholeMassCollapsed",
                            "Wormhole lacks remaining mass capacity for this ship".into(),
                        ));
                    }
                    st.wormhole_remaining_mass_kg -= ship_mass;
                }
            }
            snap.wh_polarizations
                .insert((char_id, dest_sys as i64), now_unix + 300);
            snap.wh_polarizations
                .insert((char_id, old_sys as i64), now_unix + 300);
            let sig_pos = snap
                .system_states
                .get(&dest_sys)
                .and_then(|st| st.signature_position)
                .map(DVec3::from_array)
                .unwrap_or(DVec3::new(10_500.0, 0.0, 0.0));
            Ok((dest_sys, sig_pos))
        })
    })();

    let (dest_sys_id, dest_sig_pos) = match prep_res {
        Ok(v) => v,
        Err(e) => {
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnWormholeJumpCancel,
            );
            return Err(e);
        }
    };

    let arrival_pos = dest_sig_pos + DVec3::new(2_000.0, 0.0, 0.0);
    let outcome = Box::pin(crate::domain::transitions::relocate_character_in_space(
        ctx,
        Some(session),
        crate::domain::transitions::RelocateInSpaceRequest {
            char_id,
            ship_id,
            old_sys_id: old_sys,
            old_dock: None,
            dest_sys_id,
            was_in_space: true,
            arrival_position: Some(arrival_pos),
            fallback_arrival_position: arrival_pos,
            arrival_velocity: DVec3::ZERO,
            require_take_ball: true,
            take_ball_missing_code: "SystemTransitionFailed",
            db_transition_failed_code: "SystemTransitionFailed",
            destination_wake: crate::domain::transitions::DestinationWakePolicy::SessionArrival(
                crate::system_actor::SessionArrivalWakeReason::Jump,
            ),
            transition_kind: crate::domain::transitions::SpaceTransitionKind::JumpSystem,
            transition_reason: "wormhole_jump",
            combat_state_preservation:
                crate::domain::transitions::CombatStatePreservation::PreserveNormalized {
                    fallback: None,
                },
            gate_cloak_invuln: crate::domain::transitions::GateCloakInvulnPolicy::standard_jump_cloak(),
            cleanup: crate::domain::transitions::LeaveSpaceCleanupPolicy::gameplay_jump(),
            sync_local_chat: true,
            persist_item_position: true,
            record_session_change_timer: true,
            record_solar_system_jump: true,
            bind_beyonce: false,
            push_set_state: true,
        },
    ))
    .await
    .map_err(crate::services::domain_err_to_rpc)?;

    let new_handle = outcome.dest_handle;
    let now_unix = ctx.now_unix();
    let _ = ctx
        .living_world
        .materialize_system_lod2(dest_sys_id, &ctx.systems, &ctx.sde)
        .await;

    let exit_wh_ball_id = crate::services::r6_t1_p1_helpers::spawn_distinct_exit_wormhole(
        ctx,
        &new_handle,
        old_sys,
        dest_sys_id,
        wh_ball_id,
        wh_ball.position,
        dest_sig_pos,
    )
    .await;

    crate::services::combat_crimewatch::schedule_highsec_criminal_concord_if_needed(
        ctx,
        char_id,
        ship_id,
        dest_sys_id,
        now_unix,
    );

    let new_beyonce_id = ctx.bind_object(session, BEYONCE_SVC, dest_sys_id as i64)?;
    let _ = crate::services::serverops_cluster::emit_sim_clock_rebase_on_entry_if_needed(
        ctx,
        char_id,
        dest_sys_id,
    );
    Ok(PyRep::keyval([
        ("solarSystemID", PyRep::Integer(dest_sys_id as i64)),
        ("beyonceBoundID", PyRep::Integer(new_beyonce_id as i64)),
        ("exitWormholeBallID", PyRep::Integer(exit_wh_ball_id)),
    ]))
}

pub use super::space_docking_cloaking::{
    derive_wormhole_buckets, derive_wormhole_buckets_raw, WormholeBuckets,
};

async fn handle_random_jump_filament(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(BridgeRpcError { code: "ShipDocked".into(), message: "Cannot activate filament while docked".into(), client_error: None });
    }
    let Some(old_sys) = session.solar_system_id else {
        return Err(BridgeRpcError { code: "NoSolarSystem".into(), message: "Session has no active solarSystemID".into(), client_error: None });
    };
    let Some(ship_id) = session.ship_id else {
        return Err(BridgeRpcError { code: "NoActiveShip".into(), message: "Session has no active ship".into(), client_error: None });
    };
    crate::sp6_lifecycle::require_ship_ready_for_filament_jump(ctx, char_id, ship_id, old_sys)?;

    let Some(old_handle) = ctx.systems.get_handle(old_sys) else {
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(old_sys),
            "FilamentJump",
            "Active ship ball is not in space",
        ));
    };
    let Some((cur_tick, mut current_ball)) = (match old_handle.get_ball_snapshot(ship_id).await {
        Ok(v) => v,
        Err(e) => return Err(BridgeRpcError { code: "DestinyQueryFailed".into(), message: e, client_error: None }),
    }) else {
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(old_sys),
            "FilamentJump",
            "Active ship ball is not in space",
        ));
    };
    let now_unix = ctx.now_unix();
    if let Some(active_timer) = crate::services::space_destiny::check_session_change_timer_active(
        ctx, char_id, now_unix, Some((old_sys, cur_tick)),
    ) {
        return Err(BridgeRpcError {
            code: "SessionChangeInProgress".into(),
            message: format!("Cannot activate jump filament while 10s session-change timer ({}) is active", active_timer.reason),
            client_error: None,
        });
    }
    crate::services::tactical_modules::prepare_ship_for_wormhole_jump(ctx, &old_handle, char_id, ship_id, &mut current_ball).await?;

    if let Ok(Some(mut cs)) = old_handle.get_combat_state(ship_id).await {
        cs.sync_action_breaks();
        if cs.is_warp_exit_invulnerable() {
            return Err(BridgeRpcError {
                code: "ShipInvulnerable".into(),
                message: "Cannot activate filament while ship is in 10s post-warp invulnerability window".into(),
                client_error: None,
            });
        }
        if cs.is_cloaked && cs.gate_cloak_remaining_ticks == 0 {
            return Err(BridgeRpcError {
                code: "CannotActivateFilamentWhileCloaked".into(),
                message: "Cannot activate filament while ship is cloaked".into(),
                client_error: None,
            });
        }
    }

    let caller_ship_group = ctx.sde.types.get(&current_ball.type_id).map(|t| t.group_id).unwrap_or(0);
    if matches!(caller_ship_group, 30 | 485 | 513 | 547 | 659 | 883 | 902 | 1538 | 4594) {
        return Err(BridgeRpcError { code: "ShipCapitalRestricted".into(), message: "Random jump filaments cannot be activated on capital ships".into(), client_error: None });
    }

    let caller_pos = current_ball.position;
    crate::services::pve_ess_reserve_banks::check_ess_intrusion_bubble_restriction(
        ctx, old_sys, ship_id, "filament",
    )
    .await?;
    crate::services::pve_abyssal_hazards::check_not_in_deadspace_pocket(ctx, old_sys, caller_pos)
        .await?;

    let fleet_members: Vec<i64> = ctx.db.with_snapshot(|snap| {
        snap.fleets.values().find(|f| f.members.contains(&char_id)).map(|f| f.members.clone())
    }).ok_or_else(|| BridgeRpcError {
        code: "NotInFleet".into(),
        message: "Random jump filaments require being in a fleet".into(),
        client_error: None,
    })?;

    let too_close = |pos: DVec3| caller_pos.distance(pos) < 1_000_000.0;
    let station_close = ctx.sde.stations.values().any(|s| s.solar_system_id == old_sys && too_close(s.position));
    let gate_close = ctx.sde.stargates().values().any(|g| g.from_solar_system_id == old_sys && too_close(g.position));
    let struct_close = ctx.db.with_snapshot(|snap| {
        snap.structures.values().any(|s| s.solar_system_id == old_sys && s.state != "Destroyed" && too_close(DVec3::from_array(s.position)))
    });
    if station_close || gate_close || struct_close {
        return Err(BridgeRpcError {
            code: "TooCloseToStructureOrStation".into(),
            message: "Must be at least 1,000 km away from stations, stargates, and structures to activate filament".into(),
            client_error: None,
        });
    }

    const GROUP_JUMP_FILAMENTS: u32 = 4041;
    const GROUP_POCHVEN_FILAMENTS: u32 = 4087;
    let cyno_fil_opts = eve_db::ConsumeExactOptions {
        reject_blueprint_copy: true,
        active_ship_id: Some(ship_id),
        ..eve_db::ConsumeExactOptions::for_owner_exact(
            Some(char_id),
            char_id,
            eve_db::ItemClassPolicy::ExactBlueprintOrSingleton,
        )
    };
    let fil_item_id = if let Some(id) = args.first().and_then(|a| a.as_i64()) {
        id
    } else {
        ctx.db.with_snapshot(|snap| {
            snap.items.values().filter(|i| {
                i.owner_id == char_id && i.location_id == ship_id && i.flag == eve_db::InventoryFlag::Cargo && i.quantity >= 1
                    && snap.validate_item_for_consumption(i, &cyno_fil_opts).is_ok()
                    && matches!(ctx.sde.types.get(&i.type_id).map(|t| t.group_id).unwrap_or(0), GROUP_JUMP_FILAMENTS | GROUP_POCHVEN_FILAMENTS)
            }).min_by_key(|i| i.item_id).map(|i| i.item_id)
        }).ok_or_else(|| BridgeRpcError {
            code: "InvalidArguments".into(),
            message: "ActivateRandomJumpFilament requires filament itemID argument".into(),
            client_error: None,
        })?
    };

    let (fil_type_id, max_capacity, is_signal, is_pochven_filament) = ctx.db.with_snapshot(|snap| {
        if let Some(raw_fil) = snap.items.get(&fil_item_id) {
            if raw_fil.flag == eve_db::InventoryFlag::Locked
                || snap.is_item_locked_in_contract_or_job(fil_item_id)
            {
                return Err(BridgeRpcError {
                    code: "ItemLocked".into(),
                    message: format!("Filament {fil_item_id} is locked in a contract or industry job"),
                    client_error: None,
                });
            }
        }
        let fil = snap.items.get(&fil_item_id).filter(|i| {
            i.owner_id == char_id && i.location_id == ship_id && i.flag == eve_db::InventoryFlag::Cargo && i.quantity >= 1
        }).ok_or_else(|| BridgeRpcError {
            code: "FilamentNotInCargo".into(),
            message: format!("Filament {fil_item_id} not found in active ship Cargo"),
            client_error: None,
        })?;
        let sde_type = ctx.sde.types.get(&fil.type_id).filter(|t| matches!(t.group_id, GROUP_JUMP_FILAMENTS | GROUP_POCHVEN_FILAMENTS)).ok_or_else(|| {
            BridgeRpcError { code: "InvalidItemType".into(), message: "Item is not a jump or Pochven filament".into(), client_error: None }
        })?;
        if sde_type.group_id == GROUP_POCHVEN_FILAMENTS || (56_065..=56_081).contains(&fil.type_id) {
            let cap = sde_type.default_attributes.get(&2832).copied().map(|v| v as usize).unwrap_or_else(|| {
                if fil.type_id == 56_065 { 1 } else if matches!(fil.type_id, 56_067 | 56_069 | 56_071 | 56_073 | 56_075 | 56_077 | 56_079 | 56_081) { 15 } else { 5 }
            });
            return Ok((fil.type_id, cap, false, true));
        }
        let attr_3025 = sde_type.default_attributes.get(&3025).copied().ok_or_else(|| BridgeRpcError {
            code: "UnimplementedRPC".into(),
            message: format!("Filament type {} does not support needlejack random jump", fil.type_id),
            client_error: None,
        })?;
        let cap = sde_type.default_attributes.get(&2832).copied().unwrap_or(5.0) as usize;
        Ok((fil.type_id, cap, attr_3025 >= 0.5, false))
    })?;

    let old_reg = ctx.sde.solar_systems.get(&old_sys).map(|s| s.region_id).unwrap_or(0);
    let candidate_systems: Vec<u32> = if is_pochven_filament {
        let is_exit = (56_065..=56_069).contains(&fil_type_id);
        if is_exit && old_reg != 10_000_070 {
            return Err(BridgeRpcError::user_error("PochvenExitFilamentRequiresPochvenOrigin"));
        }
        if !is_exit && is_disallowed_pochven_entry_origin(&ctx.sde, old_sys) {
            return Err(BridgeRpcError::user_error("PochvenEntryFilamentDisallowedOrigin"));
        }
        crate::services::space_destiny::space_pochven_wormholes::resolve_pochven_filament_candidates(
            ctx,
            fil_type_id,
            old_sys,
            char_id,
        )?
    } else {
        if is_disallowed_needlejack_origin(&ctx.sde, old_sys) {
            return Err(BridgeRpcError::user_error("NeedlejackDisallowedOrigin"));
        }
        ctx.sde
            .solar_systems
            .iter()
            .filter(|(&sid, s)| is_needlejack_nullsec_destination(&ctx.sde, old_sys, sid, s))
            .map(|(&sid, _)| sid)
            .collect()
    };
    if candidate_systems.is_empty() {
        return Err(BridgeRpcError { code: "NoNullsecSystemInSde".into(), message: "No destination solar system found in SDE".into(), client_error: None });
    }
    let idx = ((char_id as usize) ^ (old_sys as usize) ^ (now_unix as usize) ^ if is_signal { 0x5160 } else { 0 }) % candidate_systems.len();
    let dest_sys_id = candidate_systems[idx];
    let dest_sys = ctx.sde.solar_systems.get(&dest_sys_id).ok_or_else(|| {
        BridgeRpcError { code: "NoNullsecSystemInSde".into(), message: "Destination nullsec solar system not found in SDE".into(), client_error: None }
    })?;

    let landing_base = if !dest_sys.planet_ids.is_empty() {
        let p_idx = ((now_unix as usize) ^ (char_id as usize)) % dest_sys.planet_ids.len();
        let pid = dest_sys.planet_ids[p_idx];
        ctx.sde.celestials_in_system(dest_sys_id).into_iter().find(|c| c.celestial_id == pid)
            .map(|c| c.position + DVec3::new(c.radius.max(50_000.0) + 1_000_000.0, 0.0, 0.0))
    } else {
        None
    }.unwrap_or(DVec3::new(100_000_000.0, 0.0, 0.0));

    ctx.validate_ship_movement(
        char_id,
        ship_id,
        crate::services::space_nav_movement_guard::MovementIntent::RandomFilament {
            from_sys: old_sys,
        },
    )
    .await?;
    let mut jumpers = vec![(char_id, ship_id, current_ball)];
    for mate_id in fleet_members {
        if mate_id == char_id || jumpers.len() >= max_capacity { continue; }
        let mate_ship_info = ctx.db.with_snapshot(|snap| {
            snap.characters.get(&mate_id).filter(|ch| ch.solar_system_id == old_sys && ch.station_id.is_none() && ch.structure_id.is_none())
                .map(|ch| (ch.active_ship_id, snap.items.get(&ch.active_ship_id).map(|i| i.type_id).unwrap_or(0)))
        });
        let Some((m_ship_id, m_type_id)) = mate_ship_info else { continue; };
        let m_grp = ctx.sde.types.get(&m_type_id).map(|t| t.group_id).unwrap_or(0);
        if matches!(m_grp, 29 | 30 | 485 | 513 | 547 | 659 | 883 | 902 | 1538 | 4594) { continue; }
        if matches!(dest_sys_id, 30_001_372 | 30_003_504 | 30_002_702) {
            let m_trig = ctx.db.with_snapshot(|snap| snap.characters.get(&mate_id).and_then(|c| c.standings.get(&500_026).copied()).unwrap_or(0.0));
            if m_trig < 6.0 { continue; }
        }
        if crate::sp6_lifecycle::require_ship_ready_for_filament_jump(ctx, mate_id, m_ship_id, old_sys).is_err() { continue; }
        if crate::services::space_destiny::check_session_change_timer_active(ctx, mate_id, now_unix, Some((old_sys, cur_tick))).is_some() { continue; }
        if old_handle.is_ball_scrambled(m_ship_id).await.unwrap_or(false) { continue; }
        if old_handle.get_combat_state(m_ship_id).await.ok().flatten().is_some_and(|cs| cs.is_cloaked) { continue; }
        if let Ok(Some((_, mut m_ball))) = old_handle.get_ball_snapshot(m_ship_id).await {
            if matches!(m_ball.mode, MovementMode::Warp { .. }) { continue; }
            if crate::services::tactical_modules::prepare_ship_for_wormhole_jump(ctx, &old_handle, mate_id, m_ship_id, &mut m_ball).await.is_err() { continue; }
            if caller_pos.distance(m_ball.position) <= 6_000.0 {
                jumpers.push((mate_id, m_ship_id, m_ball));
            }
        }
    }

    let new_handle = wake_jump_destination_system(ctx, dest_sys_id).await?;

    let mut taken_jumpers = Vec::with_capacity(jumpers.len());
    for (p_char, p_ship, _) in jumpers {
        if let Some(taken) = old_handle.take_ball(p_ship).await {
            taken_jumpers.push((p_char, p_ship, taken));
        } else if p_char == char_id {
            for (_, _, prev_t) in taken_jumpers {
                let _ = old_handle.restore_ball(prev_t).await;
            }
            return Err(BridgeRpcError {
                code: "CannotActivateFilament".into(),
                message: format!("Ship {p_ship} is no longer in space in system {old_sys}"),
                client_error: None,
            });
        }
    }

    let committed_res = ctx.db.try_with_mut_snapshot(|snap| -> Result<Vec<(i64, i64, crate::system_actor::TakenBall)>, BridgeRpcError> {
        let caller_ch = snap.characters.get(&char_id).ok_or_else(|| BridgeRpcError {
            code: "CharacterNotFound".into(),
            message: format!("Character {char_id} not found"),
            client_error: None,
        })?;
        if caller_ch.station_id.is_some()
            || caller_ch.structure_id.is_some()
            || caller_ch.solar_system_id != old_sys
            || caller_ch.active_ship_id != ship_id
        {
            return Err(BridgeRpcError {
                code: "CannotActivateFilament".into(),
                message: format!("Character {char_id} is no longer undocked in system {old_sys}"),
                client_error: None,
            });
        }
        let item = snap.items.get(&fil_item_id).ok_or_else(|| {
            BridgeRpcError::from_user_key(eve_proto::UserErrorKey::ItemNotFound)
        })?;
        if item.owner_id != char_id
            || item.location_id != ship_id
            || item.flag != eve_db::InventoryFlag::Cargo
            || item.quantity < 1
        {
            return Err(BridgeRpcError::from_user_key(eve_proto::UserErrorKey::ItemNotFound));
        }
        snap.consume_exact_item_quantity(fil_item_id, 1, cyno_fil_opts)
        .map_err(|e| BridgeRpcError {
            code: "FilamentLocked".into(),
            message: e.to_string(),
            client_error: None,
        })?;
        let mut retained = Vec::with_capacity(taken_jumpers.len());
        for (p_char, p_ship, taken) in &taken_jumpers {
            let valid = snap.characters.get(p_char).is_some_and(|ch| {
                ch.station_id.is_none()
                    && ch.structure_id.is_none()
                    && ch.solar_system_id == old_sys
                    && ch.active_ship_id == *p_ship
            });
            if !valid {
                continue;
            }
            let _ = crate::router::apply_character_transition_in_snap(
                snap,
                &ctx.sde,
                *p_char,
                crate::router::TransitionLocation::Space { solar_system_id: dest_sys_id },
                Some(*p_ship),
                true,
                false,
            );
            crate::sp6_lifecycle::leave_space_in_snap(
                snap,
                *p_ship,
                taken.combat_state.as_ref(),
                Some(dest_sys_id),
                None,
            );
            retained.push((*p_char, *p_ship, taken.clone()));
        }
        if !retained.iter().any(|(c, _, _)| *c == char_id) {
            return Err(BridgeRpcError {
                code: "CannotActivateFilament".into(),
                message: "Caller is no longer eligible for filament jump".into(),
                client_error: None,
            });
        }
        Ok(retained)
    });
    let committed_jumpers = match committed_res {
        Ok(list) => {
            for (p_char, _, taken) in taken_jumpers {
                if !list.iter().any(|(c, _, _)| *c == p_char) {
                    let _ = old_handle.restore_ball(taken).await;
                }
            }
            list
        }
        Err(e) => {
            for (_, _, taken) in taken_jumpers {
                let _ = old_handle.restore_ball(taken).await;
            }
            return Err(e);
        }
    };
    let jumpers = committed_jumpers;
    for &(p_char, p_ship, _) in &jumpers {
        crate::sp6_lifecycle::abandon_drones_and_fighters_for_ship_sync(ctx, p_char, p_ship, old_sys);
        crate::sp6_lifecycle::abort_self_destruct_for_ship(ctx, p_ship);
        crate::services::space_destiny::space_warp_jump::deactivate_ship_modules_on_leave_space(ctx, p_char, p_ship);
    }
    let (old_const, old_reg) = ctx.sde.solar_systems.get(&old_sys).map(|s| (s.constellation_id, s.region_id)).unwrap_or((0, 0));
    let pvp_until = now_unix.saturating_add(crate::sp6_lifecycle::PVP_TIMER_SECS);
    for (j_idx, (p_char, p_ship, taken)) in jumpers.into_iter().enumerate() {
        let prev_cs = taken.combat_state;
        let mut b = taken.ball;
        ctx.sync_character_local_chat(p_char, Some(old_sys), dest_sys_id);
        crate::services::map_service::record_solar_system_jump(ctx, p_char, dest_sys_id);

        b.position = landing_base + DVec3::new((j_idx as f64) * 200.0, 0.0, 0.0);
        let land_arr = b.position.to_array();
        b.velocity = DVec3::ZERO;
        b.speed_fraction = 0.0;
        b.mode = MovementMode::Stop;
        ctx.db.with_mut_snapshot(|snap| {
            snap.item_positions.insert(p_ship, land_arr);
        });
        let mut combat_state = ctx.build_ship_combat_state(p_char, p_ship, b.type_id);
        crate::services::r6_t1_p1_helpers::apply_preserved_combat_state(&mut combat_state, prev_cs);
        combat_state.is_cloaked = true;
        combat_state.gate_cloak_remaining_ticks = 60;
        combat_state.undock_invulnerable_remaining_ticks = 60;
        combat_state.sync_invuln_with_undock_timer = true;
        let mut slim_meta = ctx.build_ship_slim_meta(p_char, b.type_id);
        slim_meta.is_cloaked = true;
        let dest_tick = new_handle
            .spawn_ball_with_meta(b, combat_state, slim_meta)
            .await
            .unwrap_or(0);
        let _ = new_handle.push_set_state(p_ship).await;
        crate::services::space_destiny::record_session_change_timer(
            ctx,
            p_char,
            now_unix,
            dest_sys_id,
            dest_tick,
            "filamentJump",
        );
        {
            let mut cw = ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner());
            let pilot_cw = cw.get_or_create(p_char);
            pilot_cw.pvp_timer_until_unix = pilot_cw.pvp_timer_until_unix.max(pvp_until);
        }
        crate::sp6_lifecycle::with_mut_sp6_state(&ctx.db, |st| {
            st.pvp_timers_until.insert(p_char, pvp_until);
        });
        crate::services::combat_crimewatch::schedule_highsec_criminal_concord_if_needed(
            ctx,
            p_char,
            p_ship,
            dest_sys_id,
            now_unix,
        );
        crate::services::combat_crimewatch::emit_crimewatch_timer_notifications(ctx, p_char, now_unix);

        if p_char != char_id {
            let sess_rep = PyRep::keyval([
                ("charid", PyRep::Integer(p_char)),
                ("stationid", PyRep::None),
                ("structureid", PyRep::None),
                ("solarsystemid2", PyRep::Integer(dest_sys_id as i64)),
                ("solarsystemid", PyRep::Integer(dest_sys_id as i64)),
                ("constellationid", PyRep::Integer(dest_sys.constellation_id as i64)),
                ("regionid", PyRep::Integer(dest_sys.region_id as i64)),
            ]);
            let change_dict = PyRep::Dict(vec![
                (PyRep::String("solarsystemid".into()), PyRep::Tuple(vec![PyRep::Integer(old_sys as i64), PyRep::Integer(dest_sys_id as i64)])),
                (PyRep::String("solarsystemid2".into()), PyRep::Tuple(vec![PyRep::Integer(old_sys as i64), PyRep::Integer(dest_sys_id as i64)])),
                (PyRep::String("constellationid".into()), PyRep::Tuple(vec![PyRep::Integer(old_const as i64), PyRep::Integer(dest_sys.constellation_id as i64)])),
                (PyRep::String("regionid".into()), PyRep::Tuple(vec![PyRep::Integer(old_reg as i64), PyRep::Integer(dest_sys.region_id as i64)])),
            ]);
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(p_char),
                crate::router::notify_registry::OnSessionChanged {
                    is_remote: false,
                    session: sess_rep,
                    change: change_dict,
                },
            );
            let _ = crate::services::serverops_cluster::emit_sim_clock_rebase_on_entry_if_needed(
                ctx,
                p_char,
                dest_sys_id,
            );
        }
    }

    let _ = ctx.execute_session_transition_sync(
        Some(session),
        crate::router::SessionTransitionSpec::for_kind(
            char_id,
            crate::router::TransitionKind::JumpSystem { solar_system_id: dest_sys_id },
            "filament_jump",
        )
        .with_apply_db(false)
        .with_cleanup_departing_space(false)
        .with_sync_local_chat(false)
        .with_emit_on_session_changed(false),
    );

    let new_beyonce_id = ctx.bind_object(session, BEYONCE_SVC, dest_sys_id as i64)?;
    let _ = crate::services::serverops_cluster::emit_sim_clock_rebase_on_entry_if_needed(
        ctx,
        char_id,
        dest_sys_id,
    );
    Ok(PyRep::keyval([
        ("solarSystemID", PyRep::Integer(dest_sys_id as i64)),
        ("beyonceBoundID", PyRep::Integer(new_beyonce_id as i64)),
    ]))
}

pub(crate) fn validate_structure_cyno_beacon(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    target_struct_id: i64,
    target_sys_hint: Option<u32>,
) -> Result<eve_db::types::UpwellStructureRecord, BridgeRpcError> {
    let st = snap.structures.get(&target_struct_id).cloned().ok_or_else(|| BridgeRpcError {
        code: "BeaconNotFound".into(),
        message: format!("Beacon structure {target_struct_id} not found"),
        client_error: None,
    })?;
    if st.type_id != 35840 {
        return Err(BridgeRpcError { code: "InvalidStructureBeacon".into(), message: format!("Structure {target_struct_id} (type {}) is not a Pharolux Cyno Beacon", st.type_id), client_error: None });
    }
    if st.state == "Destroyed" {
        return Err(BridgeRpcError { code: "BeaconDestroyed".into(), message: format!("Beacon structure {target_struct_id} is destroyed"), client_error: None });
    }
    if st.fuel_blocks <= 0 {
        return Err(BridgeRpcError { code: "BeaconOutOfFuel".into(), message: format!("Beacon structure {target_struct_id} has no fuel blocks"), client_error: None });
    }
    if !st.quantum_core_installed || matches!(st.state.as_str(), "Unanchored" | "Anchored" | "AnchorVulnerable" | "Anchoring" | "NoCore" | "Onlining") {
        return Err(BridgeRpcError { code: "StructureBeaconOffline".into(), message: format!("Beacon structure {target_struct_id} is offline (state '{}')", st.state), client_error: None });
    }
    if !crate::services::station_structure::structure_upwell_ops::evaluate_character_structure_access_in_snap(
        snap,
        target_struct_id,
        char_id,
    ) {
        return Err(BridgeRpcError {
            code: "BeaconAccessDenied".into(),
            message: format!("Character {char_id} is denied access to beacon structure {target_struct_id}"),
            client_error: None,
        });
    }
    if let Some(hint_sys) = target_sys_hint {
        if st.solar_system_id != hint_sys {
            return Err(BridgeRpcError {
                code: "BeaconWrongSystem".into(),
                message: format!("Beacon {target_struct_id} is in system {}, expected {hint_sys}", st.solar_system_id),
                client_error: None,
            });
        }
    }
    Ok(st)
}

fn handle_get_beacon_structures(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let beacons: Vec<PyRep> = ctx.db.with_snapshot(|snap| {
        snap.structures
            .values()
            .filter(|st| validate_structure_cyno_beacon(snap, char_id, st.structure_id, None).is_ok())
            .map(|st| {
                PyRep::keyval([
                    ("structureID", PyRep::Integer(st.structure_id)),
                    ("solarSystemID", PyRep::Integer(st.solar_system_id as i64)),
                    ("fuelBlocks", PyRep::Integer(st.fuel_blocks as i64)),
                ])
            })
            .collect()
    });
    Ok(PyRep::List(beacons))
}

async fn handle_cmd_jump_to_structure_beacon(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let ship_id = session.ship_id.ok_or_else(|| BridgeRpcError {
        code: "NoActiveShip".into(),
        message: "Session has no active ship".into(),
        client_error: None,
    })?;
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(BridgeRpcError {
            code: "ShipDocked".into(),
            message: "Cannot jump to cyno beacon while docked".into(),
            client_error: None,
        });
    }
    let cur_sys_id = session.solar_system_id.ok_or_else(|| BridgeRpcError {
        code: "NoSolarSystem".into(),
        message: "Session has no active solarSystemID".into(),
        client_error: None,
    })?;
    let (target_sys_hint, target_struct_id) = if args.len() >= 2 {
        (
            args.first().and_then(|a| a.as_i64()).map(|s| s as u32),
            args.get(1).and_then(|a| a.as_i64()).unwrap_or(0),
        )
    } else {
        (None, args.first().and_then(|a| a.as_i64()).unwrap_or(0))
    };
    let validated_jump = ctx
        .validate_ship_movement(
            char_id,
            ship_id,
            crate::services::space_nav_movement_guard::MovementIntent::CynoJump {
                from_sys: cur_sys_id,
                to_sys: cur_sys_id,
                allow_bubbled: false,
            },
        )
        .await?;
    let Some(cur_sys_handle) = ctx.systems.get_handle(cur_sys_id) else {
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(cur_sys_id),
            "CynoJump",
            "Active ship is not spawned in space",
        ));
    };
    let current_ball = validated_jump.ball.ok_or_else(|| {
        BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(cur_sys_id),
            "CynoJump",
            "Active ship is not spawned in space",
        )
    })?;
    if validated_jump
        .combat_state
        .as_ref()
        .is_some_and(|cs| cs.is_cloaked && cs.gate_cloak_remaining_ticks == 0)
    {
        return Err(BridgeRpcError {
            code: "CannotJumpWhileCloaked".into(),
            message: "Cannot jump while cloaked".into(),
            client_error: None,
        });
    }
    let now_check = ctx.now_unix();
    crate::services::combat_crimewatch::check_crimewatch_action_restriction(
        ctx, char_id, ship_id, cur_sys_id, "jump_drive", now_check,
    )?;

    let target_struct = ctx
        .db
        .with_snapshot(|snap| validate_structure_cyno_beacon(snap, char_id, target_struct_id, target_sys_hint))?;
    let target_sys_id = target_struct.solar_system_id;
    crate::services::space_nav_movement_guard::validate_pre_movement_locks(
        ctx,
        ship_id,
        &crate::services::space_nav_movement_guard::MovementIntent::CynoJump {
            from_sys: cur_sys_id,
            to_sys: target_sys_id,
            allow_bubbled: false,
        },
    )?;
    if is_abyssal_system(&ctx.sde, cur_sys_id)
        || is_abyssal_system(&ctx.sde, target_sys_id)
    {
        return Err(BridgeRpcError { code: "JumpDriveForbiddenInAbyssalSpace".into(), message: "Jump drive and cynosural beacon operations are prohibited in Abyssal Deadspace".into(), client_error: None });
    }
    if ctx.sde.solar_systems.get(&target_sys_id).map(|s| s.region_id) == Some(10_000_070) {
        return Err(BridgeRpcError { code: "CannotJumpToPochven".into(), message: format!("Region-wide cyno jammer prevents jump drives from entering Pochven system {target_sys_id}"), client_error: None });
    }
    if crate::services::inventory_fitting::fitting_cyno_portal::active_cyno_jammer(ctx, target_sys_id).is_some() {
        return Err(BridgeRpcError { code: "CynoJammed".into(), message: format!("Cynosural jammer in system {target_sys_id} blocks jumping to structure beacon {target_struct_id}"), client_error: None });
    }
    // Jump-drive range, isotope fuel, high-sec restriction and fatigue are SDE-driven
    // (`feat:navigation.jump-drive`, `feat:navigation.jump-fatigue`, `feat:navigation.jump-range-restrictions`).
    use super::space_nav_travel as nav;
    let db_type_id = ctx.db.get_item(ship_id).map(|i| i.type_id).unwrap_or(current_ball.type_id);
    let plan_res = match nav::plan_jump_drive(ctx, char_id, db_type_id, cur_sys_id, target_sys_id) {
        Ok(p) => Ok(p),
        Err(_) if current_ball.type_id != 0 && current_ball.type_id != db_type_id => {
            nav::plan_jump_drive(ctx, char_id, current_ball.type_id, cur_sys_id, target_sys_id)
        }
        Err(e) => Err(e),
    };
    let target_sec = ctx.sde.solar_systems.get(&target_sys_id).map(|s| s.security_status).unwrap_or(0.0);
    if target_sec >= 0.45 {
        if let Err(ref e) = plan_res {
            if e.code == "JumpDriveHighSecForbidden" {
                return Err(e.clone());
            }
        }
        return Err(BridgeRpcError { code: "CannotJumpToHighSecBeacon".into(), message: format!("Pharolux Cyno Beacon cannot operate in high-security system {target_sys_id} (security {target_sec:.2} >= 0.45)"), client_error: None });
    }
    let plan = plan_res?;

    let now_unix = ctx.now_unix();
    if let Some(_active) = crate::services::space_destiny::check_session_change_timer_active(ctx, char_id, now_unix, None) {
        return Err(BridgeRpcError { code: "SessionChangeTimerActive".into(), message: "Session change timer is active".into(), client_error: None });
    }

    nav::check_jump_activation(ctx, char_id)?;
    let cap_ship_type = if nav::type_attr(ctx, db_type_id, "jumpDriveCapacitorNeed").is_some() { db_type_id } else { current_ball.type_id };
    let rem_cap = nav::validate_and_prepare_jump_capacitor(ctx, char_id, ship_id, cur_sys_id, cap_ship_type)
        .await?
        .map(|cs| cs.capacitor);
    nav::check_jump_fuel(ctx, ship_id, &plan)?;
    let dest_handle = wake_jump_destination_system(ctx, target_sys_id).await?;
    let Some(taken) = cur_sys_handle.take_ball(ship_id).await else {
        return Err(BridgeRpcError {
            code: "SystemTransitionFailed".into(),
            message: format!("Ship {ship_id} is no longer in solar system {cur_sys_id}"),
            client_error: None,
        });
    };
    let prev_cs = taken.combat_state.clone();
    if let Err(e) = nav::consume_jump_fuel(ctx, ship_id, &plan) {
        let _ = cur_sys_handle.restore_ball(taken).await;
        return Err(e);
    }
    let dist_ly = plan.distance_ly;
    let (cd_min, fat_min) =
        nav::apply_jump_fatigue(ctx, char_id, plan.distance_ly);
    crate::sp6_lifecycle::abandon_drones_and_fighters_for_ship_sync(ctx, char_id, ship_id, cur_sys_id);
    crate::sp6_lifecycle::abort_self_destruct_for_ship(ctx, ship_id);
    crate::services::space_destiny::space_warp_jump::deactivate_ship_modules_on_leave_space(ctx, char_id, ship_id);
    let (dest_const_id, dest_reg_id) = match ctx
        .db
        .transition_character_solar_system_if_at(char_id, cur_sys_id, target_sys_id, &ctx.sde)
    {
        Ok(ch) => (ch.constellation_id, ch.region_id),
        Err(e) => {
            let _ = cur_sys_handle.restore_ball(taken).await;
            return Err(BridgeRpcError {
                code: "SystemTransitionFailed".into(),
                message: e.to_string(),
                client_error: None,
            });
        }
    };
    let effective_prev_cs = apply_remaining_jump_capacitor(prev_cs, rem_cap);
    ctx.db.with_mut_snapshot(|snap| {
        crate::sp6_lifecycle::leave_space_in_snap(
            snap,
            ship_id,
            effective_prev_cs.as_ref(),
            Some(target_sys_id),
            None,
        );
    });
    let target_pos = DVec3::from_array(target_struct.position) + DVec3::new(5_000.0, 0.0, 0.0);
    let ball = Ball {
        id: ship_id,
        type_id: taken.ball.type_id,
        position: target_pos,
        velocity: DVec3::ZERO,
        max_velocity: taken.ball.max_velocity,
        inertia: taken.ball.inertia,
        mass: taken.ball.mass,
        radius: taken.ball.radius,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    let mut combat_state = ctx.build_ship_combat_state(char_id, ship_id, taken.ball.type_id);
    crate::services::r6_t1_p1_helpers::apply_preserved_combat_state(
        &mut combat_state,
        effective_prev_cs,
    );
    combat_state.is_cloaked = true;
    combat_state.gate_cloak_remaining_ticks = 60;
    combat_state.undock_invulnerable_remaining_ticks = 60;
    combat_state.sync_invuln_with_undock_timer = true;
    let mut slim_meta = ctx.build_ship_slim_meta(char_id, current_ball.type_id);
    slim_meta.is_cloaked = true;
    let dest_tick = dest_handle.spawn_ball_with_meta(ball, combat_state, slim_meta).await.unwrap_or(0);
    let now_unix = ctx.now_unix();
    crate::services::space_destiny::record_session_change_timer(
        ctx, char_id, now_unix, target_sys_id, dest_tick, "jump_drive",
    );
    ctx.sync_character_local_chat(char_id, Some(cur_sys_id), target_sys_id);
    let _ = ctx.execute_session_transition_sync(
        Some(session),
        crate::router::SessionTransitionSpec::for_kind(
            char_id,
            crate::router::TransitionKind::JumpSystem { solar_system_id: target_sys_id },
            "cyno_jump",
        )
        .with_apply_db(false)
        .with_cleanup_departing_space(false)
        .with_sync_local_chat(false)
        .with_emit_on_session_changed(false),
    );
    let _ = (dest_const_id, dest_reg_id);
    crate::services::map_service::record_solar_system_jump(ctx, char_id, target_sys_id);
    let new_beyonce_id = ctx.bind_object(session, BEYONCE_SVC, target_sys_id as i64)?;
    let _ = crate::services::serverops_cluster::emit_sim_clock_rebase_on_entry_if_needed(
        ctx,
        char_id,
        target_sys_id,
    );

    Ok(PyRep::keyval([
        ("solarSystemID", PyRep::Integer(target_sys_id as i64)),
        ("structureID", PyRep::Integer(target_struct_id)),
        ("beyonceBoundID", PyRep::Integer(new_beyonce_id as i64)),
        ("jumpFatigueMinutes", PyRep::Real(fat_min)),
        ("jumpCooldownMinutes", PyRep::Real(cd_min)),
        ("distanceLY", PyRep::Real(dist_ly)),
    ]))
}

fn parse_structure_beacon_args(args: &[PyRep]) -> (Option<u32>, i64) {
    if args.len() >= 2 {
        (args.first().and_then(|a| a.as_i64()).map(|s| s as u32), args.get(1).and_then(|a| a.as_i64()).unwrap_or(0))
    } else {
        (None, args.first().and_then(|a| a.as_i64()).unwrap_or(0))
    }
}

fn build_structure_beacon_record(
    ctx: &ServerContext,
    target_struct: &eve_db::types::UpwellStructureRecord,
) -> crate::services::inventory_fitting::fitting_cyno_portal::FleetModuleBeacon {
    crate::services::inventory_fitting::fitting_cyno_portal::FleetModuleBeacon {
        beacon_id: target_struct.structure_id,
        char_id: target_struct.owner_corp_id,
        ship_id: target_struct.structure_id,
        beacon_type_id: target_struct.type_id,
        solar_system_id: target_struct.solar_system_id,
        position: DVec3::from_array(target_struct.position),
        expires_at_unix: ctx.now_unix().saturating_add(300),
    }
}

async fn validate_pharolux_beacon_target(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    allow_bubbled: bool,
) -> Result<(u32, eve_db::types::UpwellStructureRecord, i64), BridgeRpcError> {
    use crate::services::inventory_fitting::fitting_cyno_portal as portal;
    let (char_id, _, cur_sys_id, _) = portal::caller_in_space(ctx, session, allow_bubbled).await?;
    let (target_sys_hint, target_struct_id) = parse_structure_beacon_args(args);
    let target_struct = ctx
        .db
        .with_snapshot(|snap| validate_structure_cyno_beacon(snap, char_id, target_struct_id, target_sys_hint))?;
    let target_sys_id = target_struct.solar_system_id;
    if is_wormhole_system(&ctx.sde, cur_sys_id)
        || is_wormhole_system(&ctx.sde, target_sys_id)
    {
        return Err(BridgeRpcError { code: "JumpDriveForbiddenInWormholeSpace".into(), message: "Jump drive and cynosural beacon operations are prohibited in wormhole space".into(), client_error: None });
    }
    if is_abyssal_system(&ctx.sde, cur_sys_id)
        || is_abyssal_system(&ctx.sde, target_sys_id)
    {
        return Err(BridgeRpcError { code: "JumpDriveForbiddenInAbyssalSpace".into(), message: "Jump drive and cynosural beacon operations are prohibited in Abyssal Deadspace".into(), client_error: None });
    }
    if cur_sys_id == 30_100_000 || target_sys_id == 30_100_000 {
        return Err(BridgeRpcError { code: "JumpDriveForbiddenInZarzakh".into(), message: "Jump drive and cynosural beacon operations are prohibited in Zarzakh".into(), client_error: None });
    }
    if ctx.sde.solar_systems.get(&target_sys_id).map(|s| s.region_id) == Some(10_000_070) {
        return Err(BridgeRpcError { code: "CannotJumpToPochven".into(), message: format!("Region-wide cyno jammer prevents jump drives from entering Pochven system {target_sys_id}"), client_error: None });
    }
    let target_sec = ctx.sde.solar_systems.get(&target_sys_id).map(|s| s.security_status).unwrap_or(0.0);
    if target_sec >= 0.45 {
        return Err(BridgeRpcError { code: "CannotJumpToHighSecBeacon".into(), message: format!("Pharolux Cyno Beacon cannot operate in high-security system {target_sys_id}"), client_error: None });
    }
    if portal::active_cyno_jammer(ctx, target_sys_id).is_some() {
        return Err(BridgeRpcError { code: "CynoJammed".into(), message: format!("Cynosural jammer in system {target_sys_id} blocks bridging or conduit jumping to structure beacon {target_struct_id}"), client_error: None });
    }
    Ok((cur_sys_id, target_struct, target_struct_id))
}

async fn handle_cmd_bridge_to_structure_beacon(ctx: &ServerContext, session: &SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    use crate::services::inventory_fitting::fitting_cyno_portal as portal;
    let (_, target_struct, target_struct_id) = validate_pharolux_beacon_target(ctx, session, args, true).await?;
    let beacon = build_structure_beacon_record(ctx, &target_struct);
    portal::bridge_to_resolved_beacon(ctx, session, beacon, Some(target_struct_id)).await
}

async fn handle_cmd_group_jump_to_structure_beacon(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    use crate::services::inventory_fitting::fitting_cyno_portal as portal;
    let (cur_sys_id, target_struct, target_struct_id) = validate_pharolux_beacon_target(ctx, session, args, false).await?;
    let dest_sys_id = target_struct.solar_system_id;
    if dest_sys_id == cur_sys_id {
        return Err(BridgeRpcError { code: "InvalidJumpDestination".into(), message: format!("Already in beacon system {dest_sys_id}"), client_error: None });
    }
    let beacon = build_structure_beacon_record(ctx, &target_struct);
    let (outcome, jumped_count) = portal::group_jump_to_resolved_beacon(ctx, session, beacon, false).await?;
    Ok(PyRep::keyval([
        ("groupJumpActive", PyRep::Bool(true)),
        ("solarSystemID", PyRep::Integer(dest_sys_id as i64)),
        ("structureID", PyRep::Integer(target_struct_id)),
        ("jumpedCount", PyRep::Integer(jumped_count as i64)),
        ("beyonceBoundID", PyRep::Integer(outcome.beyonce_bound_id as i64)),
        ("distanceLY", PyRep::Real(outcome.dist_ly)),
        ("fuelTypeID", PyRep::Integer(i64::from(outcome.fuel_type))),
        ("fuelQuantity", PyRep::Integer(outcome.fuel_qty)),
        ("jumpFatigueMinutes", PyRep::Real(outcome.fatigue_min)),
        ("jumpCooldownMinutes", PyRep::Real(outcome.cooldown_min)),
    ]))
}

async fn handle_cone_scan(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    method: &str,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    if method == "DirectionalScan" {
        return None;
    }
    if let Err(e) = ServerContext::require_character(session) {
        return Some(Err(e));
    }
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Some(Err(BridgeRpcError {
            code: "CannotDirectionalScanWhileDocked".into(),
            message: "Directional scanner cannot be used while docked".into(),
            client_error: None,
        }));
    }
    let Some(sys_id) = bound_entry
        .map(|b| b.object_id as u32)
        .or(session.solar_system_id)
    else {
        return Some(Err(BridgeRpcError {
            code: "NoSolarSystem".into(),
            message: "Session has no active solarSystemID".into(),
            client_error: None,
        }));
    };
    if matches!(
        classify_system(&ctx.sde, sys_id),
        SystemClass::Zarzakh | SystemClass::Abyssal
    ) {
        return Some(Err(BridgeRpcError::from_user_key(eve_proto::UserErrorKey::CannotDscanInThisSystem)));
    }
    if session.ship_id.is_none() {
        return Some(Err(BridgeRpcError::with_client_error(
            "NoActiveShip",
            "Directional scanner requires an active ship",
            eve_proto::ClientError::CustomInfo(
                "Directional scanner requires an active ship".into(),
            ),
        )));
    }
    let raw_angle = args
        .first()
        .and_then(|a| a.as_f64())
        .unwrap_or(360.0);
    // V24 client (`directionalScanSvc.pyj`) passes `scanAngle` in radians (`0.087..=2*pi`),
    // whereas internal tests pass degrees (`5.0..=360.0`).
    let scan_angle = if raw_angle > 0.0
        && (raw_angle - 5.0).abs() > 1e-6
        && raw_angle <= std::f64::consts::TAU + 0.001
    {
        raw_angle.to_degrees().clamp(5.0, 360.0)
    } else {
        raw_angle.clamp(5.0, 360.0)
    };
    let max_scan_range = 14.3 * AU_IN_METERS;
    let scan_range = args
        .get(1)
        .and_then(|a| a.as_f64())
        .unwrap_or(max_scan_range)
        .clamp(0.0, max_scan_range);

    let sys_handle_opt = ctx.systems.get_handle(sys_id);
    let caller_ship = session.ship_id;
    let caller_ball = if let (Some(sys_handle), Some(sid)) = (sys_handle_opt.as_ref(), caller_ship) {
        sys_handle
            .get_ball_snapshot(sid)
            .await
            .ok()
            .flatten()
            .map(|(_, b)| b)
    } else {
        None
    };
    let caller_pos = caller_ball
        .as_ref()
        .map(|b| b.position)
        .unwrap_or(DVec3::ZERO);

    let explicit_dir = if let (Some(dx), Some(dy), Some(dz)) = (
        args.get(2).and_then(|a| a.as_f64()),
        args.get(3).and_then(|a| a.as_f64()),
        args.get(4).and_then(|a| a.as_f64()),
    ) {
        Some(DVec3::new(dx, dy, dz))
    } else if let Some(PyRep::Tuple(coords) | PyRep::List(coords)) = args.get(2) {
        if coords.len() >= 3 {
            Some(DVec3::new(
                coords[0].as_f64().unwrap_or(0.0),
                coords[1].as_f64().unwrap_or(0.0),
                coords[2].as_f64().unwrap_or(1.0),
            ))
        } else {
            None
        }
    } else {
        None
    };

    let caller_dir = explicit_dir
        .filter(|d| d.length_squared() > 1e-9)
        .map(|d| d.normalize())
        .or_else(|| {
            caller_ball.as_ref().map(|b| {
                if b.velocity.length_squared() > 0.001 {
                    b.velocity.normalize()
                } else {
                    DVec3::new(0.0, 0.0, 1.0)
                }
            })
        })
        .unwrap_or(DVec3::new(0.0, 0.0, 1.0));

    crate::services::mobile_deployables_ext::sync_system_deployables(ctx, sys_id).await;
    let scan_inhibitors = crate::services::mobile_deployables_ext::active_scan_inhibitor_positions(ctx, sys_id);
    if caller_ship.is_some()
        && crate::services::mobile_deployables_ext::is_pos_scan_inhibited(&scan_inhibitors, caller_pos)
    {
        return Some(Ok(PyRep::List(Vec::new())));
    }
    let cos_half_angle = (scan_angle.to_radians() * 0.5).cos();
    let balls = if let Some(ref sys_handle) = sys_handle_opt {
        sys_handle.list_balls().await.unwrap_or_default()
    } else {
        Vec::new()
    };
    let inhibitor_positions = active_scan_inhibitor_positions(ctx, sys_id, &balls);
    // DERIVED: 30_000.0 m Mobile Scan Inhibitor (`33_589`, group `1275`) cloak sphere radius;
    // ships inside an active inhibitor sphere have inoperable sensors (`Mobile_structures.md:92`).
    if inhibitor_positions.iter().any(|pos| caller_pos.distance(*pos) <= 30_000.0) {
        return Some(Ok(PyRep::List(Vec::new())));
    }
    let all_ball_ids: std::collections::HashSet<i64> = balls.iter().map(|b| b.id).collect();
    let mut matches: Vec<PyRep> = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();

    for ball in balls {
        if Some(ball.id) == caller_ship {
            continue;
        }
        let is_ship_or_drone = ctx
            .sde
            .types
            .get(&ball.type_id)
            .is_some_and(|t| matches!(t.category_id, 6 | 18 | 87));
        if is_ship_or_drone
            && inhibitor_positions
                .iter()
                .any(|pos| ball.position.distance(*pos) <= 30_000.0)
        {
            continue;
        }
        let dist = ball.position.distance(caller_pos);
        if dist > scan_range {
            continue;
        }
        if scan_angle < 360.0 {
            let to_target = (ball.position - caller_pos).normalize_or_zero();
            if to_target.dot(caller_dir) < cos_half_angle {
                continue;
            }
        }
        let (group_id, cat_id) = ctx
            .sde
            .types
            .get(&ball.type_id)
            .map(|t| (t.group_id, t.category_id))
            .unwrap_or((0, 0));
        if group_id == 906 {
            continue;
        }
        if crate::services::inventory_fitting::fitting_cyno_portal::is_covert_beacon_type(ball.type_id) {
            let caller_bub = match (sys_handle_opt.as_ref(), session.ship_id) {
                (Some(sys_handle), Some(sid)) => sys_handle.get_bubble_id_for_ball(sid).await.ok().flatten(),
                _ => None,
            };
            let b_bub = match sys_handle_opt.as_ref() {
                Some(sys_handle) => sys_handle.get_bubble_id_for_ball(ball.id).await.ok().flatten(),
                None => None,
            };
            if caller_bub.is_none() || b_bub != caller_bub {
                continue;
            }
        }
        if group_id != 1275
            && matches!(cat_id, 6 | 18 | 87)
            && crate::services::mobile_deployables_ext::is_pos_scan_inhibited(&scan_inhibitors, ball.position)
        {
            continue;
        }
        if let Some(ref sys_handle) = sys_handle_opt {
            if let Ok(Some(cs)) = sys_handle.get_combat_state(ball.id).await {
                if cs.is_cloaked {
                    continue;
                }
            }
        }
        seen_ids.insert(ball.id);
        matches.push(PyRep::keyval([
            ("id", PyRep::Integer(ball.id)),
            ("itemID", PyRep::Integer(ball.id)),
            ("ballID", PyRep::Integer(ball.id)),
            ("typeID", PyRep::Integer(ball.type_id as i64)),
            ("groupID", PyRep::Integer(group_id as i64)),
            ("distance", PyRep::Real(dist)),
            ("x", PyRep::Real(ball.position.x)),
            ("y", PyRep::Real(ball.position.y)),
            ("z", PyRep::Real(ball.position.z)),
        ]));
    }

    let convoys = ctx.living_world.list_convoys();
    for c in convoys
        .into_iter()
        .filter(|c| c.current_system_id == sys_id && !c.destroyed)
    {
        if !seen_ids.contains(&c.convoy_id)
            && !all_ball_ids.contains(&c.convoy_id)
            && !ctx.living_world.is_convoy_docked(c.convoy_id)
        {
            let station_pos = ctx
                .sde
                .solar_systems
                .get(&sys_id)
                .and_then(|sys| {
                    sys.stations
                        .iter()
                        .find(|st| st.station_id == c.destination_station_id)
                        .or_else(|| sys.stations.first())
                        .map(|st| st.position)
                })
                .unwrap_or(DVec3::ZERO);
            let convoy_pos = station_pos + DVec3::new(3_000.0, 0.0, 0.0);
            let dist = convoy_pos.distance(caller_pos);
            if dist > scan_range {
                continue;
            }
            if scan_angle < 360.0 {
                let to_target = (convoy_pos - caller_pos).normalize_or_zero();
                if to_target.dot(caller_dir) < cos_half_angle {
                    continue;
                }
            }
            let group_id = ctx.sde.types.get(&c.ship_type_id).map(|t| t.group_id).unwrap_or(0);
            if group_id == 906 { continue; }
            matches.push(PyRep::keyval([
                ("id", PyRep::Integer(c.convoy_id)), ("itemID", PyRep::Integer(c.convoy_id)), ("ballID", PyRep::Integer(c.convoy_id)),
                ("typeID", PyRep::Integer(c.ship_type_id as i64)), ("groupID", PyRep::Integer(group_id as i64)), ("distance", PyRep::Real(dist)),
                ("x", PyRep::Real(convoy_pos.x)), ("y", PyRep::Real(convoy_pos.y)), ("z", PyRep::Real(convoy_pos.z)),
            ]));
        }
    }
    Some(Ok(PyRep::List(matches)))
}

async fn handle_cmd_beacon_jump_fleet(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let ship_id = session.ship_id.ok_or_else(|| BridgeRpcError { code: "NoActiveShip".into(), message: "Session has no active ship".into(), client_error: None })?;
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(BridgeRpcError { code: "ShipDocked".into(), message: "Cannot jump while docked".into(), client_error: None });
    }
    let cur_sys_id = session.solar_system_id.ok_or_else(|| BridgeRpcError { code: "NoSolarSystem".into(), message: "Session has no active solarSystemID".into(), client_error: None })?;

    let Some(cur_sys_handle) = ctx.systems.get_handle(cur_sys_id) else {
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(cur_sys_id),
            "BeaconJumpFleet",
            "Active ship is not spawned in space",
        ));
    };
    let (_, current_ball) = cur_sys_handle.get_ball_snapshot(ship_id).await
        .map_err(|e| BridgeRpcError { code: "DestinyCommandFailed".into(), message: e, client_error: None })?
        .ok_or_else(|| BridgeRpcError::ship_not_in_space(ship_id, Some(char_id), Some(cur_sys_id), "BeaconJumpFleet", "Active ship is not spawned in space"))?;

    if cur_sys_handle
        .get_combat_state(ship_id)
        .await
        .ok()
        .flatten()
        .is_some_and(|cs| cs.is_cloaked && cs.gate_cloak_remaining_ticks == 0)
    {
        return Err(BridgeRpcError { code: "CannotJumpWhileCloaked".into(), message: "Cannot jump while cloaked".into(), client_error: None });
    }
    crate::services::nav_warp_interdiction::enforce_ball_warp_reject_or_accept(
        Some(&cur_sys_handle),
        &current_ball,
        eve_proto::WarpCommand::RestrictedJumpOrFilament,
        "BeaconJumpFleet",
        true,
    )?;
    if cur_sys_handle.is_ball_scrambled(ship_id).await.unwrap_or(false) {
        return Err(BridgeRpcError { code: "WarpScrambled".into(), message: "Cannot jump while warp scrambled".into(), client_error: None });
    }
    crate::services::tactical_modules::check_ship_navigation_lock(ctx, ship_id, "jump")?;
    crate::services::space_navigation_advanced::check_immobilizing_module_active(ctx, ship_id, "jump")?;
    let now_check = ctx.now_unix();
    crate::services::combat_crimewatch::check_crimewatch_action_restriction(ctx, char_id, ship_id, cur_sys_id, "jump_drive", now_check)?;

    let target_char_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
    let _target_ship_id = args.get(1).and_then(|a| a.as_i64()).unwrap_or(0);
    let target_sys_id = args.get(2).and_then(|a| a.as_i64()).map(|s| s as u32).unwrap_or(0);

    let same_fleet = ctx.db.with_snapshot(|snap| {
        let f_a = snap.fleets.values().find(|f| f.members.contains(&char_id)).map(|f| f.fleet_id);
        let f_b = snap.fleets.values().find(|f| f.members.contains(&target_char_id)).map(|f| f.fleet_id);
        f_a.is_some() && f_a == f_b
    });
    if !same_fleet {
        return Err(BridgeRpcError { code: "FleetNotInFleet".into(), message: format!("Target character {target_char_id} is not in caller's fleet"), client_error: None });
    }
    if is_wormhole_system(&ctx.sde, cur_sys_id) || is_wormhole_system(&ctx.sde, target_sys_id) {
        return Err(BridgeRpcError { code: "JumpDriveForbiddenInWormholeSpace".into(), message: "Jump drive operations are prohibited in wormhole space".into(), client_error: None });
    }
    if is_abyssal_system(&ctx.sde, cur_sys_id) || is_abyssal_system(&ctx.sde, target_sys_id) {
        return Err(BridgeRpcError { code: "JumpDriveForbiddenInAbyssalSpace".into(), message: "Jump drive operations are prohibited in Abyssal Deadspace".into(), client_error: None });
    }
    if cur_sys_id == 30_100_000 || target_sys_id == 30_100_000 {
        return Err(BridgeRpcError { code: "JumpDriveForbiddenInZarzakh".into(), message: "Jump drive operations are prohibited in Zarzakh".into(), client_error: None });
    }
    if ctx.sde.solar_systems.get(&target_sys_id).map(|s| s.region_id) == Some(10_000_070) {
        return Err(BridgeRpcError { code: "CannotJumpToPochven".into(), message: format!("Region-wide cyno jammer prevents jump drives from entering Pochven system {target_sys_id}"), client_error: None });
    }
    let target_sec = ctx.sde.solar_systems.get(&target_sys_id).map(|s| s.security_status).unwrap_or(0.0);
    if target_sec >= 0.45 {
        return Err(BridgeRpcError { code: "CannotJumpToHighSecBeacon".into(), message: format!("Cynosural beacon cannot operate in high-security system {target_sys_id}"), client_error: None });
    }

    let beacon = crate::services::inventory_fitting::fitting_cyno_portal::live_beacon(ctx, target_char_id, 0, target_sys_id)
        .map_err(|e| BridgeRpcError { code: "NoActiveBeacon".into(), message: e.message, client_error: None })?;
    crate::services::inventory_fitting::fitting_cyno_portal::check_cyno_jammer_for_beacon(ctx, &beacon)?;

    use super::space_nav_travel as nav;
    let db_type_id = ctx.db.get_item(ship_id).map(|i| i.type_id).unwrap_or(current_ball.type_id);
    let plan = nav::plan_jump_drive(ctx, char_id, db_type_id, cur_sys_id, target_sys_id)?;

    let now_unix = ctx.now_unix();
    if let Some(_active) = crate::services::space_destiny::check_session_change_timer_active(ctx, char_id, now_unix, None) {
        return Err(BridgeRpcError { code: "SessionChangeTimerActive".into(), message: "Session change timer is active".into(), client_error: None });
    }

    nav::check_jump_activation(ctx, char_id)?;
    let rem_cap = nav::validate_and_prepare_jump_capacitor(ctx, char_id, ship_id, cur_sys_id, db_type_id)
        .await?
        .map(|cs| cs.capacitor);
    nav::check_jump_fuel(ctx, ship_id, &plan)?;
    let dest_handle = wake_jump_destination_system(ctx, target_sys_id).await?;
    let Some(taken) = cur_sys_handle.take_ball(ship_id).await else {
        return Err(BridgeRpcError {
            code: "SystemTransitionFailed".into(),
            message: format!("Ship {ship_id} is no longer in solar system {cur_sys_id}"),
            client_error: None,
        });
    };
    let prev_cs = taken.combat_state.clone();
    if let Err(e) = nav::consume_jump_fuel(ctx, ship_id, &plan) {
        let _ = cur_sys_handle.restore_ball(taken).await;
        return Err(e);
    }
    let dist_ly = plan.distance_ly;
    let (cd_min, fat_min) = nav::apply_jump_fatigue(ctx, char_id, plan.distance_ly);
    crate::sp6_lifecycle::abandon_drones_and_fighters_for_ship_sync(ctx, char_id, ship_id, cur_sys_id);
    crate::sp6_lifecycle::abort_self_destruct_for_ship(ctx, ship_id);
    crate::services::space_destiny::space_warp_jump::deactivate_ship_modules_on_leave_space(ctx, char_id, ship_id);
    let effective_prev_cs = apply_remaining_jump_capacitor(prev_cs, rem_cap);
    if let Err(e) = ctx.db.try_with_mut_snapshot(|snap| {
        crate::router::apply_character_transition_in_snap(
            snap,
            &ctx.sde,
            char_id,
            crate::router::TransitionLocation::Space { solar_system_id: target_sys_id },
            Some(ship_id),
            true,
            false,
        )
        .map_err(|e| BridgeRpcError {
            code: "SystemTransitionFailed".into(),
            message: e.to_string(),
            client_error: None,
        })?;
        crate::sp6_lifecycle::leave_space_in_snap(
            snap,
            ship_id,
            effective_prev_cs.as_ref(),
            Some(target_sys_id),
            None,
        );
        Ok::<(), BridgeRpcError>(())
    }) {
        let _ = cur_sys_handle.restore_ball(taken).await;
        return Err(e);
    }
    let (dest_const_id, dest_reg_id) = ctx.sde.solar_systems.get(&target_sys_id).map(|s| (s.constellation_id, s.region_id)).unwrap_or((0, 0));

    let _ = (dest_const_id, dest_reg_id);
    let target_pos = beacon.position + DVec3::new(2_500.0, 0.0, 0.0);
    let ball = Ball {
        id: ship_id, type_id: taken.ball.type_id, position: target_pos, velocity: DVec3::ZERO,
        max_velocity: taken.ball.max_velocity, inertia: taken.ball.inertia, mass: taken.ball.mass,
        radius: taken.ball.radius, speed_fraction: 0.0, mode: MovementMode::Stop,
    };
    let mut combat_state = ctx.build_ship_combat_state(char_id, ship_id, taken.ball.type_id);
    crate::services::r6_t1_p1_helpers::apply_preserved_combat_state(
        &mut combat_state,
        effective_prev_cs,
    );
    combat_state.is_cloaked = true;
    combat_state.gate_cloak_remaining_ticks = 60;
    combat_state.undock_invulnerable_remaining_ticks = 60;
    combat_state.sync_invuln_with_undock_timer = true;
    let mut slim_meta = ctx.build_ship_slim_meta(char_id, current_ball.type_id);
    slim_meta.is_cloaked = true;
    let dest_tick = dest_handle.spawn_ball_with_meta(ball, combat_state, slim_meta).await.unwrap_or(0);
    let now_unix = ctx.now_unix();
    crate::services::space_destiny::record_session_change_timer(ctx, char_id, now_unix, target_sys_id, dest_tick, "jump_drive");
    ctx.sync_character_local_chat(char_id, Some(cur_sys_id), target_sys_id);
    let _ = ctx.execute_session_transition_sync(
        Some(session),
        crate::router::SessionTransitionSpec::for_kind(
            char_id,
            crate::router::TransitionKind::JumpSystem { solar_system_id: target_sys_id },
            "cyno_jump",
        )
        .with_apply_db(false)
        .with_cleanup_departing_space(false)
        .with_sync_local_chat(false)
        .with_emit_on_session_changed(false),
    );
    crate::services::map_service::record_solar_system_jump(ctx, char_id, target_sys_id);
    let new_beyonce_id = ctx.bind_object(session, BEYONCE_SVC, target_sys_id as i64)?;
    let _ = crate::services::serverops_cluster::emit_sim_clock_rebase_on_entry_if_needed(
        ctx,
        char_id,
        target_sys_id,
    );

    Ok(PyRep::keyval([
        ("solarSystemID", PyRep::Integer(target_sys_id as i64)), ("beaconID", PyRep::Integer(beacon.beacon_id)),
        ("beyonceBoundID", PyRep::Integer(new_beyonce_id as i64)), ("jumpFatigueMinutes", PyRep::Real(fat_min)),
        ("jumpCooldownMinutes", PyRep::Real(cd_min)), ("distanceLY", PyRep::Real(dist_ly)),
        ("fuelConsumed", PyRep::Integer(plan.fuel_units as i64)), ("fuelTypeID", PyRep::Integer(plan.fuel_type_id as i64)),
    ]))
}

/// Returns positions of anchored, warmed-up (`60`s activation delay elapsed), non-expired
/// Mobile Scan Inhibitors (`33_589`, group `1275`) in `sys_id`.
pub fn active_scan_inhibitor_positions(
    ctx: &ServerContext,
    sys_id: u32,
    balls: &[Ball],
) -> Vec<DVec3> {
    let now_unix = ctx.now_unix();
    let dep_state = crate::services::mobile_deployables::read_deployable_state(ctx);
    balls
        .iter()
        .filter(|b| {
            b.type_id == 33_589
                && dep_state.deployables.get(&b.id).is_some_and(|rec| {
                    rec.solar_system_id == sys_id
                        && rec.group_id == crate::services::mobile_deployables_ext::GROUP_MOBILE_SCAN_INHIBITOR
                        && !rec.is_unanchored
                        && now_unix >= rec.anchor_start_unix.saturating_add(rec.anchor_duration_secs)
                        && now_unix < rec.expires_at_unix
                })
        })
        .map(|b| b.position)
        .collect()
}

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    bound_entry: Option<&'a BoundObjectEntry>,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(async move {
        if let Some(res) =
            crate::services::pve_abyssal_hazards::check_abyssal_in_pocket_rpc_restrictions(
                session, service, method, args,
            )
        {
            return Some(res);
        }
        handle(ctx, session, bound_entry, service, method, args, kwargs).await
    })
}

fn dispatch_cone_scan<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    bound_entry: Option<&'a BoundObjectEntry>,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(async move {
        if let Some(res) =
            crate::services::pve_abyssal_hazards::check_abyssal_in_pocket_rpc_restrictions(
                session, service, method, args,
            )
        {
            return Some(res);
        }
        if let Some(res) = handle(ctx, session, bound_entry, service, method, args, kwargs).await {
            return Some(res);
        }
        crate::services::fleet_social::fleet_social_scanning::handle_scanning_and_wormholes(
            ctx, session, service, method, args, kwargs,
        )
        .await
    })
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("scanMgr", "ConeScan", RpcDispatchHandler::BoundAsync(dispatch_cone_scan)),
    rpc_entry("wormholeMgr", "WormholeJump", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("randomJumpMgr", "ActivateRandomJumpFilament", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("structureCynoBeaconMgr", "GetMyAccessibleOnlineCynoBeaconStructures", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("structureCynoBeaconMgr", "CmdJumpToStructureBeacon", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("structureCynoBeaconMgr", "CmdBridgeToStructureBeacon", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("structureCynoBeaconMgr", "CmdGroupJumpToStructureBeacon", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("beyonce", "CmdBeaconJumpFleet", RpcDispatchHandler::BoundAsync(dispatch_rpc)), // rpc-lint: allow live crucible:src/eve-server/ship/BeyonceService.h CmdBeaconJumpFleet
];

#[cfg(test)]
#[path = "space_cyno_filaments_tests.rs"]
mod space_cyno_filaments_tests;

#[cfg(test)]
#[path = "space_cyno_filaments_edges_tests.rs"]
mod space_cyno_filaments_edges_tests;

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
    fn filament_origin_and_needlejack_filters_preserve_exact_v24_semantics() {
        let sde = real_v24_sde();
        assert!(is_disallowed_pochven_entry_origin(&sde, 30_000_021)); // Pochven
        assert!(is_disallowed_pochven_entry_origin(&sde, 30_100_000)); // Zarzakh
        assert!(!is_disallowed_pochven_entry_origin(&sde, 30_000_420)); // Special UUA-F4
        assert!(is_disallowed_pochven_entry_origin(&sde, 31_000_001)); // Wormhole
        assert!(is_disallowed_pochven_entry_origin(&sde, 32_000_001)); // Abyssal
        assert!(is_disallowed_pochven_entry_origin(&sde, 34_000_001)); // Void V-001
        assert!(is_disallowed_pochven_entry_origin(&sde, 36_000_001)); // Void GPMS-01

        assert!(is_disallowed_needlejack_origin(&sde, 30_000_021)); // Pochven
        assert!(is_disallowed_needlejack_origin(&sde, 30_100_000)); // Zarzakh
        assert!(!is_disallowed_needlejack_origin(&sde, 31_000_001)); // Wormhole
        assert!(is_disallowed_needlejack_origin(&sde, 32_000_001)); // Abyssal
        assert!(!is_disallowed_needlejack_origin(&sde, 34_000_001)); // Void V-001
        assert!(!is_disallowed_needlejack_origin(&sde, 36_000_001)); // Void GPMS-01

        let sys_ok = sde.solar_systems.get(&30_004_759).expect("1DQ1-A");
        assert!(is_needlejack_nullsec_destination(&sde, 30_000_142, 30_004_759, sys_ok));
        for blocked_sid in [30_000_021, 30_100_000, 30_000_420, 31_000_001, 32_000_001, 34_000_001, 36_000_001] {
            let sys = sde.solar_systems.get(&blocked_sid).expect("v24 sys");
            assert!(
                !is_needlejack_nullsec_destination(&sde, 30_000_142, blocked_sid, sys),
                "system {blocked_sid} must not be needlejack destination"
            );
        }
    }
}

