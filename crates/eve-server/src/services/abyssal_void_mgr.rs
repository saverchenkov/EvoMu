//! `abyssal_void_mgr` — Abyssal Deadspace & Void Space manager (`abyssalMgr`, `voidSpaceMgr`).
//!
//! Handles RPC dispatch, Abyssal entrance trace/filament activation, and delegates room/end gate
//! progression and Void Space transitions to `abyssal_void_gates`.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use crate::router::notify_registry::{
    OnAbyssalLocationEntered, OnAddExpiryDurationForAbyssalContent, OnVoidSpaceRelog,
};
use crate::router::ServerContext;
use crate::services::abyssal_void_gates::{
    handle_abyssal_end_gate_activation, handle_abyssal_gate_activation,
    handle_void_space_end_gate_activation, handle_void_space_player_jump,
};
use crate::services::pve_incursion_sites::make_site_npc_ball;
use crate::services::pve_special_sites_abyssal::{
    next_abyssal_seq, read_abyssal_state, with_abyssal_state,
};
use crate::services::pve_special_sites_abyssal::{
    pocket_grid_offset, validate_abyssal_filaments_with_mode, validate_abyssal_hull_and_capacity,
    AbyssalTraceRecord, ConsumedAbyssalFilament, ABYSSAL_TRACE_TYPE_ID,
};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::SolarSystemId;
use glam::DVec3;

pub const RPC_ABYSSAL_ENTRANCE_DEPLOYMENT: &str = "AbyssalEntranceDeployment";
pub const RPC_ABYSSAL_ENTRANCE_GATE_ACTIVATION: &str = "AbyssalEntranceGateActivation";
pub const RPC_ABYSSAL_GATE_ACTIVATION: &str = "AbyssalGateActivation";
pub const RPC_ABYSSAL_END_GATE_ACTIVATION: &str = "AbyssalEndGateActivation";
pub const RPC_ABYSSAL_CLIENT_IS_READY: &str = "ClientIsReady";

pub const RPC_VOID_SPACE_CLIENT_IS_READY: &str = "ClientIsReady";
pub const RPC_VOID_SPACE_PLAYER_JUMP: &str = "VoidSpacePlayerJump";
pub const RPC_VOID_SPACE_END_GATE_ACTIVATION: &str = "VoidSpaceEndGateActivation";

pub const VOID_SPACE_SYSTEM_ID: SolarSystemId = 32_000_002;
pub const ABYSSAL_SPACE_SYSTEM_ID: SolarSystemId = 32_000_001;
pub const ABYSSAL_SYSTEM_RANGE: std::ops::RangeInclusive<u32> =
    eve_sde::classification::ABYSSAL_SYSTEM_ID_RANGE;
/// V24 Void Space encounter lifetime (`voidspace/common/constants.pyj`: `ENCOUNTER_LIFE_TIME = 1800 * SEC`, 30 minutes).
pub const VOID_SPACE_ENCOUNTER_LIFE_TIME_SECS: u64 = 1_800;
/// V24 Void Space filament jump delay (`voidspace/common/constants.pyj`: `VOID_SPACE_JUMP_DELAY = 8000` ms).
pub const VOID_SPACE_JUMP_DELAY_MS: u64 = 8_000;
/// V24 Crimewatch timer types for Abyssal, Proving Grounds, and Void Space content expiration
/// (`eve/client/script/ui/shared/infoPanels/const/crimewatchTimers.pyj::TimerType`).
pub const TIMER_TYPE_ABYSSAL_CONTENT_EXPIRATION: i64 = 11;
pub const TIMER_TYPE_ABYSSAL_PVP_EXPIRATION: i64 = 14;
pub const TIMER_TYPE_VOID_SPACE_CONTENT_EXPIRATION: i64 = 16;

/// Resolves the V24 Void Space `nebula_graphic_id` for `filament_type_id` from
/// `res:/staticdata/voidspaceencounters.fsdbinary` (`nebulaGraphicIDs[0]`), falling back to the
/// canonical V24 encounter table (`62448 -> 25126`, `79997 -> 22041`, `79998 -> 22042`).
pub fn resolve_void_space_nebula_graphic_id(
    sde: &eve_sde::SdeRegistry,
    filament_type_id: u32,
) -> i64 {
    sde.load_cfsd_nested("res:/staticdata/voidspaceencounters.fsdbinary")
        .ok()
        .and_then(|enc| enc.get(&filament_type_id.to_string()).cloned())
        .and_then(|val| val.get("nebulaGraphicIDs")?.as_array()?.first()?.as_i64())
        .unwrap_or(22_041)
}

pub(crate) fn err_no_solar_system() -> BridgeRpcError {
    BridgeRpcError {
        code: "NoSolarSystem".into(),
        message: "Session has no active solar system".into(),
        client_error: None,
    }
}

pub(crate) fn err_no_active_ship() -> BridgeRpcError {
    BridgeRpcError {
        code: "NoActiveShip".into(),
        message: "Session has no active ship".into(),
        client_error: None,
    }
}

pub(crate) fn err_ship_docked(msg: &str) -> BridgeRpcError {
    BridgeRpcError {
        code: "ShipDocked".into(),
        message: msg.into(),
        client_error: None,
    }
}

pub(crate) fn validate_allowed_ship_hull(
    ctx: &ServerContext,
    ship_id: i64,
) -> Result<(u32, u32), BridgeRpcError> {
    let (tid, gid, _) = validate_abyssal_hull_and_capacity(ctx, ship_id)?;
    Ok((tid, gid))
}

fn is_in_trace_fleet(ctx: &ServerContext, caller_id: i64, owner_id: i64) -> bool {
    crate::services::fleet_social::fleet_social_notify::tick_fleet_lifecycle(ctx);
    ctx.db.with_snapshot(|snap| {
        snap.fleets.values().any(|f| {
            (f.members.contains(&caller_id) || f.member_details.contains_key(&caller_id))
                && (f.members.contains(&owner_id) || f.member_details.contains_key(&owner_id))
        })
    })
}

pub async fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if let Some(restricted) =
        crate::services::pve_special_sites_abyssal::check_abyssal_in_pocket_rpc_restrictions(
            session, service, method, args,
        )
    {
        return Some(restricted);
    }
    if matches!(
        (service, method),
        ("abyssalMgr", "AbyssalEntranceDeployment")
            | ("abyssalMgr", "AbyssalEntranceGateActivation")
            | ("abyssalMgr", "AbyssalGateActivation")
            | ("abyssalMgr", "AbyssalEndGateActivation")
            | ("voidSpaceMgr", "VoidSpacePlayerJump")
            | ("voidSpaceMgr", "VoidSpaceEndGateActivation")
    ) {
        if let Some(ship_id) = session.ship_id {
            if let Err(e) = crate::services::structure_control_ops::reject_if_controlling_structure(
                ctx,
                ship_id,
                "activate abyssal or void gate",
            ) {
                return Some(Err(e));
            }
        }
    }
    match (service, method) {
        ("abyssalMgr", "AbyssalEntranceDeployment") => {
            if args.first().and_then(|a| a.as_i64()).filter(|&id| id > 0).is_none() {
                return Some(Err(BridgeRpcError {
                    code: "MissingRequiredArgument".into(),
                    message: "AbyssalEntranceDeployment requires a valid filament itemID (> 0)".into(),
                    client_error: None,
                }));
            }
            Some(crate::services::pve_special_sites::handle_abyssal_entrance_deployment(ctx, session, args).await)
        }

        ("abyssalMgr", "AbyssalEntranceGateActivation") => {
            let Some(trace_id) = args.first().and_then(|a| a.as_i64()).filter(|&id| id > 0) else {
                return Some(Err(BridgeRpcError {
                    code: "MissingRequiredArgument".into(),
                    message: "AbyssalEntranceGateActivation requires a valid gateID or filament itemID (> 0)".into(),
                    client_error: None,
                }));
            };
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let trace_opt = read_abyssal_state(ctx, |st| st.traces.get(&trace_id).cloned());
            if let Some(trace) = trace_opt {
                return Some(activate_trace(ctx, session, char_id, trace).await);
            }
            Some(activate_inventory_filament(ctx, session, char_id, trace_id).await)
        }

        ("abyssalMgr", "AbyssalGateActivation") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let cur_sys = match session.solar_system_id {
                Some(s) => s,
                None => return Some(Err(err_no_solar_system())),
            };
            if !ABYSSAL_SYSTEM_RANGE.contains(&cur_sys) {
                return Some(Err(BridgeRpcError {
                    code: "NotInAbyssalSpace".into(),
                    message: "AbyssalGateActivation only valid inside Abyssal Deadspace".into(),
                    client_error: None,
                }));
            }
            Some(handle_abyssal_gate_activation(ctx, session, char_id, args, kwargs).await)
        }

        ("abyssalMgr", "AbyssalEndGateActivation") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let cur_sys = match session.solar_system_id {
                Some(s) => s,
                None => return Some(Err(err_no_solar_system())),
            };
            if !ABYSSAL_SYSTEM_RANGE.contains(&cur_sys) {
                return Some(Err(BridgeRpcError {
                    code: "NotInAbyssalSpace".into(),
                    message: "AbyssalEndGateActivation only valid inside Abyssal Deadspace".into(),
                    client_error: None,
                }));
            }
            Some(handle_abyssal_end_gate_activation(ctx, session, char_id, args).await)
        }

        ("abyssalMgr", "ClientIsReady") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let cur_sys = match session.solar_system_id {
                Some(s) => s,
                None => return Some(Err(err_no_solar_system())),
            };
            if !ABYSSAL_SYSTEM_RANGE.contains(&cur_sys) {
                return Some(Err(BridgeRpcError {
                    code: "NotInAbyssalSpace".into(),
                    message: "ClientIsReady for abyssalMgr only valid inside Abyssal Deadspace".into(),
                    client_error: None,
                }));
            }
            let sys_handle = match ensure_abyssal_space_ready(
                ctx,
                session.ship_id.unwrap_or(0),
                char_id,
                cur_sys,
                cur_sys,
                crate::system_actor::SessionArrivalWakeReason::LoginInSpace,
                "abyssal_client_is_ready",
            )
            .await
            {
                Ok(h) => h,
                Err(e) => return Some(Err(e)),
            };
            crate::services::pve_special_sites::ensure_abyssal_room_balls_for_ctx(ctx, char_id).await;
            if let Some(ship_id) = session.ship_id {
                let _ = sys_handle.push_set_state(ship_id).await;
                let _ = crate::services::pve_special_sites_abyssal::evaluate_abyssal_spatial_clouds_for_ship(
                    ctx, cur_sys, ship_id,
                )
                .await;
            }
            Some(Ok(PyRep::keyval([("ready", PyRep::Bool(true))])))
        }

        ("voidSpaceMgr", "ClientIsReady") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if session.solar_system_id == Some(VOID_SPACE_SYSTEM_ID) {
                let vs_opt = read_abyssal_state(ctx, |st| st.void_space_sessions.get(&char_id).cloned());
                if let Some(vs) = vs_opt {
                    let persisted_cid = ctx.db.with_snapshot(|snap| {
                        snap.abyssal_state
                            .void_space_content
                            .get(&char_id)
                            .copied()
                            .unwrap_or(vs.target_id)
                    });
                    let expiry_unix = vs.expires_at_sec.max(ctx.now_unix().saturating_add(1));
                    let end_ft = ctx.virtual_unix_expiry_to_sim_filetime_for_system(
                        Some(VOID_SPACE_SYSTEM_ID),
                        expiry_unix,
                    );
                    // V24 Void Space nebula graphic ID from `res:/staticdata/voidspaceencounters.fsdbinary` (`nebulaGraphicIDs[0]`).
                    let nebula_graphic_id = vs.nebula_graphic_id.unwrap_or_else(|| {
                        resolve_void_space_nebula_graphic_id(
                            &ctx.sde,
                            u32::try_from(vs.target_id).unwrap_or(0),
                        )
                    });
                    let client_data = PyRep::Dict(vec![
                        (PyRep::String("content_id".into()), PyRep::Integer(persisted_cid)),
                        (PyRep::String("nebula_graphic_id".into()), PyRep::Integer(nebula_graphic_id)),
                        (PyRep::String("end_time".into()), PyRep::Integer(end_ft.as_ticks())),
                    ]);
                    ctx.emit_typed(
                        crate::router::NotificationTarget::Character(char_id),
                        OnVoidSpaceRelog { client_data },
                    );
                }
            }
            Some(Ok(PyRep::keyval([("ready", PyRep::Bool(true))])))
        }

        ("voidSpaceMgr", "VoidSpacePlayerJump") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if args.is_empty() {
                return Some(Err(BridgeRpcError {
                    code: "MissingRequiredArgument".into(),
                    message: "VoidSpacePlayerJump requires arguments".into(),
                    client_error: None,
                }));
            }
            Some(handle_void_space_player_jump(ctx, session, char_id, args).await)
        }

        ("voidSpaceMgr", "VoidSpaceEndGateActivation") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let cur_sys = match session.solar_system_id {
                Some(s) => s,
                None => return Some(Err(err_no_solar_system())),
            };
            if cur_sys != VOID_SPACE_SYSTEM_ID {
                return Some(Err(BridgeRpcError::user_error("NotInVoidSpace")));
            }
            Some(handle_void_space_end_gate_activation(ctx, session, char_id, args).await)
        }

        _ => None,
    }
}

async fn ensure_abyssal_space_ready(
    ctx: &ServerContext,
    ship_id: i64,
    char_id: i64,
    cur_sys: SolarSystemId,
    target_sys: SolarSystemId,
    wake_reason: crate::system_actor::SessionArrivalWakeReason,
    op: &'static str,
) -> Result<crate::system_actor::SystemHandle, BridgeRpcError> {
    match ctx
        .systems
        .wake_for_session_arrival_async(target_sys, wake_reason)
        .await
    {
        Ok(h) => Ok(h),
        Err(err) => {
            if let Some(h) = ctx.systems.get_handle(target_sys) {
                return Ok(h);
            }
            tracing::warn!(system_id = target_sys, error = ?err, "Failed waking Abyssal solar system");
            Err(BridgeRpcError::ship_not_in_space(
                ship_id,
                Some(char_id),
                Some(cur_sys),
                op,
                format!("Abyssal solar system {target_sys} failed to activate"),
            ))
        }
    }
}

fn refund_consumed_filament(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    consumed: &ConsumedAbyssalFilament,
) {
    let _ = ctx.db.add_or_stack_item(
        char_id,
        ship_id,
        eve_db::InventoryFlag::Cargo,
        consumed.filament_type_id,
        i64::from(consumed.max_ships),
    );
}

async fn activate_trace(
    ctx: &ServerContext,
    session: &mut SessionState,
    char_id: i64,
    trace: crate::services::pve_special_sites::AbyssalTraceRecord,
) -> Result<PyRep, BridgeRpcError> {
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(err_ship_docked("Cannot activate Abyssal entrance gate while docked"));
    }
    let cur_sys = session.solar_system_id.ok_or_else(err_no_solar_system)?;
    let ship_id = session.ship_id.ok_or_else(err_no_active_ship)?;

    crate::sp6_lifecycle::require_ship_ready_for_filament_jump(ctx, char_id, ship_id, cur_sys)?;

    if trace.origin_solar_system_id != cur_sys {
        return Err(BridgeRpcError {
            code: "WrongSolarSystem".into(),
            message: "Abyssal entrance gate is located in another solar system".into(),
            client_error: None,
        });
    }

    let now_u = ctx.now_unix();
    let fallback_ttl = if trace.pocket_id.is_some() {
        1_200
    } else {
        crate::services::pve_special_sites_abyssal::UNENTERED_GATE_LIFETIME_SEC
    };
    if (trace.expires_at_sec > 0 && now_u >= trace.expires_at_sec)
        || (trace.expires_at_sec == 0
            && trace.created_unix > 0
            && now_u >= trace.created_unix + fallback_ttl)
    {
        with_abyssal_state(ctx, |st| {
            st.traces.remove(&trace.trace_ball_id);
        });
        if let Some(h) = ctx.systems.get_handle(cur_sys) {
            h.try_remove_ball(trace.trace_ball_id);
        }
        return Err(BridgeRpcError {
            code: "TraceExpired".into(),
            message: "Abyssal entrance trace has expired and collapsed".into(),
            client_error: None,
        });
    }

    let sys_handle_opt = ctx.systems.get_handle(cur_sys);
    if let Some(sys_handle) = sys_handle_opt.as_ref() {
        if let Ok(Some(cs)) = sys_handle.get_combat_state(ship_id).await {
            if cs.is_cloaked {
                return Err(BridgeRpcError {
                    code: "ShipIsCloaked".into(),
                    message: "Cannot activate Abyssal entrance trace while cloaked".into(),
                    client_error: None,
                });
            }
            if cs.is_tethered {
                return Err(BridgeRpcError {
                    code: "ShipIsTethered".into(),
                    message: "Cannot activate Abyssal entrance trace while tethered".into(),
                    client_error: None,
                });
            }
        }
    }
    let ship_ball_opt = match sys_handle_opt.as_ref() {
        Some(sys_handle) => sys_handle.get_ball_snapshot(ship_id).await.ok().flatten(),
        None => None,
    };
    let ship_pos = if let Some((_, ball)) = ship_ball_opt {
        ball.position
    } else {
        let p = ctx.db.with_snapshot(|snap| {
            snap.item_positions
                .get(&ship_id)
                .copied()
                .unwrap_or([0.0, 0.0, 0.0])
        });
        DVec3::from_array(p)
    };
    let trace_pos = DVec3::from_array(trace.position);
    let dist = ship_pos.distance(trace_pos);
    if dist > 2500.0 {
        return Err(BridgeRpcError {
            code: "OutOfRange".into(),
            message: format!("Ship is too far from Abyssal entrance gate ({dist:.1}m > 2500.0m)"),
            client_error: None,
        });
    }

    let eff_cap = if trace.max_ships == 0 { 1 } else { trace.max_ships };
    let (_, _, hull_cap) = validate_abyssal_hull_and_capacity(ctx, ship_id)?;
    if hull_cap != eff_cap {
        return Err(BridgeRpcError {
            code: "DisallowedShipType".into(),
            message: format!(
                "Trace requires ship class capacity {eff_cap}, but activating ship has capacity {hull_cap}"
            ),
            client_error: None,
        });
    }
    if eff_cap == 1 {
        if char_id != trace.char_id {
            return Err(BridgeRpcError {
                code: "AccessDenied".into(),
                message: "Solo Cruiser Abyssal trace may only be entered by its creator".into(),
                client_error: None,
            });
        }
    } else {
        let caller_fleet_id =
            crate::services::fleet_social::fleet_social_notify::character_active_fleet_id(ctx, char_id);
        let Some(caller_fid) = caller_fleet_id else {
            return Err(BridgeRpcError {
                code: "NotInFleet".into(),
                message: "Frigate and destroyer Abyssal traces can be activated only by fleet members".into(),
                client_error: None,
            });
        };
        if let Some(bound_fid) = trace.fleet_id {
            if caller_fid != bound_fid {
                return Err(BridgeRpcError {
                    code: "AccessDenied".into(),
                    message: "Caller is not in the fleet that opened this Abyssal trace".into(),
                    client_error: None,
                });
            }
        } else if char_id != trace.char_id && !is_in_trace_fleet(ctx, char_id, trace.char_id) {
            return Err(BridgeRpcError {
                code: "AccessDenied".into(),
                message: "Caller is neither the trace owner nor in the owner's fleet".into(),
                client_error: None,
            });
        }
    }

    let (tier, _weather) =
        crate::services::pve_special_sites::classify_abyssal_filament(trace.filament_type_id)
            .unwrap_or((1, crate::services::pve_special_sites::AbyssalWeatherKind::Electrical));
    let origin_sec = ctx
        .sde
        .solar_systems
        .get(&cur_sys)
        .map(|s| s.security_status)
        .unwrap_or(0.9);
    let gives_suspect =
        crate::services::pve_special_sites_abyssal::evaluate_highsec_abyssal_tier_policy(
            origin_sec, tier,
        )?;
    let abyss_handle = ensure_abyssal_space_ready(
        ctx,
        ship_id,
        char_id,
        cur_sys,
        ABYSSAL_SPACE_SYSTEM_ID,
        crate::system_actor::SessionArrivalWakeReason::Jump,
        "abyssal_trace_activate",
    )
    .await?;

    let entry_check = with_abyssal_state(ctx, |st| {
        if let Some(t) = st.traces.get_mut(&trace.trace_ball_id) {
            if t.entered_char_ids.contains(&char_id) {
                return Err(BridgeRpcError {
                    code: "TraceAlreadyEntered".into(),
                    message: "Pilot has already entered this Abyssal entrance trace".into(),
                    client_error: None,
                });
            }
            if t.entered_char_ids.len() >= eff_cap as usize {
                return Err(BridgeRpcError {
                    code: "TraceShipLimitReached".into(),
                    message: format!(
                        "Abyssal trace ship limit ({eff_cap}) reached for this hull class"
                    ),
                    client_error: None,
                });
            }
            t.entered_char_ids.push(char_id);
        }
        Ok(())
    });
    entry_check?;
    let (const_id, reg_id) = match ctx
        .db
        .transition_character_solar_system_if_at(char_id, cur_sys, ABYSSAL_SPACE_SYSTEM_ID, &ctx.sde)
    {
        Ok(ch) => (ch.constellation_id, ch.region_id),
        Err(e) => {
            with_abyssal_state(ctx, |st| {
                if let Some(t) = st.traces.get_mut(&trace.trace_ball_id) {
                    t.entered_char_ids.retain(|&c| c != char_id);
                }
            });
            return Err(BridgeRpcError {
                code: "SystemTransitionFailed".into(),
                message: e.to_string(),
                client_error: None,
            });
        }
    };

    if let Some(sys_handle) = sys_handle_opt.as_ref() {
        if let Ok(Some((_, ball))) = sys_handle.get_ball_snapshot(ship_id).await {
            ctx.db.with_mut_snapshot(|snap| {
                snap.item_positions
                    .insert(ship_id, [ball.position.x, ball.position.y, ball.position.z]);
            });
        }
    }

    let entry_now = ctx.now_unix();
    let (pocket_id, room1_npcs) =
        crate::services::pve_special_sites_abyssal::enter_abyssal_pocket_with_trace(
            ctx,
            session,
            char_id,
            trace.filament_type_id,
            tier,
            cur_sys,
            Some(trace.trace_ball_id),
        )
        .await;
    if pocket_id <= 0 {
        let _ = ctx.db.transition_character_solar_system_if_at(
            char_id,
            ABYSSAL_SPACE_SYSTEM_ID,
            cur_sys,
            &ctx.sde,
        );
        with_abyssal_state(ctx, |st| {
            if let Some(t) = st.traces.get_mut(&trace.trace_ball_id) {
                t.entered_char_ids.retain(|&c| c != char_id);
            }
        });
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(cur_sys),
            "abyssal_trace_activate",
            format!("Abyssal solar system {ABYSSAL_SPACE_SYSTEM_ID} failed to activate"),
        ));
    }
    let remaining_sec = read_abyssal_state(ctx, |st| {
        st.pockets
            .get(&char_id)
            .map(|p| {
                if p.fleet_ship_ids.len() <= 1 {
                    1_200
                } else {
                    p.collapse_at_sec.saturating_sub(entry_now).min(1_200) as i64
                }
            })
            .unwrap_or(1_200)
    });

    if let Some(sys_handle) = sys_handle_opt.as_ref() {
        sys_handle.try_remove_ball(ship_id);
    }
    let abyss_handle = ctx
        .systems
        .get_handle(ABYSSAL_SPACE_SYSTEM_ID)
        .unwrap_or(abyss_handle);
    let ship_type = ctx
        .db
        .with_snapshot(|snap| snap.items.get(&ship_id).map(|i| i.type_id).unwrap_or(621));
    let mut cs = ctx.build_ship_combat_state(char_id, ship_id, ship_type);
    for r in cs.shield_resonance.iter_mut().chain(cs.armor_resonance.iter_mut()).chain(cs.structure_resonance.iter_mut()) {
        *r = r.clamp(0.0, 1.0);
    }
    cs.capacitor_recharge_time_ms = cs.capacitor_recharge_time_ms.max(1_000.0);
    let base = DVec3::from_array(pocket_grid_offset(ctx, pocket_id));
    let ball = crate::services::pve_abyssal_pylons::build_fitted_ship_space_ball(
        ctx,
        char_id,
        ship_id,
        ship_type,
        base + DVec3::new(0.0, 0.0, -50_000.0),
    );
    let slim_meta = ctx.build_ship_slim_meta(char_id, ship_type);
    let _ = abyss_handle.spawn_ball_with_meta(ball, cs, slim_meta).await;
    let _ = abyss_handle.push_set_state(ship_id).await;
    if read_abyssal_state(ctx, |st| {
        st.pockets
            .get(&char_id)
            .is_some_and(|p| p.rooms[0].cleared)
    }) {
        let r1_gate = 1_895_000_000 + pocket_id * 10 + 1;
        let _ = abyss_handle
            .emit_observer_destiny_event(
                ship_id,
                eve_destiny::DestinyEvent::SetBallInteractive {
                    ball_id: r1_gate,
                    is_interactive: true,
                },
            )
            .await;
    }
    let _ = (const_id, reg_id);
    let _ = entry_now;
    let _ = ctx.execute_session_transition_sync(
        Some(session),
        crate::router::SessionTransitionSpec::for_kind(
            char_id,
            crate::router::TransitionKind::Teleport {
                solar_system_id: ABYSSAL_SPACE_SYSTEM_ID,
                dock_id: None,
                ship_id: None,
            },
            "abyssal_entry",
        )
        .with_apply_db(false)
        .with_sync_local_chat(false)
        .with_emit_on_session_changed(false),
    );
    crate::services::map_service::record_solar_system_visit(ctx, char_id, ABYSSAL_SPACE_SYSTEM_ID);
    emit_abyssal_entry_notifications(ctx, char_id, pocket_id, tier, remaining_sec);

    Ok(PyRep::keyval([
        ("pocketID", PyRep::Integer(pocket_id)),
        ("solarSystemID", PyRep::Integer(ABYSSAL_SPACE_SYSTEM_ID as i64)),
        ("originSolarSystemID", PyRep::Integer(cur_sys as i64)),
        ("filamentTypeID", PyRep::Integer(trace.filament_type_id as i64)),
        ("tier", PyRep::Integer(tier as i64)),
        ("suspectFlagOnExit", PyRep::Bool(gives_suspect)),
        ("currentRoom", PyRep::Integer(1)),
        ("timerSeconds", PyRep::Integer(remaining_sec)),
        (
            "npcBallIDs",
            PyRep::List(room1_npcs.iter().map(|&id| PyRep::Integer(id)).collect()),
        ),
    ]))
}

async fn activate_inventory_filament(
    ctx: &ServerContext,
    session: &mut SessionState,
    char_id: i64,
    filament_arg: i64,
) -> Result<PyRep, BridgeRpcError> {
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(err_ship_docked("Cannot activate Abyssal filament while docked"));
    }
    let cur_sys = session.solar_system_id.ok_or_else(err_no_solar_system)?;
    let ship_id = session.ship_id.ok_or_else(err_no_active_ship)?;
    validate_abyssal_filaments_with_mode(ctx, char_id, ship_id, cur_sys, filament_arg, false)
        .await?;
    let abyss_handle = ensure_abyssal_space_ready(
        ctx,
        ship_id,
        char_id,
        cur_sys,
        ABYSSAL_SPACE_SYSTEM_ID,
        crate::system_actor::SessionArrivalWakeReason::Jump,
        "abyssal_filament_activate",
    )
    .await?;
    let consumed =
        validate_abyssal_filaments_with_mode(ctx, char_id, ship_id, cur_sys, filament_arg, true)
            .await?;
    let ConsumedAbyssalFilament {
        filament_type_id,
        tier,
        max_ships,
        origin_security_status: origin_sec,
        ship_position: ship_pos,
        opener_fleet_id,
        ..
    } = consumed;

    let (const_id, reg_id) = ctx
        .db
        .transition_character_solar_system_if_at(char_id, cur_sys, ABYSSAL_SPACE_SYSTEM_ID, &ctx.sde)
        .map(|ch| (ch.constellation_id, ch.region_id))
        .map_err(|e| {
            refund_consumed_filament(ctx, char_id, ship_id, &consumed);
            BridgeRpcError {
                code: "SystemTransitionFailed".into(),
                message: e.to_string(),
                client_error: None,
            }
        })?;

    let now_unix = ctx.now_unix();
    let origin_handle_opt = ctx.systems.get_handle(cur_sys);
    ctx.db.with_mut_snapshot(|snap| {
        snap.item_positions
            .insert(ship_id, [ship_pos.x, ship_pos.y, ship_pos.z]);
    });

    // Spawn scannable Abyssal Trace in the origin system so direct filament entry also leaves a real trace
    let trace_pos = ship_pos + DVec3::new(500.0, 0.0, 0.0);
    let trace_ball_id = with_abyssal_state(ctx, |st| {
        let tid = 1_897_000_000 + next_abyssal_seq(st);
        st.traces.insert(
            tid,
            AbyssalTraceRecord {
                trace_ball_id: tid,
                char_id,
                filament_type_id,
                origin_solar_system_id: cur_sys,
                position: [trace_pos.x, trace_pos.y, trace_pos.z],
                created_unix: now_unix,
                expires_at_sec: now_unix + 1_200,
                max_ships,
                entered_char_ids: vec![char_id],
                pocket_id: None,
                fleet_id: opener_fleet_id,
            },
        );
        tid
    });

    let (pocket_id, room1_npcs) =
        crate::services::pve_special_sites_abyssal::enter_abyssal_pocket_with_trace(
            ctx,
            session,
            char_id,
            filament_type_id,
            tier,
            cur_sys,
            Some(trace_ball_id),
        )
        .await;
    if pocket_id <= 0 {
        refund_consumed_filament(ctx, char_id, ship_id, &consumed);
        let _ = ctx.db.transition_character_solar_system_if_at(
            char_id,
            ABYSSAL_SPACE_SYSTEM_ID,
            cur_sys,
            &ctx.sde,
        );
        with_abyssal_state(ctx, |st| {
            st.traces.remove(&trace_ball_id);
        });
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(cur_sys),
            "abyssal_filament_activate",
            format!("Abyssal solar system {ABYSSAL_SPACE_SYSTEM_ID} failed to activate"),
        ));
    }

    if let Some(origin_handle) = origin_handle_opt {
        let _ = origin_handle
            .spawn_ball(make_site_npc_ball(
                trace_ball_id,
                ABYSSAL_TRACE_TYPE_ID,
                trace_pos,
            ))
            .await;
        origin_handle.try_remove_ball(ship_id);
    }
    let abyss_handle = ctx
        .systems
        .get_handle(ABYSSAL_SPACE_SYSTEM_ID)
        .unwrap_or(abyss_handle);
    let ship_type = ctx
        .db
        .with_snapshot(|snap| snap.items.get(&ship_id).map(|i| i.type_id).unwrap_or(621));
    let mut cs = ctx.build_ship_combat_state(char_id, ship_id, ship_type);
    for r in cs.shield_resonance.iter_mut().chain(cs.armor_resonance.iter_mut()).chain(cs.structure_resonance.iter_mut()) {
        *r = r.clamp(0.0, 1.0);
    }
    cs.capacitor_recharge_time_ms = cs.capacitor_recharge_time_ms.max(1_000.0);
    let base = DVec3::from_array(pocket_grid_offset(ctx, pocket_id));
    let ball = crate::services::pve_abyssal_pylons::build_fitted_ship_space_ball(
        ctx,
        char_id,
        ship_id,
        ship_type,
        base + DVec3::new(0.0, 0.0, -50_000.0),
    );
    let slim_meta = ctx.build_ship_slim_meta(char_id, ship_type);
    let _ = abyss_handle.spawn_ball_with_meta(ball, cs, slim_meta).await;
    let _ = abyss_handle.push_set_state(ship_id).await;
    if read_abyssal_state(ctx, |st| {
        st.pockets
            .get(&char_id)
            .is_some_and(|p| p.rooms[0].cleared)
    }) {
        let r1_gate = 1_895_000_000 + pocket_id * 10 + 1;
        let _ = abyss_handle
            .emit_observer_destiny_event(
                ship_id,
                eve_destiny::DestinyEvent::SetBallInteractive {
                    ball_id: r1_gate,
                    is_interactive: true,
                },
            )
            .await;
    }
    let _ = (const_id, reg_id);
    let _ = now_unix;
    let _ = ctx.execute_session_transition_sync(
        Some(session),
        crate::router::SessionTransitionSpec::for_kind(
            char_id,
            crate::router::TransitionKind::Teleport {
                solar_system_id: ABYSSAL_SPACE_SYSTEM_ID,
                dock_id: None,
                ship_id: None,
            },
            "abyssal_entry",
        )
        .with_apply_db(false)
        .with_sync_local_chat(false)
        .with_emit_on_session_changed(false),
    );
    crate::services::map_service::record_solar_system_visit(ctx, char_id, ABYSSAL_SPACE_SYSTEM_ID);
    emit_abyssal_entry_notifications(ctx, char_id, pocket_id, tier, 1_200);
    if tier == 0 {
        crate::quasar_gateway::isolate_side_effect("abyssal_void_mgr.career_enter_tier0", || {
            crate::services::quasar_career_goals::record_career_sub_kind(
                ctx,
                char_id,
                "abyssal",
                Some("enter_tier0"),
                1,
            );
        });
    }
    let gives_suspect =
        crate::services::pve_special_sites_abyssal::evaluate_highsec_abyssal_tier_policy(
            origin_sec, tier,
        )
        .unwrap_or(false);

    Ok(PyRep::keyval([
        ("pocketID", PyRep::Integer(pocket_id)),
        ("solarSystemID", PyRep::Integer(ABYSSAL_SPACE_SYSTEM_ID as i64)),
        ("originSolarSystemID", PyRep::Integer(cur_sys as i64)),
        ("filamentTypeID", PyRep::Integer(filament_type_id as i64)),
        ("tier", PyRep::Integer(tier as i64)),
        ("suspectFlagOnExit", PyRep::Bool(gives_suspect)),
        ("currentRoom", PyRep::Integer(1)),
        ("timerSeconds", PyRep::Integer(1_200)),
        ("traceBallID", PyRep::Integer(trace_ball_id)),
        (
            "npcBallIDs",
            PyRep::List(room1_npcs.iter().map(|&id| PyRep::Integer(id)).collect()),
        ),
    ]))
}

fn emit_abyssal_entry_notifications(
    ctx: &ServerContext,
    char_id: i64,
    pocket_id: i64,
    tier: u8,
    remaining_sec: i64,
) {
    // Deterministic room and nebula graphic IDs per Abyssal weather/tier (`abyss/common/constants.pyj`).
    let client_data = PyRep::Dict(vec![
        (PyRep::String("content_id".into()), PyRep::Integer(pocket_id)),
        (PyRep::String("nebula_graphic_id".into()), PyRep::Integer(22_041 + tier as i64)),
        (PyRep::String("difficulty_tier".into()), PyRep::Integer(tier as i64)),
        (PyRep::String("location_id".into()), PyRep::Integer(1)),
        (PyRep::String("rooms_completed".into()), PyRep::Integer(0)),
    ]);
    ctx.emit_typed(
        crate::router::NotificationTarget::Character(char_id),
        OnAbyssalLocationEntered { client_data },
    );
    let collapse_at_unix = read_abyssal_state(ctx, |st| {
        st.pockets
            .get(&char_id)
            .filter(|p| p.collapse_at_sec > 0)
            .map(|p| p.collapse_at_sec)
    })
    .unwrap_or_else(|| ctx.now_unix().saturating_add(remaining_sec.max(1) as u64));
    let end_ft = ctx.virtual_unix_expiry_to_sim_filetime_for_system(
        Some(ABYSSAL_SPACE_SYSTEM_ID),
        collapse_at_unix,
    );
    ctx.emit_typed(
        crate::router::NotificationTarget::Character(char_id),
        OnAddExpiryDurationForAbyssalContent { end_time: end_ft },
    );
}

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};

pub(crate) fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(handle(ctx, session, service, method, args, kwargs))
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("abyssalMgr", "AbyssalEntranceDeployment", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("abyssalMgr", "AbyssalEntranceGateActivation", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("abyssalMgr", "AbyssalGateActivation", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("abyssalMgr", "AbyssalEndGateActivation", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("abyssalMgr", "ClientIsReady", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("voidSpaceMgr", "ClientIsReady", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("voidSpaceMgr", "VoidSpacePlayerJump", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("voidSpaceMgr", "VoidSpaceEndGateActivation", RpcDispatchHandler::Async(dispatch_rpc)),
];

#[cfg(test)]
#[path = "abyssal_void_mgr_tests.rs"]
mod abyssal_void_mgr_tests;

