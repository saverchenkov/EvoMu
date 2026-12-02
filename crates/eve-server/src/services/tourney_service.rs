//! `tourney_service` — Tournament Manager (`tourneyMgr`).
//!
//! Handles Alliance Tournament and Arena matchmaking, pre-game pilot & ship validation,
//! ship bans, member list locks, countdown orchestration, referee overrides, and telemetry.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use crate::router::notify_registry::{OnSessionChanged, OnTournamentPerformBan};
use crate::router::ServerContext;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use glam::DVec3;

#[path = "tourney_common.rs"]
pub mod tourney_common;
pub use tourney_common::*;

#[path = "tourney_arena.rs"]
pub mod tourney_arena;

#[path = "tourney_return_ops.rs"]
mod tourney_return_ops;

macro_rules! require_cid {
    ($session:expr) => { match ServerContext::require_character($session) { Ok((_, cid)) => cid, Err(e) => return Some(Err(e)) } };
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
    rpc_entry("tourneyMgr", "AbortCountdown", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "AddPlayer", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "BanShip", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "BanShipType", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "CleanupGrid", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "CompletePregameChecks", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "CreateMatch", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "ExecuteMemberChange", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "FinalizeBans", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "GetActiveMatchForCamera", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "GetFancyDetails", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "GetMatchSystem", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "GetTeamMembers", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "IsOtherMatchInProgress", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "LockMemberList", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "UnlockMemberList", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "MatchCompleted", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "OverrideDroneRestrict", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "OverrideLockRestrict", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "OverrideMoveRestrict", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "OverrideWarpRestrict", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "OverrideError", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "OverrideFleetBossID", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "QueryShipList", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "RemovePlayer", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "RemoveSelfFromReferees", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "ResetMatch", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "ReturnAllPlayers", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "ReturnTeamPlayers", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "StartAutobanning", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "StartCountdown", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "TeleportPlayers", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "TeleportRefHome", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "UnBanShipType", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("tourneyMgr", "UpdateFleetDetails", RpcDispatchHandler::Async(dispatch_rpc)),
];

fn duplicate_match_id_err(match_id: i64) -> BridgeRpcError {
    BridgeRpcError {
        code: "DuplicateMatchID".into(),
        message: format!("Match ID {match_id} already exists"),
        client_error: None,
    }
}

fn validate_match_solar_system_id(
    ctx: &ServerContext,
    sys_id: i64,
) -> Result<u32, BridgeRpcError> {
    u32::try_from(sys_id)
        .ok()
        .filter(|sid| ctx.sde.solar_systems.contains_key(sid))
        .ok_or_else(|| {
            let msg = format!("Invalid tournament match solar system ID {sys_id}");
            BridgeRpcError::with_client_error(
                "InvalidSolarSystemID",
                msg.clone(),
                eve_proto::ClientError::CustomInfo(msg),
            )
        })
}

async fn wake_tourney_match_system(
    ctx: &ServerContext,
    match_sys_id: i64,
    match_id: Option<i64>,
    method: &str,
) -> Result<crate::system_actor::SystemHandle, BridgeRpcError> {
    let sys_u32 = validate_match_solar_system_id(ctx, match_sys_id)?;
    ctx.systems
        .wake_for_gm_command_async(sys_u32, method)
        .await
        .map_err(|err| {
            tracing::warn!(
                solar_system_id = match_sys_id,
                ?match_id,
                %err,
                "{method} failed to wake match solar system"
            );
            let msg = format!("Failed to activate match solar system {match_sys_id}: {err}");
            BridgeRpcError::with_client_error(
                "SystemTransitionFailed",
                msg.clone(),
                eve_proto::ClientError::CustomInfo(msg),
            )
        })
}

fn validate_teleport_team_and_system(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    m: &TourneyMatch,
    session: &SessionState,
    caller_cid: i64,
    which_team: i64,
) -> Result<(Vec<TourneyPilot>, u32), BridgeRpcError> {
    check_referee_auth(session, caller_cid, m)?;
    let refreshed: Vec<TourneyPilot> = (if which_team == 0 {
        &m.red_players
    } else {
        &m.blue_players
    })
    .iter()
    .map(|p| {
        let rp = resolve_pilot(ctx, snap, p.character_id);
        if rp.ship_id > 0 { rp } else { p.clone() }
    })
    .collect();
    for p in &refreshed {
        if is_ship_type_banned(m, p.ship_type_id) {
            return Err(BridgeRpcError {
                code: "TourneyShipTypeBanned".into(),
                message: format!("Ship type {} is banned in this tournament match", p.ship_type_id),
                client_error: None,
            });
        }
    }
    let team_pts: i64 = refreshed.iter().map(|p| p.points).sum();
    if m.max_points > 0 && team_pts > m.max_points {
        return Err(BridgeRpcError {
            code: "TourneyMaxPointsExceeded".into(),
            message: format!("Team point total {team_pts} exceeds match max_points {}", m.max_points),
            client_error: None,
        });
    }
    let match_sys_u32 = validate_match_solar_system_id(ctx, m.solar_system_id)?;
    Ok((refreshed, match_sys_u32))
}

pub async fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if service != "tourneyMgr" {
        return None;
    }

    let solarsystem_id = session
        .solar_system_id
        .map(|s| s as i64)
        .or_else(|| {
            session.character_id.and_then(|cid| {
                ctx.db
                    .with_snapshot(|snap| snap.characters.get(&cid).map(|c| c.solar_system_id as i64))
            })
        })
        .unwrap_or(0);
    let now_unix = ctx.now_unix();

    let res = match (service, method) {
        ("tourneyMgr", "AbortCountdown") => {
            let caller_cid = require_cid!(session);
            let target_match_id = extract_id(args, 0);
            let mut notify_info = None;
            let r = ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_match_id)?;
                check_referee_auth(session, caller_cid, m)?;
                let changed = m.state == TourneyMatchState::Countdown;
                m.countdown_active = false;
                if changed {
                    m.state = TourneyMatchState::Setup;
                    let r_ids: Vec<i64> = m.red_players.iter().map(|p| p.character_id).collect();
                    let b_ids: Vec<i64> = m.blue_players.iter().map(|p| p.character_id).collect();
                    notify_info = Some((m.red_score, m.blue_score, 0_i64, r_ids, b_ids, m.referees.clone()));
                }
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            });
            if r.is_ok() {
                if let Some((rs, bs, st, r_ids, b_ids, refs)) = notify_info {
                    crate::services::notify_emitters_tournaments_anomalies::emit_tournament_match_state_change(
                        ctx, rs, bs, st, &r_ids, &b_ids, &refs,
                    );
                }
            }
            r
        }
        ("tourneyMgr", "AddPlayer") => {
            let caller_cid = require_cid!(session);
            let (target_mid, which_team, char_id) = if args.len() >= 3 {
                (extract_id(args, 0), extract_id(args, 1).unwrap_or(0), extract_id(args, 2).unwrap_or(0))
            } else {
                (None, extract_id(args, 0).unwrap_or(0), extract_id(args, 1).unwrap_or(0))
            };
            ctx.db.try_with_mut_snapshot(|snap| -> Result<Result<PyRep, BridgeRpcError>, BridgeRpcError> {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                check_referee_auth(session, caller_cid, m)?;
                let is_locked = if which_team == 0 { m.member_list_locked_red } else { m.member_list_locked_blue };
                if is_locked {
                    return Err(BridgeRpcError { code: "MemberListLocked".into(), message: "Cannot modify roster while team member list is locked".into(), client_error: None });
                }
                let pilot = resolve_pilot(ctx, snap, char_id);
                if let Err(e) = validate_pilot_for_team(m, which_team, &pilot) {
                    save_store(snap, &store, now_unix);
                    return Ok(Err(e));
                }
                let roster = if which_team == 0 { &mut m.red_players } else { &mut m.blue_players };
                if let Some(existing) = roster.iter_mut().find(|p| p.character_id == char_id) { *existing = pilot; } else { roster.push(pilot); }
                save_store(snap, &store, now_unix);
                Ok(Ok(PyRep::Bool(true)))
            }).and_then(|r| r)
        }
        ("tourneyMgr", "BanShip") => {
            let caller_cid = require_cid!(session);
            let ban_id = extract_id(args, 0).unwrap_or(1);
            let ban_types = extract_list_i64(args.get(1));
            let mut notify_info = None;
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let target_mid = store.matches.contains_key(&ban_id).then_some(ban_id);
                let m = store.resolve_match_mut(target_mid)?;
                let is_red_capt = m.red_fleet_boss_id == Some(caller_cid);
                let is_blue_capt = m.blue_fleet_boss_id == Some(caller_cid);
                if !is_red_capt && !is_blue_capt {
                    check_referee_auth(session, caller_cid, m)?;
                }
                if m.bans_finalized || !matches!(m.state, TourneyMatchState::Setup | TourneyMatchState::Banning) {
                    return Err(BridgeRpcError { code: "TourneyBansFinalized".into(), message: "Cannot ban ships outside the Banning phase or after bans are finalized".into(), client_error: None });
                }
                let team_slot: i64 = if is_blue_capt && !is_red_capt { 1 } else { 0 };
                let team_bans = if team_slot == 1 {
                    &mut m.banned_ship_types_blue
                } else {
                    &mut m.banned_ship_types_red
                };
                if m.autoban_qty > 0 {
                    let cap = m.autoban_qty as usize;
                    let new_unique: usize = ban_types
                        .iter()
                        .filter(|bt| !team_bans.contains(bt))
                        .collect::<std::collections::HashSet<_>>()
                        .len();
                    if team_bans.len().saturating_add(new_unique) > cap {
                        return Err(BridgeRpcError {
                            code: "TourneyBanLimitExceeded".into(),
                            message: format!("Team ban count exceeds allowed limit of {}", m.autoban_qty),
                            client_error: None,
                        });
                    }
                }
                for &bt in &ban_types {
                    if !team_bans.contains(&bt) {
                        team_bans.push(bt);
                    }
                    if !m.banned_ships.contains(&bt) {
                        m.banned_ships.push(bt);
                    }
                }
                let qty = (ban_types.len() as i64).max(m.autoban_qty).max(1);
                let mid = m.match_id;
                let cur_bans = m.banned_ships.clone();
                let tid = m.tourney_id;
                let r_boss = m.red_fleet_boss_id;
                let b_boss = m.blue_fleet_boss_id;
                let round = (store.ban_sessions.len() as i64) + 1;
                let scoped_ban_id = mid
                    .saturating_mul(1_000_000)
                    .saturating_add(team_slot.saturating_mul(100_000))
                    .saturating_add(ban_id.clamp(0, 99_999));
                store.ban_sessions.insert(scoped_ban_id, ban_types);
                notify_info = Some((mid, qty, cur_bans, round, tid, r_boss, b_boss));
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            });
            if let Some((mid, qty, cur_bans, round, tid, r_boss, b_boss)) = notify_info {
                let deadline = ctx.virtual_unix_to_machonet_wall_filetime(now_unix.saturating_add(60));
                let mut recipients = vec![caller_cid];
                for cid in [r_boss, b_boss].into_iter().flatten() {
                    if !recipients.contains(&cid) {
                        recipients.push(cid);
                    }
                }
                for cid in recipients {
                    ctx.emit_typed(
                        crate::router::NotificationTarget::Character(cid),
                        OnTournamentPerformBan {
                            ban_id: mid,
                            num_bans: qty,
                            cur_bans: cur_bans.clone(),
                            deadline,
                            respond_to_node_id: round,
                            tourney_id: tid,
                        },
                    );
                }
            }
            res
        }
        ("tourneyMgr", "BanShipType") => {
            let caller_cid = require_cid!(session);
            let (target_mid, requested_team, ship_type_id) = if args.len() >= 3 {
                (extract_id(args, 0), extract_id(args, 1).unwrap_or(0), extract_id(args, 2).unwrap_or(0))
            } else {
                (None, extract_id(args, 0).unwrap_or(0), extract_id(args, 1).unwrap_or(0))
            };
            ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                let is_red_capt = m.red_fleet_boss_id == Some(caller_cid);
                let is_blue_capt = m.blue_fleet_boss_id == Some(caller_cid);
                if !is_red_capt && !is_blue_capt {
                    check_referee_auth(session, caller_cid, m)?;
                }
                if m.bans_finalized || !matches!(m.state, TourneyMatchState::Setup | TourneyMatchState::Banning) {
                    return Err(BridgeRpcError { code: "TourneyBansFinalized".into(), message: "Cannot ban ship types outside the Banning phase or after bans are finalized".into(), client_error: None });
                }
                let is_blue_capt = m.blue_fleet_boss_id == Some(caller_cid) && m.red_fleet_boss_id != Some(caller_cid);
                let team_idx = if session.has_gm_role() || m.referees.contains(&caller_cid) {
                    requested_team
                } else if is_blue_capt {
                    1
                } else {
                    0
                };
                let team_bans = if team_idx == 0 { &mut m.banned_ship_types_red } else { &mut m.banned_ship_types_blue };
                if m.autoban_qty > 0
                    && !team_bans.contains(&ship_type_id)
                    && team_bans.len() >= m.autoban_qty as usize
                {
                    return Err(BridgeRpcError {
                        code: "TourneyBanLimitExceeded".into(),
                        message: format!("Team ban count exceeds allowed limit of {}", m.autoban_qty),
                        client_error: None,
                    });
                }
                if !team_bans.contains(&ship_type_id) { team_bans.push(ship_type_id); }
                if !m.banned_ships.contains(&ship_type_id) { m.banned_ships.push(ship_type_id); }
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            })
        }
        ("tourneyMgr", "CleanupGrid") => {
            let caller_cid = require_cid!(session);
            let target_mid = extract_id(args, 0);
            let match_sys_id = match ctx.db.with_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                check_referee_auth(session, caller_cid, m)?;
                Ok::<i64, BridgeRpcError>(m.solar_system_id)
            }) {
                Ok(id) => id,
                Err(e) => return Some(Err(e)),
            };
            let ball_positions: std::collections::HashMap<i64, DVec3> =
                if let Some(sys_handle) = ctx.systems.get_handle(match_sys_id as u32) {
                    let view = sys_handle.view();
                    view.balls.iter().map(|(&id, b)| (id, b.position)).collect()
                } else {
                    std::collections::HashMap::new()
                };
            let mut removed_item_ids = Vec::new();
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                check_referee_auth(session, caller_cid, m)?;
                m.grid_cleaned = true;
                let mut arena_centers: Vec<DVec3> = m
                    .arena_centers
                    .iter()
                    .map(|&[x, y, z]| DVec3::new(x, y, z))
                    .collect();
                let mut beacon_ids = m.beacon_ids.clone();
                if let Some(arena) = store.arena_systems.get(&match_sys_id) {
                    beacon_ids.extend(arena.combat_beacons.iter().copied());
                    beacon_ids.extend(arena.warp_bubbles.iter().copied());
                }
                for bid in beacon_ids {
                    if let Some(&p) = ball_positions.get(&bid) {
                        arena_centers.push(p);
                    } else if let Some(&[x, y, z]) = snap.item_positions.get(&bid) {
                        arena_centers.push(DVec3::new(x, y, z));
                    }
                }
                let sys_items: Vec<i64> = snap.items.values().filter(|it| {
                    if it.location_id != match_sys_id { return false; }
                    let gid = ctx.sde.types.get(&it.type_id).map(|t| t.group_id).unwrap_or(0);
                    let is_wreck = gid == 186 || it.type_id == 26557;
                    let is_unanchored_can = matches!(gid, 12 | 340 | 448 | 649)
                        && !snap.sp6_lifecycle.space_object_meta.get(&it.item_id).is_some_and(|meta| meta.anchor_completed || meta.anchor_start_unix.is_some());
                    if !is_wreck && !is_unanchored_can { return false; }
                    let Some(pos) = ball_positions.get(&it.item_id).copied()
                        .or_else(|| snap.item_positions.get(&it.item_id).map(|&[x, y, z]| DVec3::new(x, y, z)))
                    else {
                        return false;
                    };
                    arena_centers.iter().any(|c| c.distance(pos) <= 250_000.0)
                }).map(|it| it.item_id).collect();
                for &iid in &sys_items { snap.items.remove(&iid); removed_item_ids.push(iid); }
                let child_ids: Vec<i64> = snap.items.values().filter(|c| removed_item_ids.contains(&c.location_id)).map(|c| c.item_id).collect();
                for cid in child_ids { snap.items.remove(&cid); }
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            });
            if res.is_ok() && !removed_item_ids.is_empty() {
                if let Some(sys_handle) = ctx.systems.get_handle(match_sys_id as u32) {
                    for &iid in &removed_item_ids { let _ = sys_handle.remove_ball(iid).await; }
                }
            }
            res
        }
        ("tourneyMgr", "CompletePregameChecks") => {
            let caller_cid = require_cid!(session);
            let target_mid = extract_id(args, 0);
            ctx.db.try_with_mut_snapshot(|snap| -> Result<Result<PyRep, BridgeRpcError>, BridgeRpcError> {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                check_referee_auth(session, caller_cid, m)?;
                m.red_players = m.red_players.iter().map(|p| resolve_pilot(ctx, snap, p.character_id)).collect();
                m.blue_players = m.blue_players.iter().map(|p| resolve_pilot(ctx, snap, p.character_id)).collect();
                let mut pregame_err: Option<BridgeRpcError> = None;
                for (team_idx, roster) in [(0, m.red_players.clone()), (1, m.blue_players.clone())] {
                    let team_pts: i64 = roster.iter().map(|p| p.points).sum();
                    for p in &roster {
                        if is_ship_type_banned(m, p.ship_type_id) {
                            let errs = m.pilot_errors.entry(p.character_id).or_default();
                            if !errs.iter().any(|e| e == "TourneyShipTypeBanned") { errs.push("TourneyShipTypeBanned".into()); }
                            pregame_err.get_or_insert_with(|| BridgeRpcError { code: "TourneyShipTypeBanned".into(), message: format!("Ship type {} is banned in this tournament match", p.ship_type_id), client_error: None });
                        } else if m.max_points > 0 && team_pts > m.max_points {
                            let errs = m.pilot_errors.entry(p.character_id).or_default();
                            if !errs.iter().any(|e| e == "TourneyMaxPointsExceeded") { errs.push("TourneyMaxPointsExceeded".into()); }
                            pregame_err.get_or_insert_with(|| BridgeRpcError { code: "TourneyMaxPointsExceeded".into(), message: format!("Team {team_idx} point total {team_pts} exceeds match max_points {}", m.max_points), client_error: None });
                        } else if let Some(code) = m.pilot_errors.get(&p.character_id).and_then(|v| v.first()).cloned() {
                            pregame_err.get_or_insert_with(|| BridgeRpcError { code: code.clone(), message: format!("Pilot {} has unresolved pregame error: {code}", p.character_id), client_error: None });
                        }
                    }
                }
                if let Some(err) = pregame_err {
                    save_store(snap, &store, now_unix);
                    return Ok(Err(err));
                }
                m.pregame_checks_complete = true;
                save_store(snap, &store, now_unix);
                Ok(Ok(PyRep::Bool(true)))
            }).and_then(|r| r)
        }
        ("tourneyMgr", "CreateMatch") => {
            let caller_cid = require_cid!(session);
            if !session.has_gm_role() {
                return Some(Err(BridgeRpcError { code: "AdminAccessDenied".into(), message: "Creating a tournament match requires GM administrator privileges".into(), client_error: None }));
            }
            let tourney_id = extract_id(args, 0).unwrap_or(1);
            let (match_id, tup_red_team, tup_blue_team, tup_red_capt, tup_blue_capt) = match args.get(1) {
                Some(PyRep::List(items) | PyRep::Tuple(items)) => (items.first().and_then(|v| v.as_i64()).unwrap_or(1001), items.get(1).and_then(|v| v.as_i64()), items.get(2).and_then(|v| v.as_i64()), items.get(3).and_then(|v| v.as_i64()), items.get(4).and_then(|v| v.as_i64())),
                _ => (extract_id(args, 1).unwrap_or(1001), None, None, None, None),
            };
            let max_points = extract_id(args, 2).unwrap_or(100);
            let match_time = extract_id(args, 3).unwrap_or(600);
            let overtime = extract_id(args, 4).unwrap_or(0);
            let external_ruleset_id = extract_id(args, 5).unwrap_or(0);

            let (red_team, blue_team) = if let Some(PyRep::List(t_list) | PyRep::Tuple(t_list)) = kwargs.get("teams").or_else(|| args.get(6)) {
                (t_list.first().and_then(|v| v.as_i64()).unwrap_or(0), t_list.get(1).and_then(|v| v.as_i64()).unwrap_or(0))
            } else {
                (tup_red_team.or_else(|| kwargs.get("teamOne").or_else(|| kwargs.get("redTeamID")).and_then(|v| v.as_i64())).unwrap_or(0), tup_blue_team.or_else(|| kwargs.get("teamTwo").or_else(|| kwargs.get("blueTeamID")).and_then(|v| v.as_i64())).unwrap_or(0))
            };
            let (red_capt, blue_capt) = if let Some(PyRep::List(c_list) | PyRep::Tuple(c_list)) = kwargs.get("captains").or_else(|| args.get(7)) {
                (c_list.first().and_then(|v| v.as_i64()), c_list.get(1).and_then(|v| v.as_i64()))
            } else {
                (tup_red_capt.or_else(|| kwargs.get("captainOne").or_else(|| kwargs.get("redCaptainID")).and_then(|v| v.as_i64())), tup_blue_capt.or_else(|| kwargs.get("captainTwo").or_else(|| kwargs.get("blueCaptainID")).and_then(|v| v.as_i64())))
            };
            let match_sys_id = kwargs.get("solarSystemID").or_else(|| kwargs.get("systemID")).and_then(|v| v.as_i64()).or_else(|| args.get(8).and_then(|v| v.as_i64())).unwrap_or(solarsystem_id);
            if let Err(e) = validate_match_solar_system_id(ctx, match_sys_id) {
                return Some(Err(e));
            }
            if ctx.db.with_snapshot(|snap| load_store(snap).matches.contains_key(&match_id)) {
                return Some(Err(duplicate_match_id_err(match_id)));
            }
            let sys_handle = match wake_tourney_match_system(
                ctx,
                match_sys_id,
                Some(match_id),
                "tourneyMgr.CreateMatch",
            )
            .await
            {
                Ok(h) => h,
                Err(e) => return Some(Err(e)),
            };

            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                if store.matches.contains_key(&match_id) {
                    return Err(duplicate_match_id_err(match_id));
                }
                let mut m = TourneyMatch::new(match_id, tourney_id, match_sys_id, max_points, match_time, overtime, external_ruleset_id);
                (m.red_team_id, m.red_team_name) = resolve_team_name(snap, red_team, red_capt);
                (m.blue_team_id, m.blue_team_name) = resolve_team_name(snap, blue_team, blue_capt);
                m.red_fleet_boss_id = red_capt;
                m.blue_fleet_boss_id = blue_capt;
                if let Some(rc) = red_capt { m.red_players.push(resolve_pilot(ctx, snap, rc)); }
                if let Some(bc) = blue_capt { m.blue_players.push(resolve_pilot(ctx, snap, bc)); }
                if caller_cid > 0 && !m.referees.contains(&caller_cid) { m.referees.push(caller_cid); }
                snap.next_entity_id += 1;
                let b1 = snap.next_entity_id;
                snap.next_entity_id += 1;
                let b2 = snap.next_entity_id;
                m.beacon_ids = vec![b1, b2];
                m.arena_centers = vec![[-50_000.0, 0.0, 0.0], [50_000.0, 0.0, 0.0]];
                store.active_match_id = Some(match_id);
                let beacon_reps: Vec<PyRep> = m.beacon_ids.iter().copied().map(PyRep::Integer).collect();
                let captain_reps = vec![PyRep::Integer(m.red_fleet_boss_id.unwrap_or(0)), PyRep::Integer(m.blue_fleet_boss_id.unwrap_or(0))];
                store.matches.insert(match_id, m);
                save_store(snap, &store, now_unix);
                Ok((PyRep::Tuple(vec![PyRep::Integer(match_id), PyRep::List(beacon_reps), PyRep::List(captain_reps)]), b1, b2))
            });
            if let Ok((rep, b1, b2)) = res {
                for (bid, x) in [(b1, -50_000.0), (b2, 50_000.0)] {
                    let _ = sys_handle
                        .spawn_static_ball_with_meta(
                            eve_destiny::Ball {
                                id: bid,
                                type_id: 2977,
                                position: glam::DVec3::new(x, 0.0, 0.0),
                                velocity: glam::DVec3::ZERO,
                                max_velocity: 0.0,
                                inertia: 0.0,
                                mass: 1.0e10,
                                radius: 100.0,
                                speed_fraction: 0.0,
                                mode: eve_destiny::MovementMode::Rigid,
                            },
                            eve_destiny::SlimItemMeta {
                                group_id: 310,
                                category_id: 2,
                                owner_id: 1,
                                char_id: None,
                                corp_id: 0,
                                alliance_id: -1,
                                security_status: 0.0,
                                is_cloaked: false,
                                ..Default::default()
                            },
                        )
                        .await;
                }
                Ok(rep)
            } else {
                Err(res.unwrap_err())
            }
        }
        ("tourneyMgr", "ExecuteMemberChange") => {
            let caller_cid = require_cid!(session);
            maybe_sync_expired_countdowns(ctx, now_unix);
            if args.is_empty() {
                Ok(PyRep::None)
            } else if args.len() == 1 {
                let target_mid = extract_id(args, 0);
                ctx.db.with_snapshot(|snap| {
                    let mut store = load_store(snap);
                    let m = store.resolve_match_mut(target_mid)?;
                    let is_capt = m.red_fleet_boss_id == Some(caller_cid)
                        || m.blue_fleet_boss_id == Some(caller_cid);
                    if !is_capt {
                        check_referee_auth(session, caller_cid, m)?;
                    }
                    Ok(PyRep::None)
                })
            } else {
                let (target_mid, raw_which_team, char_id, is_add) = if args.len() >= 4 {
                    (
                        extract_id(args, 0),
                        extract_id(args, 1),
                        extract_id(args, 2).unwrap_or(0),
                        extract_bool(args, 3),
                    )
                } else if args.len() == 3 {
                    (
                        extract_id(args, 0),
                        extract_id(args, 1),
                        extract_id(args, 2).unwrap_or(0),
                        true,
                    )
                } else {
                    (
                        None,
                        extract_id(args, 0),
                        extract_id(args, 1).unwrap_or(0),
                        true,
                    )
                };
                let Some(which_team) = raw_which_team.filter(|&wt| matches!(wt, 0 | 1)) else {
                    return Some(Err(BridgeRpcError {
                        code: "InvalidTeamIndex".into(),
                        message: "Tournament team index must be 0 (Red) or 1 (Blue)".into(),
                        client_error: None,
                    }));
                };

                ctx.db.try_with_mut_snapshot(|snap| -> Result<Result<PyRep, BridgeRpcError>, BridgeRpcError> {
                    let mut store = load_store(snap);
                    let m = store.resolve_match_mut(target_mid)?;
                    let is_ref = check_referee_auth(session, caller_cid, m).is_ok();
                    let is_own_team_captain = (which_team == 0
                        && m.red_fleet_boss_id == Some(caller_cid))
                        || (which_team == 1 && m.blue_fleet_boss_id == Some(caller_cid));
                    if !is_ref && !is_own_team_captain {
                        return Err(BridgeRpcError {
                            code: "AccessDenied".into(),
                            message: "Team captains may only modify their own team's roster".into(),
                            client_error: None,
                        });
                    }
                    if !is_ref
                        && matches!(
                            m.state,
                            TourneyMatchState::Countdown
                                | TourneyMatchState::InProgress
                                | TourneyMatchState::Completed
                        )
                    {
                        return Err(BridgeRpcError {
                            code: "MatchAlreadyStarted".into(),
                            message: "Cannot modify tournament roster during countdown or after match start".into(),
                            client_error: None,
                        });
                    }
                    let is_locked = if which_team == 0 {
                        m.member_list_locked_red
                    } else {
                        m.member_list_locked_blue
                    };
                    if is_locked {
                        return Err(BridgeRpcError { code: "MemberListLocked".into(), message: "Cannot modify roster while team member list is locked".into(), client_error: None });
                    }
                    if char_id > 0 {
                        if is_add {
                            let pilot = resolve_pilot(ctx, snap, char_id);
                            if let Err(e) = validate_pilot_for_team(m, which_team, &pilot) {
                                save_store(snap, &store, now_unix);
                                return Ok(Err(e));
                            }
                            let roster = if which_team == 0 { &mut m.red_players } else { &mut m.blue_players };
                            if let Some(existing) = roster.iter_mut().find(|p| p.character_id == char_id) { *existing = pilot; } else { roster.push(pilot); }
                        } else {
                            let roster = if which_team == 0 { &mut m.red_players } else { &mut m.blue_players };
                            roster.retain(|p| p.character_id != char_id);
                        }
                    }
                    save_store(snap, &store, now_unix);
                    Ok(Ok(PyRep::None))
                }).and_then(|r| r)
            }
        }
        ("tourneyMgr", "FinalizeBans") => {
            let caller_cid = require_cid!(session);
            let target_mid = extract_id(args, 0);
            ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                check_referee_auth(session, caller_cid, m)?;
                m.bans_finalized = true;
                if m.state == TourneyMatchState::Banning { m.state = TourneyMatchState::Setup; }
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            })
        }
        ("tourneyMgr", "GetActiveMatchForCamera") => {
            maybe_sync_expired_countdowns(ctx, now_unix);
            Ok(ctx.db.with_snapshot(|snap| {
                let store = load_store(snap);
                let m_opt = store.matches.values().find(|m| m.solar_system_id == solarsystem_id && m.state != TourneyMatchState::Completed).or_else(|| store.resolve_match(None));
                if let Some(m) = m_opt {
                    let nebula_id = ctx.sde.solar_systems.get(&(m.solar_system_id as u32)).map(|s| i64::from(s.region_id)).unwrap_or(m.solar_system_id);
                    PyRep::Dict(vec![
                        (PyRep::String("matchID".into()), PyRep::Integer(m.match_id)),
                        (PyRep::String("teamOneName".into()), PyRep::String(m.red_team_name.clone())),
                        (PyRep::String("teamTwoName".into()), PyRep::String(m.blue_team_name.clone())),
                        (PyRep::String("nebulaID".into()), PyRep::Integer(nebula_id)),
                    ])
                } else {
                    PyRep::None
                }
            }))
        }
        ("tourneyMgr", "GetFancyDetails") => {
            let target_mid = extract_id(args, 0);
            maybe_sync_expired_countdowns(ctx, now_unix);
            ctx.db.with_snapshot(|snap| {
                let store = load_store(snap);
                let m_clone = store.resolve_match(target_mid).ok_or_else(|| BridgeRpcError {
                    code: "MatchNotFound".into(),
                    message: format!("Match ID {} not found", target_mid.unwrap_or_default()),
                    client_error: None,
                })?;
                if !matches!(
                    m_clone.state,
                    TourneyMatchState::Countdown
                        | TourneyMatchState::InProgress
                        | TourneyMatchState::Completed
                ) {
                    let caller_cid = session.character_id.unwrap_or(0);
                    check_referee_auth(session, caller_cid, &m_clone)?;
                }
                let red_bar = compute_team_telemetry(ctx, snap, &m_clone.red_players, m_clone.red_score, m_clone.banned_ship_types_red.len());
                let blue_bar = compute_team_telemetry(ctx, snap, &m_clone.blue_players, m_clone.blue_score, m_clone.banned_ship_types_blue.len());
                let red_bans: Vec<PyRep> = m_clone.banned_ship_types_red.iter().copied().map(PyRep::Integer).collect();
                let blue_bans: Vec<PyRep> = m_clone.banned_ship_types_blue.iter().copied().map(PyRep::Integer).collect();
                let state_int = match m_clone.state {
                    TourneyMatchState::Setup => 0, TourneyMatchState::Banning => 1, TourneyMatchState::Countdown => 2, TourneyMatchState::InProgress => 3, TourneyMatchState::Completed => 4,
                };
                let match_details_tup = PyRep::Tuple(vec![
                    PyRep::Integer(state_int), PyRep::Integer(m_clone.countdown_start_unix as i64), PyRep::Integer(m_clone.match_time),
                    PyRep::Integer(m_clone.overtime), PyRep::None, PyRep::Integer(m_clone.max_points),
                ]);
                let dict_fields = vec![
                    (PyRep::Integer(0), red_bar),
                    (PyRep::Integer(1), blue_bar),
                    (PyRep::Integer(2), match_details_tup),
                    (PyRep::Integer(3), PyRep::Tuple(vec![PyRep::List(red_bans.clone()), PyRep::List(blue_bans.clone())])),
                    (PyRep::String("matchID".into()), PyRep::Integer(m_clone.match_id)),
                    (PyRep::String("scores".into()), PyRep::List(vec![PyRep::Integer(m_clone.red_score), PyRep::Integer(m_clone.blue_score)])),
                    (PyRep::String("bans".into()), PyRep::Dict(vec![(PyRep::String("red".into()), PyRep::List(red_bans)), (PyRep::String("blue".into()), PyRep::List(blue_bans))])),
                    (PyRep::String("details".into()), PyRep::Dict(vec![
                        (PyRep::String("state".into()), PyRep::String(m_clone.state.as_str().into())),
                        (PyRep::String("maxPoints".into()), PyRep::Integer(m_clone.max_points)),
                        (PyRep::String("matchTime".into()), PyRep::Integer(m_clone.match_time)),
                        (PyRep::String("fleetIDs".into()), PyRep::List(vec![m_clone.red_fleet_id.map(PyRep::Integer).unwrap_or(PyRep::None), m_clone.blue_fleet_id.map(PyRep::Integer).unwrap_or(PyRep::None)])),
                        (PyRep::String("fleetBossIDs".into()), PyRep::List(vec![m_clone.red_fleet_boss_id.map(PyRep::Integer).unwrap_or(PyRep::None), m_clone.blue_fleet_boss_id.map(PyRep::Integer).unwrap_or(PyRep::None)])),
                    ])),
                ];
                Ok(PyRep::Dict(dict_fields))
            })
        }
        ("tourneyMgr", "GetMatchSystem") => {
            let target_mid = extract_id(args, 0);
            Ok(ctx.db.with_snapshot(|snap| {
                let store = load_store(snap);
                let sys_id = store.resolve_match(target_mid).map(|m| m.solar_system_id).unwrap_or(solarsystem_id);
                PyRep::Integer(sys_id)
            }))
        }
        ("tourneyMgr", "GetTeamMembers") => {
            let target_mid = extract_id(args, 0);
            ctx.db.with_snapshot(|snap| {
                let store = load_store(snap);
                let m = store.resolve_match(target_mid).ok_or_else(|| BridgeRpcError {
                    code: "MatchNotFound".into(),
                    message: format!("Match ID {} not found", target_mid.unwrap_or_default()),
                    client_error: None,
                })?;
                if !matches!(
                    m.state,
                    TourneyMatchState::Countdown
                        | TourneyMatchState::InProgress
                        | TourneyMatchState::Completed
                ) {
                    let caller_cid = session.character_id.unwrap_or(0);
                    check_referee_auth(session, caller_cid, m)?;
                }
                let red_list: Vec<PyRep> = m.red_players.iter().map(|p| PyRep::Tuple(vec![PyRep::Integer(p.character_id), PyRep::Integer(p.ship_type_id), PyRep::Integer(p.ship_id), PyRep::Integer(p.points)])).collect();
                let blue_list: Vec<PyRep> = m.blue_players.iter().map(|p| PyRep::Tuple(vec![PyRep::Integer(p.character_id), PyRep::Integer(p.ship_type_id), PyRep::Integer(p.ship_id), PyRep::Integer(p.points)])).collect();
                Ok(PyRep::List(vec![PyRep::List(red_list), PyRep::List(blue_list)]))
            })
        }
        ("tourneyMgr", "IsOtherMatchInProgress") => {
            let target_mid = extract_id(args, 0).unwrap_or_default();
            maybe_sync_expired_countdowns(ctx, now_unix);
            Ok(ctx.db.with_snapshot(|snap| {
                let store = load_store(snap);
                let in_progress = store.matches.values().any(|m| {
                    m.match_id != target_mid && m.solar_system_id == solarsystem_id && (m.state == TourneyMatchState::InProgress || m.state == TourneyMatchState::Countdown)
                });
                PyRep::Bool(in_progress)
            }))
        }
        ("tourneyMgr", "LockMemberList") | ("tourneyMgr", "UnlockMemberList") => {
            let caller_cid = require_cid!(session);
            let (target_mid, which_team) = if args.len() >= 2 { (extract_id(args, 0), extract_id(args, 1).unwrap_or(0)) } else { (None, extract_id(args, 0).unwrap_or(0)) };
            let locked = method == "LockMemberList";
            ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                check_referee_auth(session, caller_cid, m)?;
                if which_team == 0 { m.member_list_locked_red = locked; } else { m.member_list_locked_blue = locked; }
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            })
        }
        ("tourneyMgr", "MatchCompleted") => {
            let caller_cid = require_cid!(session);
            let target_mid = extract_id(args, 0);
            let mut beacons_to_remove = Vec::new();
            let mut match_sys = solarsystem_id;
            let mut notify_info = None;
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                check_referee_auth(session, caller_cid, m)?;
                let changed = m.state != TourneyMatchState::Completed;
                m.state = TourneyMatchState::Completed;
                m.countdown_active = false;
                match_sys = m.solar_system_id;
                beacons_to_remove = std::mem::take(&mut m.beacon_ids);
                if changed {
                    let r_ids: Vec<i64> = m.red_players.iter().map(|p| p.character_id).collect();
                    let b_ids: Vec<i64> = m.blue_players.iter().map(|p| p.character_id).collect();
                    notify_info = Some((m.red_score, m.blue_score, 4_i64, r_ids, b_ids, m.referees.clone()));
                }
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            });
            if res.is_ok() {
                if !beacons_to_remove.is_empty() {
                    if let Some(sys_handle) = ctx.systems.get_handle(match_sys as u32) {
                        for bid in beacons_to_remove { let _ = sys_handle.remove_ball(bid).await; }
                    }
                }
                if let Some((rs, bs, st, r_ids, b_ids, refs)) = notify_info {
                    crate::services::notify_emitters_tournaments_anomalies::emit_tournament_match_state_change(
                        ctx, rs, bs, st, &r_ids, &b_ids, &refs,
                    );
                }
            }
            res
        }
        // parity: rpc:tourneyMgr.OverrideDroneRestrict
        ("tourneyMgr", "OverrideDroneRestrict") => {
            let caller_cid = require_cid!(session);
            let (target_mid, restricted) = if args.len() >= 2 { (extract_id(args, 0), extract_bool(args, 1)) } else { (None, extract_bool(args, 0)) };
            ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                check_referee_auth(session, caller_cid, m)?;
                m.drone_restrict = restricted;
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            })
        }
        // parity: rpc:tourneyMgr.OverrideLockRestrict
        ("tourneyMgr", "OverrideLockRestrict") => {
            let caller_cid = require_cid!(session);
            let (target_mid, restricted) = if args.len() >= 2 { (extract_id(args, 0), extract_bool(args, 1)) } else { (None, extract_bool(args, 0)) };
            ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                check_referee_auth(session, caller_cid, m)?;
                m.lock_restrict = restricted;
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            })
        }
        // parity: rpc:tourneyMgr.OverrideMoveRestrict
        ("tourneyMgr", "OverrideMoveRestrict") => {
            let caller_cid = require_cid!(session);
            let (target_mid, restricted) = if args.len() >= 2 { (extract_id(args, 0), extract_bool(args, 1)) } else { (None, extract_bool(args, 0)) };
            ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                check_referee_auth(session, caller_cid, m)?;
                m.move_restrict = restricted;
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            })
        }
        // parity: rpc:tourneyMgr.OverrideWarpRestrict
        ("tourneyMgr", "OverrideWarpRestrict") => {
            let caller_cid = require_cid!(session);
            let (target_mid, restricted) = if args.len() >= 2 { (extract_id(args, 0), extract_bool(args, 1)) } else { (None, extract_bool(args, 0)) };
            ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                check_referee_auth(session, caller_cid, m)?;
                m.warp_restrict = restricted;
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            })
        }
        ("tourneyMgr", "OverrideError") => {
            let caller_cid = require_cid!(session);
            let (target_mid, char_id, err_str) = if args.len() >= 3 {
                (extract_id(args, 0), extract_id(args, 1).unwrap_or(0), args.get(2).and_then(|a| a.as_str()).unwrap_or(""))
            } else {
                (None, extract_id(args, 0).unwrap_or(0), args.get(1).and_then(|a| a.as_str()).unwrap_or(""))
            };
            ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                check_referee_auth(session, caller_cid, m)?;
                if let Some(errors) = m.pilot_errors.get_mut(&char_id) {
                    if err_str.is_empty() { errors.clear(); } else { errors.retain(|e| e != err_str); }
                }
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            })
        }
        ("tourneyMgr", "OverrideFleetBossID") => {
            let caller_cid = require_cid!(session);
            let (target_mid, team_idx, new_boss) = if args.len() >= 3 {
                (extract_id(args, 0), extract_id(args, 1).unwrap_or(0), extract_id(args, 2).unwrap_or(0))
            } else {
                (None, extract_id(args, 0).unwrap_or(0), extract_id(args, 1).unwrap_or(0))
            };
            ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                check_referee_auth(session, caller_cid, m)?;
                if team_idx == 0 { m.red_fleet_boss_id = Some(new_boss); } else { m.blue_fleet_boss_id = Some(new_boss); }
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            })
        }
        ("tourneyMgr", "QueryShipList") => {
            let query_id = extract_id(args, 0);
            let (ruleset_id, finalized_bans) = ctx.db.with_snapshot(|snap| {
                let store = load_store(snap);
                let m_opt = query_id
                    .and_then(|qid| store.matches.get(&qid).or_else(|| store.matches.values().find(|m| m.tourney_id == qid)))
                    .or_else(|| store.resolve_match(None));
                match m_opt {
                    Some(m) => (m.external_ruleset_id, if m.bans_finalized { m.banned_ships.clone() } else { Vec::new() }),
                    None => (0, Vec::new()),
                }
            });
            let allowed = ruleset_allowed_ship_types(&ctx.sde, ruleset_id, &finalized_bans);
            let ship_reps: Vec<PyRep> = allowed.into_iter().map(PyRep::Integer).collect();
            Ok(PyRep::Dict(vec![(PyRep::String("allowedShipList".into()), PyRep::List(ship_reps))]))
        }
        ("tourneyMgr", "RemovePlayer") => {
            let caller_cid = require_cid!(session);
            let (target_mid, team_idx, char_id) = if args.len() >= 3 {
                (extract_id(args, 0), extract_id(args, 1).unwrap_or(0), extract_id(args, 2).unwrap_or(0))
            } else {
                (None, extract_id(args, 0).unwrap_or(0), extract_id(args, 1).unwrap_or(0))
            };
            ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                check_referee_auth(session, caller_cid, m)?;
                if team_idx == 0 { m.red_players.retain(|p| p.character_id != char_id); } else { m.blue_players.retain(|p| p.character_id != char_id); }
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            })
        }
        ("tourneyMgr", "RemoveSelfFromReferees") => {
            let caller_cid = require_cid!(session);
            let target_mid = extract_id(args, 0);
            ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                if !m.referees.contains(&caller_cid) {
                    return Err(BridgeRpcError { code: "TourneyNotReferee".into(), message: "Caller is not in the match referee list".into(), client_error: None });
                }
                m.referees.retain(|&r| r != caller_cid);
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            })
        }
        ("tourneyMgr", "ResetMatch") => {
            let caller_cid = require_cid!(session);
            let target_mid = extract_id(args, 0);
            let mut beacons_to_remove = Vec::new();
            let mut match_sys = solarsystem_id;
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                check_referee_auth(session, caller_cid, m)?;
                m.state = TourneyMatchState::Setup;
                m.banned_ship_types_red.clear();
                m.banned_ship_types_blue.clear();
                m.banned_ships.clear();
                m.bans_finalized = false;
                m.autobanning_active = false;
                m.autoban_qty = 0;
                m.member_list_locked_red = false;
                m.member_list_locked_blue = false;
                m.countdown_active = false;
                m.countdown_start_unix = 0;
                m.pregame_checks_complete = false;
                m.drone_restrict = true;
                m.lock_restrict = true;
                m.move_restrict = true;
                m.warp_restrict = true;
                m.red_score = 0;
                m.blue_score = 0;
                m.pilot_errors.clear();
                m.teleported_teams.clear();
                m.returned_teams.clear();
                match_sys = m.solar_system_id;
                beacons_to_remove = std::mem::take(&mut m.beacon_ids);
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            });
            if res.is_ok() && !beacons_to_remove.is_empty() {
                if let Some(sys_handle) = ctx.systems.get_handle(match_sys as u32) {
                    for bid in beacons_to_remove { let _ = sys_handle.remove_ball(bid).await; }
                }
            }
            res
        }
        ("tourneyMgr", "ReturnAllPlayers") | ("tourneyMgr", "ReturnTeamPlayers") => {
            tourney_return_ops::handle_return_players(ctx, session, method, args, now_unix).await
        }
        ("tourneyMgr", "StartAutobanning") => {
            let caller_cid = require_cid!(session);
            let target_mid = extract_id(args, 0);
            let qty = kwargs.get("totalNumBans").and_then(|v| v.as_i64())
                .or_else(|| if args.len() >= 5 { extract_id(args, 4) } else if args.len() >= 2 { extract_id(args, 1) } else { None })
                .unwrap_or(3);
            let red_capt_kw = kwargs.get("redCharID").and_then(|v| v.as_i64()).or_else(|| if args.len() >= 4 { extract_id(args, 2) } else { None });
            let blue_capt_kw = kwargs.get("blueCharID").and_then(|v| v.as_i64()).or_else(|| if args.len() >= 4 { extract_id(args, 3) } else { None });
            let explicit_pool = extract_list_i64(kwargs.get("shipTypeIDs").or_else(|| args.get(5)));
            let ban_duration_kw = kwargs.get("banDurationSeconds").and_then(|v| v.as_i64());
            let mut notify_info = None;
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let round = (store.ban_sessions.len() as i64) + 1;
                let auto_ban_key = {
                    let m = store.resolve_match_mut(target_mid)?;
                    check_referee_auth(session, caller_cid, m)?;
                    m.autobanning_active = true;
                    m.autoban_qty = qty;
                    m.state = TourneyMatchState::Banning;
                    if let Some(rc) = red_capt_kw { m.red_fleet_boss_id = Some(rc); }
                    if let Some(bc) = blue_capt_kw { m.blue_fleet_boss_id = Some(bc); }

                    let candidate_bans = if !explicit_pool.is_empty() {
                        explicit_pool
                    } else {
                        ruleset_allowed_ship_types(&ctx.sde, m.external_ruleset_id, &m.banned_ships)
                    };
                    for &ship_tid in &candidate_bans {
                        if (m.banned_ship_types_red.len() as i64) < qty && !m.banned_ship_types_red.contains(&ship_tid) && !m.banned_ship_types_blue.contains(&ship_tid) {
                            m.banned_ship_types_red.push(ship_tid);
                        }
                    }
                    for &ship_tid in candidate_bans.iter().rev() {
                        if (m.banned_ship_types_blue.len() as i64) < qty && !m.banned_ship_types_blue.contains(&ship_tid) && !m.banned_ship_types_red.contains(&ship_tid) {
                            m.banned_ship_types_blue.push(ship_tid);
                        }
                    }
                    m.banned_ships = m.banned_ship_types_red.iter().chain(m.banned_ship_types_blue.iter()).copied().collect();
                    m.banned_ships.sort_unstable();
                    m.banned_ships.dedup();
                    let dur_s = ban_duration_kw.unwrap_or(m.countdown_seconds.max(1)).clamp(5, 3_600) as u64;
                    let deadline_unix = now_unix.saturating_add(dur_s);
                    let key = m.match_id.saturating_mul(1_000_000).saturating_add(900_000).saturating_add(round);
                    notify_info = Some((m.match_id, m.tourney_id, m.red_fleet_boss_id, m.blue_fleet_boss_id, m.banned_ships.clone(), round, deadline_unix));
                    (key, m.banned_ships.clone())
                };
                store.ban_sessions.insert(auto_ban_key.0, auto_ban_key.1);
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            });
            if let Some((mid, tid, r_boss, b_boss, cur_bans, round, deadline_unix)) = notify_info {
                let deadline = ctx.virtual_unix_to_machonet_wall_filetime(deadline_unix);
                let mut recipients = vec![caller_cid];
                for cid in [r_boss, b_boss].into_iter().flatten() {
                    if !recipients.contains(&cid) {
                        recipients.push(cid);
                    }
                }
                for cid in recipients {
                    ctx.emit_typed(
                        crate::router::NotificationTarget::Character(cid),
                        OnTournamentPerformBan {
                            ban_id: mid,
                            num_bans: qty,
                            cur_bans: cur_bans.clone(),
                            deadline,
                            respond_to_node_id: round,
                            tourney_id: tid,
                        },
                    );
                }
            }
            res
        }
        ("tourneyMgr", "StartCountdown") => {
            let caller_cid = require_cid!(session);
            let target_mid = extract_id(args, 0);
            let mut notify_info = None;
            let r = ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                check_referee_auth(session, caller_cid, m)?;
                let changed = m.state != TourneyMatchState::Countdown;
                m.countdown_active = true;
                m.countdown_start_unix = now_unix;
                m.state = TourneyMatchState::Countdown;
                m.member_list_locked_red = true;
                m.member_list_locked_blue = true;
                if changed {
                    let r_ids: Vec<i64> = m.red_players.iter().map(|p| p.character_id).collect();
                    let b_ids: Vec<i64> = m.blue_players.iter().map(|p| p.character_id).collect();
                    notify_info = Some((m.red_score, m.blue_score, 2_i64, r_ids, b_ids, m.referees.clone()));
                }
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            });
            if r.is_ok() {
                if let Some((rs, bs, st, r_ids, b_ids, refs)) = notify_info {
                    crate::services::notify_emitters_tournaments_anomalies::emit_tournament_match_state_change(
                        ctx, rs, bs, st, &r_ids, &b_ids, &refs,
                    );
                }
            }
            r
        }
        ("tourneyMgr", "TeleportPlayers") => {
            let caller_cid = require_cid!(session);
            let (target_mid, which_team, beacon_idx) = if args.len() >= 3 {
                (extract_id(args, 0), extract_id(args, 1).unwrap_or(0), extract_id(args, 2).unwrap_or(0))
            } else {
                (None, extract_id(args, 0).unwrap_or(0), extract_id(args, 1).unwrap_or(0))
            };

            let precheck = ctx.db.with_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                let (_, match_sys_u32) = validate_teleport_team_and_system(
                    ctx,
                    snap,
                    m,
                    session,
                    caller_cid,
                    which_team,
                )?;
                Ok::<_, BridgeRpcError>((m.match_id, m.solar_system_id, match_sys_u32))
            });
            let (resolved_mid, pre_match_sys, _) = match precheck {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let sys_handle = match wake_tourney_match_system(
                ctx,
                pre_match_sys,
                Some(resolved_mid),
                "tourneyMgr.TeleportPlayers",
            )
            .await
            {
                Ok(h) => h,
                Err(e) => return Some(Err(e)),
            };

            let mut moved_pilots = Vec::new();
            let mut match_sys = solarsystem_id;

            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(Some(resolved_mid))?;
                if m.solar_system_id != pre_match_sys {
                    let msg = format!(
                        "Tournament match {resolved_mid} solar system changed from {pre_match_sys} to {} during wake",
                        m.solar_system_id
                    );
                    return Err(BridgeRpcError::with_client_error(
                        "SystemTransitionFailed",
                        msg.clone(),
                        eve_proto::ClientError::CustomInfo(msg),
                    ));
                }
                let (refreshed, match_sys_u32) = validate_teleport_team_and_system(
                    ctx,
                    snap,
                    m,
                    session,
                    caller_cid,
                    which_team,
                )?;
                if which_team == 0 { m.red_players.clone_from(&refreshed); } else { m.blue_players.clone_from(&refreshed); }
                if !m.teleported_teams.contains(&which_team) {
                    m.teleported_teams.push(which_team);
                }
                match_sys = m.solar_system_id;

                for p in &refreshed {
                    if let Some((old_sys, old_st, user_id, active_sid)) = snap.characters.get(&p.character_id).map(|ch| {
                        let active_sid = if ch.active_ship_id > 0 { ch.active_ship_id } else { p.ship_id };
                        (ch.solar_system_id, ch.station_id, ch.user_id, active_sid)
                    }) {
                        let _ = crate::router::apply_character_transition_in_snap(
                            snap,
                            &ctx.sde,
                            p.character_id,
                            crate::router::TransitionLocation::Space { solar_system_id: match_sys_u32 },
                            None,
                            false,
                            false,
                        );
                        let mut owned_ship = (0_i64, 0_u32);
                        if active_sid > 0 {
                            if let Some(ship_it) = snap.items.get_mut(&active_sid).filter(|it| it.owner_id == p.character_id) {
                                ship_it.location_id = match_sys;
                                ship_it.flag = eve_db::InventoryFlag::None;
                                ship_it.version += 1;
                                owned_ship = (ship_it.item_id, ship_it.type_id);
                            }
                        }
                        moved_pilots.push((p.character_id, user_id, owned_ship.0, owned_ship.1, old_sys, old_st));
                    }
                }
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            });

            if res.is_ok() {
                let base_pos = if beacon_idx == 0 { DVec3::new(-50_000.0, 0.0, 0.0) } else { DVec3::new(50_000.0, 0.0, 0.0) };
                for (idx, (cid, user_id, ship_id, stid, old_sys, old_st)) in moved_pilots.into_iter().enumerate() {
                    let offset = DVec3::new((idx as f64) * 250.0, 0.0, (idx as f64) * 250.0);
                    let pos = base_pos + offset;
                    let is_online = session.character_id == Some(cid) || ctx.is_character_online(cid, user_id);
                    if ship_id > 0 && stid > 0 {
                        if old_sys != match_sys as u32 {
                            if let Some(old_handle) = ctx.systems.get_handle(old_sys) {
                                let _ = old_handle.remove_ball(ship_id).await;
                            }
                        }
                        if sys_handle.get_ball_snapshot(ship_id).await.ok().flatten().is_some() {
                            let _ = sys_handle.set_ball_position(ship_id, pos).await;
                        } else if is_online {
                            let (mass, radius, max_vel, inertia) = ctx.sde.types.get(&stid).map(|t| {
                                (if t.mass > 0.0 { t.mass } else { 1_200_000.0 }, if t.radius > 0.0 { t.radius } else { 80.0 }, t.default_attributes.get(&37).copied().unwrap_or(300.0), t.default_attributes.get(&70).copied().unwrap_or(2.5))
                            }).unwrap_or((1_200_000.0, 80.0, 300.0, 2.5));
                            let cs = ctx.build_ship_combat_state(cid, ship_id, stid);
                            let _ = sys_handle.spawn_ball_with_combat(
                                eve_destiny::Ball { id: ship_id, type_id: stid, position: pos, velocity: DVec3::ZERO, max_velocity: max_vel, inertia, mass, radius, speed_fraction: 0.0, mode: eve_destiny::MovementMode::Stop },
                                cs,
                            ).await;
                        }
                    }
                    if session.character_id == Some(cid) {
                        let _ = ctx.execute_session_transition_sync(
                            Some(session),
                            crate::router::SessionTransitionSpec::for_kind(
                                cid,
                                crate::router::TransitionKind::Teleport {
                                    solar_system_id: match_sys as u32,
                                    dock_id: None,
                                    ship_id: None,
                                },
                                "tourney_match",
                            )
                            .with_apply_db(false)
                            .with_sync_local_chat(false)
                            .with_invalidate_bounds(false)
                            .with_emit_on_session_changed(false),
                        );
                    }
                    ctx.invalidate_bound_objects_for_session_transition(
                        cid,
                        match_sys as u32,
                        None,
                        "tourney_teleport",
                    );
                    let sess_rep = PyRep::keyval([
                        ("charid", PyRep::Integer(cid)),
                        ("stationid", PyRep::None),
                        ("solarsystemid2", PyRep::Integer(match_sys)),
                        ("solarsystemid", PyRep::Integer(match_sys)),
                    ]);
                    ctx.emit_typed(
                        crate::router::NotificationTarget::Character(cid),
                        OnSessionChanged {
                            is_remote: false,
                            session: sess_rep,
                            change: PyRep::Dict(vec![
                                (PyRep::String("stationid".into()), PyRep::Tuple(vec![old_st.map(PyRep::Integer).unwrap_or(PyRep::None), PyRep::None])),
                                (PyRep::String("solarsystemid".into()), PyRep::Tuple(vec![PyRep::Integer(i64::from(old_sys)), PyRep::Integer(match_sys)])),
                            ]),
                        },
                    );
                    if old_sys != match_sys as u32 || old_st.is_some() {
                        crate::services::notify_emitters_tournaments_anomalies::emit_enter_tournament_system(ctx, cid);
                    }
                }
            }
            res
        }
        ("tourneyMgr", "TeleportRefHome") => {
            tourney_return_ops::handle_teleport_ref_home(ctx, session, args).await
        }
        ("tourneyMgr", "UnBanShipType") => {
            let caller_cid = require_cid!(session);
            let (target_mid, team_idx, ship_type_id) = if args.len() >= 3 {
                (extract_id(args, 0), extract_id(args, 1).unwrap_or(0), extract_id(args, 2).unwrap_or(0))
            } else {
                (None, extract_id(args, 0).unwrap_or(0), extract_id(args, 1).unwrap_or(0))
            };

            ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                check_referee_auth(session, caller_cid, m)?;
                if team_idx == 0 {
                    m.banned_ship_types_red.retain(|&id| id != ship_type_id);
                } else {
                    m.banned_ship_types_blue.retain(|&id| id != ship_type_id);
                }
                if !m.banned_ship_types_red.contains(&ship_type_id) && !m.banned_ship_types_blue.contains(&ship_type_id) {
                    m.banned_ships.retain(|&id| id != ship_type_id);
                }
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            })
        }
        ("tourneyMgr", "UpdateFleetDetails") => {
            let caller_cid = require_cid!(session);
            let target_mid = extract_id(args, 0);
            ctx.db.try_with_mut_snapshot(|snap| {
                let mut store = load_store(snap);
                let m = store.resolve_match_mut(target_mid)?;
                check_referee_auth(session, caller_cid, m)?;
                for fl in snap.fleets.values() {
                    let is_red = m.red_fleet_boss_id == Some(fl.boss_id)
                        || m.red_players.iter().any(|p| fl.members.contains(&p.character_id));
                    if is_red {
                        m.red_fleet_id = Some(fl.fleet_id);
                        m.red_fleet_boss_id = Some(fl.boss_id);
                        if !m.member_list_locked_red {
                            for &mcid in &fl.members {
                                if !m.red_players.iter().any(|p| p.character_id == mcid) {
                                    m.red_players.push(resolve_pilot(ctx, snap, mcid));
                                }
                            }
                        }
                    }
                    let is_blue = !is_red
                        && (m.blue_fleet_boss_id == Some(fl.boss_id)
                            || m.blue_players.iter().any(|p| fl.members.contains(&p.character_id)));
                    if is_blue {
                        m.blue_fleet_id = Some(fl.fleet_id);
                        m.blue_fleet_boss_id = Some(fl.boss_id);
                        if !m.member_list_locked_blue {
                            for &mcid in &fl.members {
                                if !m.blue_players.iter().any(|p| p.character_id == mcid) {
                                    m.blue_players.push(resolve_pilot(ctx, snap, mcid));
                                }
                            }
                        }
                    }
                }
                m.red_players = m.red_players.iter().map(|p| resolve_pilot(ctx, snap, p.character_id)).collect();
                m.blue_players = m.blue_players.iter().map(|p| resolve_pilot(ctx, snap, p.character_id)).collect();
                for roster in [&m.red_players, &m.blue_players] {
                    for p in roster {
                        if is_ship_type_banned(m, p.ship_type_id) {
                            return Err(BridgeRpcError {
                                code: "TourneyShipTypeBanned".into(),
                                message: format!("Ship type {} is banned in this tournament match", p.ship_type_id),
                                client_error: None,
                            });
                        }
                    }
                    let pts: i64 = roster.iter().map(|p| p.points).sum();
                    if m.max_points > 0 && pts > m.max_points {
                        return Err(BridgeRpcError {
                            code: "TourneyMaxPointsExceeded".into(),
                            message: format!("Team point total {pts} exceeds match max_points {}", m.max_points),
                            client_error: None,
                        });
                    }
                }
                m.fleet_details_updated = true;
                save_store(snap, &store, now_unix);
                Ok(PyRep::Bool(true))
            })
        }
        _ => return tourney_arena::handle(ctx, session, service, method, args, kwargs).await,
    };

    Some(res)
}

#[derive(Debug, Clone, Copy)]
enum TourneyRestriction {
    Warp,
    Drone,
    Lock,
    Move,
}

fn check_tourney_restriction(
    ctx: &ServerContext,
    solarsystem_id: u32,
    char_id: i64,
    kind: TourneyRestriction,
) -> Result<(), BridgeRpcError> {
    maybe_sync_expired_countdowns(ctx, ctx.now_unix());
    ctx.db.with_snapshot(|snap| {
        for m in snap.tourney_state.matches.values() {
            if m.solar_system_id == solarsystem_id as i64
                && matches!(m.state, TourneyMatchState::Countdown | TourneyMatchState::InProgress)
            {
                let is_participant = m.red_players.iter().any(|p| p.character_id == char_id)
                    || m.blue_players.iter().any(|p| p.character_id == char_id);
                if is_participant {
                    let (restricted, code, msg) = match kind {
                        TourneyRestriction::Warp => (m.warp_restrict, "WarpRestrictedInTourney", "Warping is restricted for tournament participants in arena"),
                        TourneyRestriction::Drone => (m.drone_restrict, "DroneRestrictedInTourney", "Drone launch is restricted for tournament participants in arena"),
                        TourneyRestriction::Lock => (m.lock_restrict, "LockRestrictedInTourney", "Target locking is restricted for tournament participants in arena"),
                        TourneyRestriction::Move => (m.move_restrict, "MoveRestrictedInTourney", "Ship movement is restricted for tournament participants in arena"),
                    };
                    if restricted {
                        return Err(BridgeRpcError { code: code.into(), message: msg.into(), client_error: None });
                    }
                }
            }
        }
        Ok(())
    })
}

pub fn check_tourney_warp_restricted(ctx: &ServerContext, solarsystem_id: u32, char_id: i64) -> Result<(), BridgeRpcError> {
    check_tourney_restriction(ctx, solarsystem_id, char_id, TourneyRestriction::Warp)
}

pub fn check_tourney_drone_restricted(ctx: &ServerContext, solarsystem_id: u32, char_id: i64) -> Result<(), BridgeRpcError> {
    check_tourney_restriction(ctx, solarsystem_id, char_id, TourneyRestriction::Drone)
}

pub fn check_tourney_lock_restricted(ctx: &ServerContext, solarsystem_id: u32, char_id: i64) -> Result<(), BridgeRpcError> {
    check_tourney_restriction(ctx, solarsystem_id, char_id, TourneyRestriction::Lock)
}

pub fn check_tourney_move_restricted(ctx: &ServerContext, solarsystem_id: u32, char_id: i64) -> Result<(), BridgeRpcError> {
    check_tourney_restriction(ctx, solarsystem_id, char_id, TourneyRestriction::Move)
}

fn ruleset_allowed_ship_types(
    sde: &eve_sde::SdeRegistry,
    ruleset_id: i64,
    excluded_bans: &[i64],
) -> Vec<i64> {
    let mut allowed: Vec<i64> = sde
        .types
        .values()
        .filter(|t| {
            let group_ok = match ruleset_id {
                1 => matches!(t.group_id, 25 | 324 | 420 | 830 | 831 | 834 | 893 | 1305),
                2 => matches!(t.group_id, 26 | 358 | 419 | 540 | 832 | 833 | 894 | 906 | 1201 | 1202),
                _ => matches!(t.group_id, 25 | 26 | 27 | 324 | 358 | 419 | 420 | 540 | 830 | 831 | 832 | 833 | 834 | 893 | 894 | 906 | 1201 | 1202 | 1305),
            };
            t.category_id == 6
                && t.published
                && group_ok
                && !excluded_bans.contains(&i64::from(t.type_id))
        })
        .map(|t| i64::from(t.type_id))
        .collect();
    allowed.sort_unstable();
    allowed.dedup();
    allowed
}

#[cfg(test)] #[path = "tourney_service_tests.rs"]
mod tourney_service_tests;

#[path = "tourney_service_cov_unit_tests.rs"]
#[cfg(test)]
mod tourney_service_cov_unit_tests;

#[cfg(test)]
#[path = "r8_shard_c_exploit_regression_tests.rs"]
mod r8_shard_c_exploit_regression_tests;

#[cfg(test)]
#[path = "tourney_service_edges2_tests.rs"]
mod tourney_service_edges2_tests;



