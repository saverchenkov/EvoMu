//! `pvp_filament_arena` — Proving Grounds multi-team / FFA match resolution, spatial arena isolation,
//! multi-tick player-ship destruction hooks, and `AbyssalPVPEndGateActivation` extraction.

#![forbid(unsafe_code)]

use crate::router::cache_notifications::NotificationTarget;
use crate::router::ServerContext;
use crate::system_actor::post_unlock::{execute_post_unlock_ops_for_standalone, PostUnlockOps};
pub use crate::system_actor::space_hazard_actor_ops::{
    are_opposing_in_match, credit_proving_grounds_match_rewards_in_snap, effective_match_teams,
    match_contains_char, notify_pvp_stats_for_pilots_in_db, PROVING_ARENA_BOUNDARY_RADIUS_M,
    PROVING_ARENA_DURATION_SECS, PROVING_HAZARD_BASE_DPS, PROVING_HAZARD_RAMP_PER_TICK,
    PROVING_LOSS_POINTS, PROVING_WIN_POINTS,
};
#[allow(unused_imports)]
pub(crate) use crate::system_actor::space_hazard_actor_ops::{
    apply_proving_arena_tick_in_snap, emit_proving_arena_post_commit,
    step_proving_grounds_arena_hazards_in_ballpark_for_tick_collecting,
    step_proving_grounds_arena_hazards_in_ballpark_with_options, ProvingArenaElimination,
    ProvingArenaPostCommit, ProvingArenaTickDbOp,
};
use eve_db::lock_rank::AnyRwLock;
use crate::services::pve_abyssal_hazards::resolve_character_home_station_and_system;
use crate::services::pvp_filament_mgr::{
    build_character_statistics_dict_for_event, build_leaderboard_rows_dict_for_event,
    load_pvp_store, lookup_sde_event_ids, save_pvp_store,
};
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use glam::DVec3;

/// V24 Proving Grounds matchmaking wait time (`pvpFilaments/common/constants.pyj`: `ABYSSAL_PVP_WAIT_TIME = 15 * MIN` = `900` s).
pub const ABYSSAL_PVP_WAIT_TIME_SEC: u64 = 900;
/// V24 Proving Grounds timer seconds (`pvpFilaments/common/constants.pyj`: `ABYSSAL_PVP_TIMER_SECONDS = 918`).
pub const ABYSSAL_PVP_TIMER_SECONDS: u64 = 918;
/// V24 Proving Grounds shrinking-area overlap time (`pvpFilaments/common/constants.pyj`: `ABYSSAL_PVP_OVERLAP_TIME = 480000` ms).
pub const ABYSSAL_PVP_OVERLAP_TIME_MS: u64 = 480_000;
/// V24 Proving Grounds shrinking-area final radius (`pvpFilaments/common/constants.pyj`: `ABYSSAL_PVP_SHRINKING_AREA_FINAL_RADIUS = 10000` m).
pub const ABYSSAL_PVP_SHRINKING_AREA_FINAL_RADIUS_M: f64 = 10_000.0;
/// V24 Proving Grounds filament jump delay (`pvpFilaments/common/constants.pyj`: `JUMP_DELAY_MSECS = 4000` ms).
pub const ABYSSAL_PVP_JUMP_DELAY_MS: u64 = 4_000;
/// V24 Crimewatch timer type for Proving Grounds expiration (`crimewatchTimers.pyj::TimerType::AbyssalPvpExpiration = 14`).
pub const TIMER_TYPE_ABYSSAL_PVP_EXPIRATION: i64 = 14;

/// Applies a Proving Grounds kill inside `snap`, advancing team elimination and concluding the match
/// only when at most one team has surviving (non-eliminated) pilots.
pub fn record_proving_grounds_combat_result_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    sde_opt: Option<&eve_sde::SdeRegistry>,
    winner_char_id: i64,
    loser_char_id: i64,
    damage_done: f64,
    _now_unix: u64,
) -> Result<(i64, Vec<i64>), BridgeRpcError> {
    if winner_char_id == loser_char_id {
        return Err(BridgeRpcError {
            code: "InvalidArgument".into(),
            message: "Winner and loser must be distinct characters".into(),
            client_error: None,
        });
    }
    let mut store = load_pvp_store(snap);
    let active_mid = store
        .active_matches
        .values()
        .find(|m| m.active && are_opposing_in_match(&store, m, winner_char_id, loser_char_id))
        .map(|m| m.match_id);
    let both_queued =
        store.queue.contains_key(&winner_char_id) && store.queue.contains_key(&loser_char_id);

    if active_mid.is_none() && !both_queued {
        return Err(BridgeRpcError {
            code: "NotInPvpQueue".into(),
            message: "Both combatants must be queued in Proving Grounds or in an active match".into(),
            client_error: None,
        });
    }

    let mut affected_pilots = vec![winner_char_id, loser_char_id];
    let mut reward_winners: Option<(u32, Vec<i64>)> = None;
    let matched_event_id = if let Some(mid) = active_mid {
        let teams = store
            .active_matches
            .get(&mid)
            .map(|m| effective_match_teams(&store, m))
            .unwrap_or_default();
        let ev_id = store
            .active_matches
            .get(&mid)
            .map(|m| m.event_id)
            .unwrap_or(171);

        let elim = store.match_eliminated.entry(mid).or_default();
        elim.insert(loser_char_id);

        // Credit individual kill + damage to the killer immediately
        let wk = store.stats.entry(winner_char_id).or_insert((0, 0, 0, 0, 0.0));
        wk.3 += 1;
        wk.4 += damage_done;
        let ewk = store
            .event_stats
            .entry(ev_id)
            .or_default()
            .entry(winner_char_id)
            .or_insert((0, 0, 0, 0, 0.0));
        ewk.3 += 1;
        ewk.4 += damage_done;

        let surviving_team_indices: Vec<usize> = teams
            .iter()
            .enumerate()
            .filter_map(|(idx, t)| {
                t.iter()
                    .any(|&cid| !elim.contains(&cid))
                    .then_some(idx)
            })
            .collect();

        if surviving_team_indices.len() <= 1 {
            let win_team_idx = surviving_team_indices
                .first()
                .copied()
                .or_else(|| teams.iter().position(|t| t.contains(&winner_char_id)))
                .unwrap_or(0);
            if let Some(m) = store.active_matches.get_mut(&mid) {
                m.active = false;
                m.winner_char_id = Some(winner_char_id);
            }
            let fil_tid = store.match_filament_types.get(&mid).copied().unwrap_or(0);
            if let Some(w_team) = teams.get(win_team_idx) {
                reward_winners = Some((fil_tid, w_team.clone()));
            }
            for (t_idx, team) in teams.iter().enumerate() {
                for &cid in team {
                    store.queue.remove(&cid);
                    if !affected_pilots.contains(&cid) {
                        affected_pilots.push(cid);
                    }
                    if t_idx == win_team_idx {
                        let st = store.stats.entry(cid).or_insert((0, 0, 0, 0, 0.0));
                        st.0 += 1;
                        st.2 += PROVING_WIN_POINTS;
                        let est = store
                            .event_stats
                            .entry(ev_id)
                            .or_default()
                            .entry(cid)
                            .or_insert((0, 0, 0, 0, 0.0));
                        est.0 += 1;
                        est.2 += PROVING_WIN_POINTS;
                    } else {
                        let st = store.stats.entry(cid).or_insert((0, 0, 0, 0, 0.0));
                        st.1 += 1;
                        st.2 += PROVING_LOSS_POINTS;
                        let est = store
                            .event_stats
                            .entry(ev_id)
                            .or_default()
                            .entry(cid)
                            .or_insert((0, 0, 0, 0, 0.0));
                        est.1 += 1;
                        est.2 += PROVING_LOSS_POINTS;
                    }
                }
            }
        }
        ev_id
    } else {
        store.queue.remove(&winner_char_id);
        store.queue.remove(&loser_char_id);
        let ev_id = store.events.last().map(|e| e.event_id).unwrap_or(171);

        let w = store.stats.entry(winner_char_id).or_insert((0, 0, 0, 0, 0.0));
        w.0 += 1;
        w.2 += PROVING_WIN_POINTS;
        w.3 += 1;
        w.4 += damage_done;
        let l = store.stats.entry(loser_char_id).or_insert((0, 0, 0, 0, 0.0));
        l.1 += 1;
        l.2 += PROVING_LOSS_POINTS;

        let ev_stats = store.event_stats.entry(ev_id).or_default();
        let ew = ev_stats.entry(winner_char_id).or_insert((0, 0, 0, 0, 0.0));
        ew.0 += 1;
        ew.2 += PROVING_WIN_POINTS;
        ew.3 += 1;
        ew.4 += damage_done;
        let el = ev_stats.entry(loser_char_id).or_insert((0, 0, 0, 0, 0.0));
        el.1 += 1;
        el.2 += PROVING_LOSS_POINTS;
        ev_id
    };

    save_pvp_store(snap, &store);
    if let Some((fil_tid, winners)) = reward_winners {
        credit_proving_grounds_match_rewards_in_snap(snap, sde_opt, fil_tid, &winners);
    }
    Ok((matched_event_id, affected_pilots))
}

/// Standalone/test wrapper that executes collected post-unlock ops immediately (`assert_no_actor_locks_before_db_tx`).
pub fn step_proving_grounds_arena_hazards_in_ballpark(
    ballpark: &mut eve_destiny::Ballpark,
    sde_opt: Option<&eve_sde::SdeRegistry>,
    db_opt: Option<&std::sync::Arc<eve_db::WorldRepository>>,
    solar_system_id: eve_sde::SolarSystemId,
    pending_notifications_opt: Option<
        &dyn AnyRwLock<std::collections::HashMap<i64, Vec<crate::router::PendingMachoNotification>>>,
    >,
    notify_tx_opt: Option<
        &tokio::sync::broadcast::Sender<(i64, crate::router::PendingMachoNotification)>,
    >,
) -> Vec<i64> {
    let post_commit_slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let mut ops = PostUnlockOps::default();
    let destroyed = step_proving_grounds_arena_hazards_in_ballpark_with_options(
        ballpark,
        sde_opt,
        db_opt,
        solar_system_id,
        false,
        None,
        None,
        None,
        Some(post_commit_slot.clone()),
        &mut ops,
    );
    execute_post_unlock_ops_for_standalone(
        db_opt.map(|d| &**d),
        db_opt,
        sde_opt,
        ops,
        Some(ballpark),
        None,
    );
    if let (Some(db), Some(pc)) = (
        db_opt,
        post_commit_slot.lock().ok().and_then(|mut g| g.take()),
    ) {
        emit_proving_arena_post_commit(
            db,
            sde_opt,
            pending_notifications_opt,
            notify_tx_opt,
            pc,
        );
    }
    destroyed
}

#[cfg(test)]
pub(crate) fn step_proving_grounds_arena_hazards_in_ballpark_for_tick(
    ballpark: &mut eve_destiny::Ballpark,
    sde_opt: Option<&eve_sde::SdeRegistry>,
    db_opt: Option<&std::sync::Arc<eve_db::WorldRepository>>,
    solar_system_id: eve_sde::SolarSystemId,
    pending_notifications_opt: Option<
        &dyn AnyRwLock<std::collections::HashMap<i64, Vec<crate::router::PendingMachoNotification>>>,
    >,
    notify_tx_opt: Option<
        &tokio::sync::broadcast::Sender<(i64, crate::router::PendingMachoNotification)>,
    >,
) -> Vec<i64> {
    let post_commit_slot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let mut ops = PostUnlockOps::default();
    let destroyed = step_proving_grounds_arena_hazards_in_ballpark_with_options(
        ballpark,
        sde_opt,
        db_opt,
        solar_system_id,
        true,
        None,
        None,
        None,
        Some(post_commit_slot.clone()),
        &mut ops,
    );
    execute_post_unlock_ops_for_standalone(
        db_opt.map(|d| &**d),
        db_opt,
        sde_opt,
        ops,
        Some(ballpark),
        None,
    );
    if let (Some(db), Some(pc)) = (
        db_opt,
        post_commit_slot.lock().ok().and_then(|mut g| g.take()),
    ) {
        emit_proving_arena_post_commit(
            db,
            sde_opt,
            pending_notifications_opt,
            notify_tx_opt,
            pc,
        );
    }
    destroyed
}

pub fn notify_pvp_stats_for_pilots(ctx: &ServerContext, event_id: i64, pilots: &[i64]) {
    if pilots.is_empty() {
        return;
    }
    let (match_type_id, schedule_id, pilot_stats, leaderboard) = ctx.db.with_snapshot(|snap| {
        let store = load_pvp_store(snap);
        let (mt_id, sched_id) = store
            .events
            .iter()
            .find(|e| e.event_id == event_id)
            .map(|e| (e.match_type_id, e.schedule_id))
            .unwrap_or_else(|| lookup_sde_event_ids(&ctx.sde, event_id).unwrap_or((event_id, event_id)));
        let pstats: Vec<(i64, PyRep)> = pilots
            .iter()
            .map(|&cid| (cid, build_character_statistics_dict_for_event(&store, event_id, cid)))
            .collect();
        let lb = build_leaderboard_rows_dict_for_event(&store, event_id);
        (mt_id, sched_id, pstats, lb)
    });
    let lb_notif = PyRep::Dict(vec![
        (PyRep::String("eventID".into()), PyRep::Integer(event_id)),
        (PyRep::String("event_id".into()), PyRep::Integer(event_id)),
        (PyRep::String("matchTypeID".into()), PyRep::Integer(match_type_id)),
        (PyRep::String("scheduleID".into()), PyRep::Integer(schedule_id)),
        (PyRep::String("entries".into()), PyRep::List(leaderboard)),
    ]);
    for (cid, stats_rep) in pilot_stats {
        let stat_notif = PyRep::Dict(vec![
            (PyRep::String("eventID".into()), PyRep::Integer(event_id)),
            (PyRep::String("event_id".into()), PyRep::Integer(event_id)),
            (PyRep::String("matchTypeID".into()), PyRep::Integer(match_type_id)),
            (PyRep::String("scheduleID".into()), PyRep::Integer(schedule_id)),
            (PyRep::String("statistics".into()), stats_rep),
        ]);
        ctx.emit_typed(
            NotificationTarget::Character(cid),
            crate::router::notify_registry::OnPVPFilamentsCharacterStatistics {
                info: stat_notif,
            },
        );
        ctx.emit_typed(
            NotificationTarget::Character(cid),
            crate::router::notify_registry::OnPVPFilamentsLeaderboard {
                info: lb_notif.clone(),
            },
        );
    }
}



#[allow(clippy::type_complexity)]
pub async fn spawn_matched_arena_instance(
    ctx: &ServerContext,
    session: &mut SessionState,
    mid: i64,
    end_gate_id: i64,
    arena_offset: [f64; 3],
    teams: Vec<Vec<i64>>,
    participants: Vec<(i64, i64, u32)>,
) -> Result<(), BridgeRpcError> {
    let arena = ctx
        .systems
        .wake_for_session_arrival_async(
            32_000_001,
            crate::system_actor::SessionArrivalWakeReason::Jump,
        )
        .await
        .map_err(|e| {
            let msg = e.to_string();
            BridgeRpcError::with_client_error(
                "SystemUnavailable",
                msg.clone(),
                eve_proto::ClientError::CustomInfo(msg),
            )
        })?;
    spawn_matched_arena_instance_with_handle(
        ctx,
        session,
        arena,
        mid,
        end_gate_id,
        arena_offset,
        teams,
        participants,
    )
    .await;
    Ok(())
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub async fn spawn_matched_arena_instance_with_handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    arena: crate::system_actor::SystemHandle,
    mid: i64,
    end_gate_id: i64,
    arena_offset: [f64; 3],
    teams: Vec<Vec<i64>>,
    participants: Vec<(i64, i64, u32)>,
) {
    let cid = session.character_id.unwrap_or(0);
    let _ = ctx.execute_session_transition_sync(
        Some(session),
        crate::router::SessionTransitionSpec::for_kind(
            cid,
            crate::router::TransitionKind::Teleport {
                solar_system_id: 32_000_001,
                dock_id: None,
                ship_id: None,
            },
            "pvp_arena_entry",
        )
        .with_apply_db(false)
        .with_sync_local_chat(false)
        .with_emit_on_session_changed(false)
        .with_preserve_session_ship(true),
    );
    if session.solar_system_id != Some(32_000_001) {
        session.solar_system_id = Some(32_000_001);
        session.station_id = None;
        session.structure_id = None;
    }
    let center = DVec3::from_array(arena_offset);
    if arena.get_ball_snapshot(end_gate_id).await.ok().flatten().is_none() {
        let gate_ball = Ball {
            id: end_gate_id,
            type_id: 47459,
            position: center,
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 10_000_000.0,
            radius: 500.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        };
        let _ = arena.spawn_ball_with_combat(gate_ball, Default::default()).await;
    }

    let get_ball_physics = |ship_type_id: u32| -> (f64, f64, f64, f64) {
        ctx.sde
            .types
            .get(&ship_type_id)
            .map(|st| {
                let mv = st
                    .default_attributes
                    .get(&eve_sde::attr_ids::MAX_VELOCITY)
                    .copied()
                    .unwrap_or(250.0);
                let ag = st
                    .default_attributes
                    .get(&eve_sde::attr_ids::AGILITY)
                    .copied()
                    .unwrap_or(0.5);
                (st.mass, st.radius, ag, mv)
            })
            .unwrap_or((1_000_000.0, 50.0, 0.5, 250.0))
    };

    let num_teams = teams.len().max(2);
    for (pid, p_ship_id, p_origin_sys) in participants {
        ctx.invalidate_bound_objects_for_session_transition(
            pid,
            32_000_001,
            None,
            "filament_jump",
        );
        crate::services::map_service::record_solar_system_visit(ctx, pid, 32_000_001);
        let sess_rep = PyRep::keyval([
            ("charid", PyRep::Integer(pid)),
            ("solarsystemid2", PyRep::Integer(32_000_001)),
            ("solarsystemid", PyRep::Integer(32_000_001)),
            ("matchID", PyRep::Integer(mid)),
        ]);
        ctx.emit_typed(
            NotificationTarget::Character(pid),
            crate::router::notify_registry::OnSessionChanged {
                is_remote: false,
                session: sess_rep,
                change: PyRep::Dict(vec![(
                    PyRep::String("solarsystemid".into()),
                    PyRep::Tuple(vec![
                        PyRep::Integer(p_origin_sys as i64),
                        PyRep::Integer(32_000_001),
                    ]),
                )]),
            },
        );
        crate::sp6_lifecycle::abandon_drones_and_fighters_for_ship_sync(
            ctx,
            pid,
            p_ship_id,
            p_origin_sys,
        );
        if let Some(h) = ctx.systems.get_handle(p_origin_sys) {
            h.try_remove_ball(p_ship_id);
        }

        let p_ship_type = ctx
            .db
            .with_snapshot(|s| s.items.get(&p_ship_id).map(|i| i.type_id).unwrap_or(621));
        let (mass, radius, inertia, max_vel) = get_ball_physics(p_ship_type);
        let cs = ctx.build_ship_combat_state(pid, p_ship_id, p_ship_type);

        let (t_idx, m_idx) = teams
            .iter()
            .enumerate()
            .find_map(|(ti, t)| t.iter().position(|&c| c == pid).map(|mi| (ti, mi)))
            .unwrap_or((0, 0));
        let rel_pos = if num_teams == 2 {
            let x = if t_idx == 0 { -10_000.0 } else { 10_000.0 };
            DVec3::new(x, (m_idx as f64) * 2_000.0, 0.0)
        } else {
            let theta = std::f64::consts::TAU * (t_idx as f64) / (num_teams as f64);
            DVec3::new(
                10_000.0 * theta.cos(),
                10_000.0 * theta.sin() + (m_idx as f64) * 2_000.0,
                0.0,
            )
        };
        let ball = Ball {
            id: p_ship_id,
            type_id: p_ship_type,
            position: center + rel_pos,
            velocity: DVec3::ZERO,
            max_velocity: max_vel,
            inertia,
            mass,
            radius,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        };
        let _ = arena.spawn_ball_with_combat(ball, cs).await;
    }
}

pub async fn handle_pvp_end_gate_activation(
    ctx: &ServerContext,
    session: &mut SessionState,
    char_id: i64,
    args: &[PyRep],
    now_unix: u64,
) -> Result<PyRep, BridgeRpcError> {
    let gate_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);

    let (is_in_arena, active_ship_id) = ctx.db.with_snapshot(|snap| {
        let c = snap.characters.get(&char_id);
        let sys = session
            .solar_system_id
            .or_else(|| c.map(|c| c.solar_system_id))
            .unwrap_or(0);
        let ship = session
            .ship_id
            .or_else(|| c.map(|c| c.active_ship_id))
            .filter(|&s| s > 0);
        (sys == 32_000_001, ship)
    });

    if !is_in_arena {
        return Err(BridgeRpcError::user_error("NotInArena"));
    }

    let match_precheck = ctx.db.with_snapshot(|snap| {
        let store = load_pvp_store(snap);
        let fallback_sys = resolve_character_home_station_and_system(snap, &ctx.sde, char_id).1;
        store
            .active_matches
            .values()
            .filter(|m| {
                let is_eliminated = store
                    .match_eliminated
                    .get(&m.match_id)
                    .is_some_and(|e| e.contains(&char_id));
                m.arena_solar_system_id == 32_000_001
                    && match_contains_char(&store, m, char_id)
                    && !m.exited_pilots.contains(&char_id)
                    && !is_eliminated
                    && (m.active || m.winner_char_id.is_some())
            })
            .max_by_key(|m| m.match_id)
            .map(|m| {
                let on_winning_side = m.winner_char_id.is_some_and(|wcid| {
                    let teams = effective_match_teams(&store, m);
                    teams
                        .iter()
                        .find(|t| t.contains(&wcid))
                        .map_or(wcid == char_id, |t| t.contains(&char_id))
                });
                let osys = m.origin_systems.get(&char_id).copied().unwrap_or(fallback_sys);
                (
                    m.match_id,
                    m.end_gate_id,
                    m.winner_char_id,
                    on_winning_side,
                    m.started_unix,
                    osys,
                )
            })
    });

    let Some((mid, end_gate_id, winner_char_id, on_winning_side, m_started_unix, precheck_osys)) =
        match_precheck
    else {
        return Err(BridgeRpcError::user_error("NoActiveMatch"));
    };

    let match_timed_out = now_unix >= m_started_unix.saturating_add(PROVING_ARENA_DURATION_SECS);
    if winner_char_id.is_none() {
        let err_code = if match_timed_out {
            "ArenaCollapsed"
        } else {
            "MatchNotConcluded"
        };
        return Err(BridgeRpcError::user_error(err_code));
    }
    if !on_winning_side {
        return Err(BridgeRpcError::from_user_key(eve_proto::UserErrorKey::AccessDenied));
    }

    let target_gate_id = if end_gate_id > 0 { end_gate_id } else { 70_001 };
    if gate_id != target_gate_id {
        return Err(BridgeRpcError::user_error("TooFarFromGate"));
    }

    let arena_gate = if let Some(arena) = ctx.systems.get_handle(32_000_001) {
        arena
            .get_ball_snapshot(target_gate_id)
            .await
            .ok()
            .flatten()
            .map(|gb| (arena, gb))
    } else {
        None
    };
    let Some((arena, (_, gb))) = arena_gate else {
        return Err(BridgeRpcError::user_error("TooFarFromGate"));
    };
    let Some(sid) = active_ship_id else {
        return Err(BridgeRpcError::user_error("TooFarFromGate"));
    };
    let Some((_, sb)) = arena.get_ball_snapshot(sid).await.ok().flatten() else {
        return Err(BridgeRpcError::user_error("TooFarFromGate"));
    };
    if sb.position.distance(gb.position) > 50_000.0 {
        return Err(BridgeRpcError::user_error("TooFarFromGate"));
    }

    let origin_sys_handle = ctx
        .systems
        .wake_for_session_arrival_async(
            precheck_osys,
            crate::system_actor::SessionArrivalWakeReason::Jump,
        )
        .await
        .map_err(|e| {
            let msg = e.to_string();
            BridgeRpcError::with_client_error(
                "SystemUnavailable",
                msg.clone(),
                eve_proto::ClientError::CustomInfo(msg),
            )
        })?;

    let match_info = ctx.db.try_with_mut_snapshot(|snap| -> Result<_, BridgeRpcError> {
        let mut store = load_pvp_store(snap);
        store.queue.remove(&char_id);
        let fallback_sys = resolve_character_home_station_and_system(snap, &ctx.sde, char_id).1;
        let opos = store
            .origin_positions
            .get(&char_id)
            .copied()
            .unwrap_or([0.0, 0.0, 0.0]);
        let teams = store
            .active_matches
            .get(&mid)
            .map(|m| effective_match_teams(&store, m))
            .unwrap_or_default();
        let elim = store.match_eliminated.get(&mid).cloned().unwrap_or_default();

        let mut matched_entry = None;
        let mut cleanup_gate_id = None;
        if let Some(m) = store.active_matches.get_mut(&mid) {
            if !m.exited_pilots.contains(&char_id) {
                let osys = m.origin_systems.get(&char_id).copied().unwrap_or(fallback_sys);
                if osys != precheck_osys {
                    return Err(BridgeRpcError::with_client_error(
                        "SystemUnavailable",
                        "Origin solar system changed before exit".to_string(),
                        eve_proto::ClientError::CustomInfo(
                            "Origin solar system changed before exit".to_string(),
                        ),
                    ));
                }
                m.exited_pilots.insert(char_id);
                let all_done = teams
                    .iter()
                    .flatten()
                    .all(|cid| m.exited_pilots.contains(cid) || elim.contains(cid));
                if all_done {
                    m.active = false;
                    cleanup_gate_id = Some(target_gate_id);
                }
                matched_entry = Some((m.match_id, osys, opos));
            }
        }
        if cleanup_gate_id.is_some() {
            store.match_arena_offsets.remove(&mid);
        }
        let Some((mid, osys, opos)) = matched_entry else {
            save_pvp_store(snap, &store);
            return Ok(None);
        };
        let active_ship_id = snap
            .characters
            .get(&char_id)
            .map(|c| c.active_ship_id)
            .filter(|&s| s > 0);
        let _ = crate::router::apply_character_transition_in_snap(
            snap,
            &ctx.sde,
            char_id,
            crate::router::TransitionLocation::Space { solar_system_id: osys },
            active_ship_id,
            true,
            false,
        );
        if let Some(sid) = active_ship_id {
            snap.item_positions.insert(sid, opos);
        }
        save_pvp_store(snap, &store);
        Ok(Some((mid, osys, opos, active_ship_id, cleanup_gate_id)))
    })?;

    let Some((_mid, osys, opos, active_ship_id, cleanup_gate_id)) = match_info else {
        return Err(BridgeRpcError::user_error("NoActiveMatch"));
    };

    let _ = ctx.execute_session_transition_sync(
        Some(session),
        crate::router::SessionTransitionSpec::for_kind(
            char_id,
            crate::router::TransitionKind::Teleport {
                solar_system_id: osys,
                dock_id: None,
                ship_id: None,
            },
            "pvp_arena_exit",
        )
        .with_apply_db(false)
        .with_sync_local_chat(false)
        .with_emit_on_session_changed(false),
    );
    crate::services::map_service::record_solar_system_visit(ctx, char_id, osys);
    let cur_ship = active_ship_id.or(session.ship_id).unwrap_or(char_id);
    crate::sp6_lifecycle::abandon_drones_and_fighters_for_ship_sync(ctx, char_id, cur_ship, 32_000_001);
    arena.try_remove_ball(cur_ship);
    if let Some(gid) = cleanup_gate_id.filter(|&g| g > 70_001) {
        arena.try_remove_ball(gid);
    }
    {
        let mut cw = ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner());
        if let Some(st) = cw.states.get_mut(&char_id) {
            st.pvp_timer_until_unix = 0;
            st.weapon_timer_until_unix = 0;
        }
    }
    crate::sp6_lifecycle::with_mut_sp6_state(&ctx.db, |st| {
        st.pvp_timers_until.remove(&char_id);
        st.weapon_timers_until.remove(&char_id);
    });
    let ship_type = ctx
        .db
        .with_snapshot(|s| s.items.get(&cur_ship).map(|i| i.type_id).unwrap_or(621));
    let (mass, radius, inertia, max_vel) = ctx
        .sde
        .types
        .get(&ship_type)
        .map(|st| {
            let mv = st
                .default_attributes
                .get(&eve_sde::attr_ids::MAX_VELOCITY)
                .copied()
                .unwrap_or(250.0);
            let ag = st
                .default_attributes
                .get(&eve_sde::attr_ids::AGILITY)
                .copied()
                .unwrap_or(0.5);
            (st.mass, st.radius, ag, mv)
        })
        .unwrap_or((1_000_000.0, 50.0, 0.5, 250.0));
    let cs = ctx.build_ship_combat_state(char_id, cur_ship, ship_type);
    let ball = Ball {
        id: cur_ship,
        type_id: ship_type,
        position: DVec3::from_array(opos),
        velocity: DVec3::ZERO,
        max_velocity: max_vel,
        inertia,
        mass,
        radius,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    let _ = origin_sys_handle.spawn_ball_with_combat(ball, cs).await;

    let sess_rep = PyRep::keyval([
        ("charid", PyRep::Integer(char_id)),
        ("solarsystemid2", PyRep::Integer(osys as i64)),
        ("solarsystemid", PyRep::Integer(osys as i64)),
    ]);
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnSessionChanged {
            is_remote: false,
            session: sess_rep,
            change: PyRep::Dict(vec![(
                PyRep::String("solarsystemid".into()),
                PyRep::Tuple(vec![
                    PyRep::Integer(32_000_001),
                    PyRep::Integer(osys as i64),
                ]),
            )]),
        },
    );

    Ok(PyRep::keyval([
        ("gateID", PyRep::Integer(if gate_id > 0 { gate_id } else { target_gate_id })),
        ("activated", PyRep::Bool(true)),
        ("originSystemID", PyRep::Integer(osys as i64)),
    ]))
}

#[cfg(test)] #[path = "pvp_filament_arena_tests.rs"] mod pvp_filament_arena_tests;

