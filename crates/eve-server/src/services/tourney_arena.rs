//! `tourney_arena` — Tournament arena setup, match pairings query, and referee/competitor teleportation.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use crate::router::{NotificationTarget, ServerContext};
use crate::services::tourney_service::{
    check_referee_auth, extract_id, load_store, resolve_valid_home_station, TourneyStoreExt,
};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use glam::DVec3;

macro_rules! require_cid {
    ($session:expr) => {
        match $session.character_id {
            Some(id) if id > 0 => id,
            _ => {
                return Some(Err(BridgeRpcError {
                    code: "AuthenticationRequired".into(),
                    message: "Character authentication required for tourney operation".into(),
                    client_error: None,
                }))
            }
        }
    };
}

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(handle(ctx, session, service, method, args, kwargs))
}

pub const RPCS: &[RpcEntry] = &[
    rpc_entry("tourneyMgr", "GetPotentialMatches", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "GetTourneySetup", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "TeleportToArena", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "TeleportToStation", RpcDispatchHandler::Async(dispatch_rpc)),
];

pub async fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if service != "tourneyMgr" {
        return None;
    }

    match method {
        // parity: rpc:tourneyMgr.GetPotentialMatches
        "GetPotentialMatches" => {
            let _caller_cid = require_cid!(session);
            let tourney_id = extract_id(args, 0).unwrap_or(0);
            let matches_rep = ctx.db.with_snapshot(|snap| {
                let store = load_store(snap);
                let list: Vec<PyRep> = store
                    .matches
                    .values()
                    .filter(|m| tourney_id == 0 || m.tourney_id == tourney_id)
                    .map(|m| {
                        PyRep::Tuple(vec![
                            PyRep::Integer(m.match_id),
                            PyRep::String(m.red_team_name.clone()),
                            PyRep::String(m.blue_team_name.clone()),
                            PyRep::String(m.state.as_str().into()),
                        ])
                    })
                    .collect();
                PyRep::List(list)
            });
            Some(Ok(matches_rep))
        }

        // parity: rpc:tourneyMgr.GetTourneySetup
        // V24 `tournamentRefereeTools.pyj` ConstructLayout: `tournaments, tourneySystems, activeSystems =
        // tourneyMgr.GetTourneySetup()`; iterates `tournaments.iteritems()` as (tourneyID, name),
        // `tourneySystems.iteritems()` as (systemID, (combatBeacons, warpBubbles)) and resolves the system
        // label client-side via `cfg.evelocations`; `systemID in activeSystems` marks "IN USE".
        "GetTourneySetup" => {
            let _caller_cid = require_cid!(session);
            let in_sde = |sid: i64| u32::try_from(sid).ok().is_some_and(|s| ctx.sde.solar_systems.contains_key(&s));
            let rep = ctx.db.with_snapshot(|snap| {
                let store = load_store(snap);
                let tournaments: Vec<(PyRep, PyRep)> = store
                    .tournaments
                    .iter()
                    .map(|(id, name)| (PyRep::Integer(*id), PyRep::String(name.clone())))
                    .collect();
                let mut systems: std::collections::BTreeMap<i64, (Vec<i64>, Vec<i64>)> = store
                    .arena_systems
                    .iter()
                    .filter(|(sid, _)| in_sde(**sid))
                    .map(|(sid, a)| (*sid, (a.combat_beacons.clone(), a.warp_bubbles.clone())))
                    .collect();
                for m in store.matches.values().filter(|m| in_sde(m.solar_system_id)) {
                    systems.entry(m.solar_system_id).or_insert_with(|| (m.beacon_ids.clone(), Vec::new()));
                }
                let ids = |v: &[i64]| PyRep::List(v.iter().map(|&x| PyRep::Integer(x)).collect());
                let systems_rep = systems
                    .iter()
                    .map(|(sid, (beacons, bubbles))| (PyRep::Integer(*sid), PyRep::Tuple(vec![ids(beacons), ids(bubbles)])))
                    .collect();
                let mut active: Vec<i64> = store
                    .matches
                    .values()
                    .filter(|m| !matches!(m.state, crate::services::tourney_service::TourneyMatchState::Completed))
                    .map(|m| m.solar_system_id)
                    .collect();
                active.sort_unstable();
                active.dedup();
                PyRep::Tuple(vec![PyRep::Dict(tournaments), PyRep::Dict(systems_rep), ids(&active)])
            });
            Some(Ok(rep))
        }

        // parity: rpc:tourneyMgr.TeleportToArena
        "TeleportToArena" => {
            let caller_cid = require_cid!(session);
            let target_mid = extract_id(args, 0);
            let caller_sys = session.solar_system_id.map(|s| s as i64).or_else(|| {
                ctx.db.with_snapshot(|snap| snap.characters.get(&caller_cid).map(|c| c.solar_system_id as i64))
            });
            let mut arena_sys = caller_sys.unwrap_or(0);

            let auth_res = ctx.db.with_snapshot(|snap| {
                let store = load_store(snap);
                if let Some(m) = store.resolve_match(target_mid) {
                    check_referee_auth(session, caller_cid, m)?;
                    arena_sys = m.solar_system_id;
                    Ok(())
                } else if session.has_gm_role() {
                    if let Some(active_m) = store.resolve_match(None) {
                        arena_sys = active_m.solar_system_id;
                    }
                    Ok(())
                } else {
                    Err(BridgeRpcError {
                        code: "AccessDenied".into(),
                        message: "Caller is not an authorized tournament referee or GM".into(),
                        client_error: None,
                    })
                }
            });
            if let Err(e) = auth_res {
                return Some(Err(e));
            }
            if arena_sys <= 0 {
                return Some(Err(BridgeRpcError {
                    code: "InvalidLocation".into(),
                    message: "Caller location unknown and no arena match system available".into(),
                    client_error: None,
                }));
            }

            let sys_handle = match ctx
                .systems
                .wake_for_session_arrival_async(
                    arena_sys as u32,
                    crate::system_actor::SessionArrivalWakeReason::Jump,
                )
                .await
            {
                Ok(h) => h,
                Err(e) => {
                    let msg = e.to_string();
                    return Some(Err(BridgeRpcError::with_client_error(
                        "SystemUnavailable",
                        msg.clone(),
                        eve_proto::ClientError::CustomInfo(msg),
                    )));
                }
            };

            let mut old_sys = 0u32;
            let mut old_st = None;
            let mut ship_id = 0i64;
            let mut ship_type_id = 0u32;

            let update_res = ctx.db.try_with_mut_snapshot(|snap| {
                let ch = snap.characters.get_mut(&caller_cid).ok_or_else(|| BridgeRpcError {
                    code: "CharacterNotFound".into(),
                    message: "Character not found".into(),
                    client_error: None,
                })?;
                old_sys = ch.solar_system_id;
                old_st = ch.station_id;
                ship_id = ch.active_ship_id;
                let _ = crate::router::apply_character_transition_in_snap(
                    snap,
                    &ctx.sde,
                    caller_cid,
                    crate::router::TransitionLocation::Space { solar_system_id: arena_sys as u32 },
                    None,
                    false,
                    false,
                );

                if ship_id > 0 {
                    if let Some(ship_it) = snap.items.get_mut(&ship_id).filter(|it| it.owner_id == caller_cid) {
                        ship_it.location_id = arena_sys;
                        ship_it.flag = eve_db::InventoryFlag::None;
                        ship_it.version += 1;
                        ship_type_id = ship_it.type_id;
                    }
                }
                Ok(())
            });
            if let Err(e) = update_res {
                return Some(Err(e));
            }

            let _ = ctx.execute_session_transition_sync(
                Some(session),
                crate::router::SessionTransitionSpec::for_kind(
                    caller_cid,
                    crate::router::TransitionKind::Teleport {
                        solar_system_id: arena_sys as u32,
                        dock_id: None,
                        ship_id: None,
                    },
                    "tourney_arena",
                )
                .with_apply_db(false)
                .with_sync_local_chat(false)
                .with_invalidate_bounds(false)
                .with_emit_on_session_changed(false),
            );

            if ship_id > 0 && ship_type_id > 0 {
                if old_sys != arena_sys as u32 && old_sys > 0 {
                    if let Some(old_sys_handle) = ctx.systems.get_handle(old_sys) {
                        let _ = old_sys_handle.remove_ball(ship_id).await;
                    }
                }
                let ref_pos = DVec3::new(0.0, 10_000.0, 0.0);
                let (mass, radius, max_vel, inertia) = ctx.sde.types.get(&ship_type_id).map(|t| {
                    (if t.mass > 0.0 { t.mass } else { 1_200_000.0 }, if t.radius > 0.0 { t.radius } else { 80.0 }, t.default_attributes.get(&37).copied().unwrap_or(300.0), t.default_attributes.get(&70).copied().unwrap_or(2.5))
                }).unwrap_or((1_200_000.0, 80.0, 300.0, 2.5));
                let cs = ctx.build_ship_combat_state(caller_cid, ship_id, ship_type_id);
                let _ = sys_handle.spawn_ball_with_combat(
                    eve_destiny::Ball { id: ship_id, type_id: ship_type_id, position: ref_pos, velocity: DVec3::ZERO, max_velocity: max_vel, inertia, mass, radius, speed_fraction: 0.0, mode: eve_destiny::MovementMode::Stop },
                    cs,
                ).await;
            }

            ctx.invalidate_bound_objects_for_session_transition(
                caller_cid,
                arena_sys as u32,
                None,
                "tourney_teleport",
            );

            if old_sys != arena_sys as u32 || old_st.is_some() {
                let sess_rep = PyRep::keyval([
                    ("charid", PyRep::Integer(caller_cid)),
                    ("stationid", PyRep::None),
                    ("solarsystemid2", PyRep::Integer(arena_sys)),
                    ("solarsystemid", PyRep::Integer(arena_sys)),
                ]);
                ctx.emit_typed(
                    NotificationTarget::Character(caller_cid),
                    crate::router::notify_registry::OnSessionChanged {
                        is_remote: false,
                        session: sess_rep,
                        change: PyRep::Dict(vec![
                            (
                                PyRep::String("stationid".into()),
                                PyRep::Tuple(vec![old_st.map(PyRep::Integer).unwrap_or(PyRep::None), PyRep::None]),
                            ),
                            (
                                PyRep::String("solarsystemid".into()),
                                PyRep::Tuple(vec![PyRep::Integer(i64::from(old_sys)), PyRep::Integer(arena_sys)]),
                            ),
                        ]),
                    },
                );
                crate::services::notify_emitters_tournaments_anomalies::emit_enter_tournament_system(ctx, caller_cid);
            }

            Some(Ok(PyRep::Bool(true)))
        }

        // parity: rpc:tourneyMgr.TeleportToStation
        "TeleportToStation" => {
            let caller_cid = require_cid!(session);
            let target_mid = extract_id(args, 0);
            let mut transfer_info = None;

            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let store = load_store(snap);
                if let Some(m) = store.resolve_match(target_mid) {
                    check_referee_auth(session, caller_cid, m)?;
                } else if !session.has_gm_role() {
                    return Err(BridgeRpcError {
                        code: "AccessDenied".into(),
                        message: "Caller is not an authorized tournament referee or GM".into(),
                        client_error: None,
                    });
                }

                if let Some((old_sys, old_st, raw_home, ref_ship_id)) = snap
                    .characters
                    .get(&caller_cid)
                    .map(|ch| (ch.solar_system_id, ch.station_id, ch.home_station_id, ch.active_ship_id))
                {
                    let (home_st_id, home_sys) = resolve_valid_home_station(ctx, snap, raw_home, old_sys);
                    let _ = crate::router::apply_character_transition_in_snap(
                        snap,
                        &ctx.sde,
                        caller_cid,
                        crate::router::TransitionLocation::Station {
                            solar_system_id: Some(home_sys),
                            station_id: home_st_id,
                        },
                        None,
                        false,
                        false,
                    );
                    let mut valid_ref_ship = 0;
                    if ref_ship_id > 0 {
                        if let Some(ship_it) = snap.items.get_mut(&ref_ship_id).filter(|it| it.owner_id == caller_cid) {
                            ship_it.location_id = home_st_id;
                            ship_it.flag = eve_db::InventoryFlag::Hangar;
                            ship_it.version += 1;
                            valid_ref_ship = ship_it.item_id;
                        }
                    }
                    transfer_info = Some((old_sys, old_st, home_sys, home_st_id, valid_ref_ship));
                }
                Ok(PyRep::Bool(true))
            });

            if res.is_ok() {
                if let Some((old_sys, old_st, home_sys, home_st_id, ref_ship)) = transfer_info {
                    let _ = ctx.execute_session_transition_sync(
                        Some(session),
                        crate::router::SessionTransitionSpec::for_kind(
                            caller_cid,
                            crate::router::TransitionKind::Teleport {
                                solar_system_id: home_sys,
                                dock_id: Some((home_st_id, false)),
                                ship_id: None,
                            },
                            "tourney_return",
                        )
                        .with_apply_db(false)
                        .with_sync_local_chat(false)
                        .with_invalidate_bounds(false)
                        .with_emit_on_session_changed(false),
                    );
                    if ref_ship > 0 {
                        if let Some(sys_handle) = ctx.systems.get_handle(old_sys) {
                            let _ = sys_handle.remove_ball(ref_ship).await;
                        }
                    }
                    ctx.invalidate_bound_objects_for_session_transition(
                        caller_cid,
                        home_sys,
                        Some(home_st_id),
                        "dock",
                    );
                    let sess_rep = PyRep::keyval([
                        ("charid", PyRep::Integer(caller_cid)),
                        ("stationid", PyRep::Integer(home_st_id)),
                        ("solarsystemid2", PyRep::Integer(home_sys as i64)),
                        ("solarsystemid", PyRep::None),
                    ]);
                    ctx.emit_typed(
                        NotificationTarget::Character(caller_cid),
                        crate::router::notify_registry::OnSessionChanged {
                            is_remote: false,
                            session: sess_rep,
                            change: PyRep::Dict(vec![
                                (
                                    PyRep::String("stationid".into()),
                                    PyRep::Tuple(vec![old_st.map(PyRep::Integer).unwrap_or(PyRep::None), PyRep::Integer(home_st_id)]),
                                ),
                                (
                                    PyRep::String("solarsystemid".into()),
                                    PyRep::Tuple(vec![PyRep::Integer(i64::from(old_sys)), PyRep::None]),
                                ),
                                (
                                    PyRep::String("solarsystemid2".into()),
                                    PyRep::Tuple(vec![PyRep::Integer(i64::from(old_sys)), PyRep::Integer(i64::from(home_sys))]),
                                ),
                            ]),
                        },
                    );
                    crate::services::notify_emitters_tournaments_anomalies::emit_leave_tournament_system(ctx, caller_cid);
                }
            }

            Some(res)
        }

        _ => None,
    }
}

#[cfg(test)] #[path = "tourney_arena_tests.rs"] mod tourney_arena_tests;

