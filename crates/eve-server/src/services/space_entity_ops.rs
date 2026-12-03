//! `space_entity_ops` — Grid entity interaction, drone anchoring, behavior tree debugging, and shipping storage (`entity`).
//!
// parity: feat:drones.unanchor-deployable, feat:npc.behavior-tree-debugging, feat:npc.spawn-pool-enemy-clusters
// parity: feat:npc.extra-fleet-members, feat:cargo.shipping-unit-storage
// parity: rpc:beyonce.CmdFleetRegroup, rpc:beyonce.CmdFleetTagTarget, rpc:beyonce.CmdGotoBookmark
// parity: rpc:beyonce.CmdSelfDestructStructure, rpc:beyonce.CmdAbortSelfDestructStructure
// parity: rpc:beyonce.GetFleetLocationAndInfo, rpc:beyonce.GetFleetState, rpc:beyonce.GetRelativity
// parity: rpc:beyonce.GetContainerExpiryDate, rpc:beyonce.GetCapacityOfSiphon, rpc:beyonce.GetOperationSpawnpointPosition

#![forbid(unsafe_code)]

use std::collections::{BTreeSet, HashMap};
use glam::DVec3;
use eve_db::types::FleetRole;
use eve_destiny::MovementMode;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};

use crate::router::{BoundObjectEntry, ServerContext};
use crate::services::combat_crimewatch::extended_npcs_in_system;
use crate::services::inventory_fitting::fitting_containers_ships::{self, rpc_err};

fn fleet_of(snap: &eve_db::WorldStateSnapshot, char_id: i64) -> Option<i64> {
    snap.fleets.values().find(|f| f.members.contains(&char_id)).map(|f| f.fleet_id)
}

fn handle_structure_self_destruct(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    initiate: bool,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let structure_id = match crate::router::RpcArgs::positional(args).req_positive_i64(0, "structureID") {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let now = ctx.now_unix();
    let res = ctx.db.try_with_mut_snapshot(|snap| {
        let actor = eve_db::CorpActor::resolve_at(snap, &ctx.sde, char_id, Some(structure_id), now);
        let Some(st) = snap.structures.get_mut(&structure_id) else {
            return Err(BridgeRpcError {
                code: "StructureNotFound".into(),
                message: format!("Structure {structure_id} not found"),
                client_error: None,
            });
        };
        let has_role = session.has_gm_role()
            || (actor.corp_id == st.owner_corp_id
                && actor.is_director_or(eve_db::corp_roles::ROLE_STATION_MANAGER));
        if !has_role {
            let action = if initiate { "initiate" } else { "abort" };
            return Err(BridgeRpcError {
                code: "CrpAccessDenied".into(),
                message: format!("Director, Station Manager, or CEO role required to {action} self-destruct"),
                client_error: None,
            });
        }
        st.self_destruct_at_unix = initiate.then_some(now + 1200);
        Ok(())
    });
    match res {
        Ok(()) => Some(Ok(PyRep::None)),
        Err(e) => Some(Err(e)),
    }
}

pub async fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if !matches!(service, "entity" | "beyonce") {
        return None;
    }

    match (service, method) {
        ("entity", "CmdUnanchor") => {
            Some(handle_cmd_unanchor(ctx, session, bound_entry, args, kwargs).await)
        }
        ("entity", "EnableBehaviorDebugging") => {
            Some(handle_enable_behavior_debugging(ctx, session, args, kwargs))
        }
        ("entity", "DisableBehaviorDebugging") => {
            Some(handle_disable_behavior_debugging(ctx, session, args, kwargs))
        }
        ("entity", "GetBehaviorTreeManager") => {
            Some(handle_get_behavior_tree_manager(ctx, session, bound_entry, args, kwargs))
        }
        ("entity", "GetDebugSpawnPoolFleetEnemyClusters") => {
            Some(handle_get_debug_enemy_clusters(ctx, session, bound_entry, args, kwargs).await)
        }
        ("entity", "GetExtraFleetMembers") => {
            Some(handle_get_extra_fleet_members(ctx, session, bound_entry, args, kwargs))
        }
        ("entity", "OpenShippingUnitStorage") => {
            Some(handle_open_shipping_unit_storage(ctx, session, bound_entry, args, kwargs).await)
        }
        ("beyonce", "CmdAbandonLoot") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let target_ids: Vec<i64> = match args.first() {
                Some(PyRep::List(list) | PyRep::Tuple(list)) => list.iter().filter_map(|x| x.as_i64()).collect(),
                Some(v) => v.as_i64().into_iter().collect(),
                None => Vec::new(),
            };
            if target_ids.is_empty() {
                return Some(Err(BridgeRpcError { code: "ItemNotFound".into(), message: "No wreck/container IDs provided".into(), client_error: None }));
            }
            let Some(sys_id) = session.solar_system_id else {
                return Some(Err(BridgeRpcError { code: "NoSolarSystem".into(), message: "Session has no active solar system".into(), client_error: None }));
            };
            let res: Result<Vec<(i64, u32, u32, u32, bool, i64, Option<String>)>, BridgeRpcError> = ctx.db.try_with_mut_snapshot(|snap| {
                let mut metas = Vec::new();
                for &tid in &target_ids {
                    let Some(it) = snap.items.get(&tid).cloned() else {
                        return Err(BridgeRpcError { code: "ItemNotFound".into(), message: format!("Item {tid} not found"), client_error: None });
                    };
                    if it.owner_id != char_id {
                        return Err(BridgeRpcError { code: "AccessDenied".into(), message: "Only item owner can abandon loot".into(), client_error: None });
                    }
                    if it.location_id != sys_id as i64 {
                        return Err(BridgeRpcError { code: "ItemNotInSpace".into(), message: "Item must be in space to be abandoned".into(), client_error: None });
                    }
                    let (grp, cat) = ctx.sde.types.get(&it.type_id).map(|t| (t.group_id, t.category_id)).unwrap_or((0, 0));
                    if grp != 186 && grp != 12 && grp != 340 && grp != 448 {
                        return Err(BridgeRpcError { code: "InvalidItemType".into(), message: "Only wrecks and containers in space can be abandoned".into(), client_error: None });
                    }
                    let is_empty = snap.items.items_in_location(tid).next().is_none();
                    let display_name =
                        crate::sp6_lifecycle::resolve_space_item_display_name(snap, &ctx.sde, tid, it.type_id);
                    metas.push((tid, it.type_id, grp, cat, is_empty, it.owner_id, display_name));
                }
                for &(tid, _, _, _, _, _, _) in &metas {
                    if let Some(it) = snap.items.get_mut(&tid) {
                        it.owner_id = 0;
                        it.version += 1;
                    }
                    let child_ids: Vec<i64> = snap
                        .items
                        .items_in_location(tid)
                        .filter(|c| c.owner_id == char_id)
                        .map(|c| c.item_id)
                        .collect();
                    for cid in child_ids {
                        if let Some(c) = snap.items.get_mut(&cid) {
                            c.owner_id = 0;
                            c.version += 1;
                        }
                    }
                    if let Some(c) = snap
                        .combat_crimewatch_state
                        .as_inner_mut()
                        .container_lifetimes
                        .get_mut(&tid)
                    {
                        c.is_abandoned = true;
                        c.owner_id = 0;
                    }
                }
                Ok(metas)
            });
            match res {
                Ok(metas) => {
                    let sys_handle_opt = ctx.systems.get_handle(sys_id);
                    for (tid, type_id, grp, cat, is_empty, prev_owner_id, display_name) in metas {
                        if let Some(ref sys_handle) = sys_handle_opt {
                            let _ = sys_handle
                                .change_slim_item(
                                    tid,
                                    eve_destiny::SlimItemMeta {
                                        group_id: grp,
                                        category_id: cat,
                                        owner_id: 0,
                                        char_id: None,
                                        corp_id: 0,
                                        alliance_id: 0,
                                        security_status: 0.0,
                                        is_cloaked: false,
                                        name: display_name.clone(),
                                        ..Default::default()
                                    },
                                )
                                .await;
                        }
                        let slim_name = display_name.unwrap_or_default();
                        let build_slim_kv = |owner: i64| {
                            crate::router::notify_registry::SlimItemKeyVal::for_space_ship(
                                crate::router::notify_registry::SpaceShipSlimFields {
                                    item_id: tid,
                                    type_id: type_id as i64,
                                    group_id: grp as i64,
                                    category_id: cat as i64,
                                    owner_id: owner,
                                    char_id: None,
                                    corp_id: None,
                                    alliance_id: None,
                                    name: slim_name.clone(),
                                },
                            )
                            .with_extra_pairs([
                                ("securityStatus", PyRep::Real(0.0)),
                                ("isEmpty", PyRep::Bool(is_empty)),
                            ])
                        };
                        if let Some(scene) =
                            crate::router::notify_registry::BallparkScene::try_solar_system(sys_id)
                        {
                            ctx.emit_typed_with_id_type(
                                crate::router::NotificationTarget::SolarSystem(sys_id),
                                "clientID",
                                crate::router::notify_registry::OnSlimItemChange {
                                    scene,
                                    old_slim: crate::router::notify_registry::ToNotifyArg::into_notify_arg(build_slim_kv(prev_owner_id)),
                                    new_slim: build_slim_kv(0),
                                },
                            );
                        }
                    }
                    let first_id = target_ids[0];
                    Some(Ok(PyRep::keyval([
                        ("itemID", PyRep::Integer(first_id)),
                        ("wreckIDs", PyRep::List(target_ids.into_iter().map(PyRep::Integer).collect())),
                        ("abandoned", PyRep::Bool(true)),
                    ])))
                }
                Err(e) => Some(Err(e)),
            }
        }
        ("beyonce", "CmdFleetRegroup") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(sys_id) = session.solar_system_id else {
                return Some(Err(BridgeRpcError {
                    code: "NotInSpace".into(),
                    message: "Caller must be in space".into(),
                    client_error: None,
                }));
            };
            let Some(ship_id) = session.ship_id else {
                return Some(Err(BridgeRpcError {
                    code: "NoActiveShip".into(),
                    message: "Session has no active ship".into(),
                    client_error: None,
                }));
            };
            if let Err(e) = crate::services::structure_control_ops::reject_if_controlling_structure(ctx, ship_id, "issue fleet regroup") {
                return Some(Err(e));
            }
            let fleet_res = ctx.db.with_snapshot(|snap| {
                let fid = fleet_of(snap, char_id)?;
                let fleet = snap.fleets.get(&fid)?;
                let is_boss = fleet.boss_id == char_id;
                let mem = fleet.member_details.get(&char_id)?;
                let is_lead = is_boss || matches!(mem.role, FleetRole::FleetCommander | FleetRole::WingCommander | FleetRole::SquadCommander);
                if !is_lead {
                    return None;
                }
                let subordinates: Vec<(i64, i64)> = fleet.members.iter().filter_map(|&mid| {
                    if mid == char_id {
                        return None;
                    }
                    let m = fleet.member_details.get(&mid)?;
                    if !m.accepts_regroup {
                        return None;
                    }
                    let in_scope = match mem.role {
                        FleetRole::FleetCommander => is_boss || m.role != FleetRole::FleetCommander,
                        FleetRole::WingCommander => m.wing_id == mem.wing_id && !matches!(m.role, FleetRole::FleetCommander | FleetRole::WingCommander),
                        FleetRole::SquadCommander => m.squad_id == mem.squad_id && m.role == FleetRole::SquadMember,
                        _ => is_boss,
                    };
                    if !in_scope {
                        return None;
                    }
                    let ch = snap.characters.get(&mid)?;
                    if ch.solar_system_id != sys_id || ch.active_ship_id == 0 || snap.structures.contains_key(&ch.active_ship_id) {
                        return None;
                    }
                    Some((mid, ch.active_ship_id))
                }).collect();
                Some((fid, subordinates))
            });
            let Some((_fleet_id, subordinates)) = fleet_res else {
                return Some(Err(BridgeRpcError {
                    code: "FleetAccessDenied".into(),
                    message: "Only fleet commanders can issue regroup".into(),
                    client_error: None,
                }));
            };
            if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
                let cmd_pos = sys_handle.get_ball_snapshot(ship_id).await.ok().flatten().map(|(_, b)| b.position);
                for (m_char, m_ship) in subordinates {
                    let sub_pos = sys_handle.get_ball_snapshot(m_ship).await.ok().flatten().map(|(_, b)| b.position);
                    let on_grid = match (cmd_pos, sub_pos) {
                        (Some(cp), Some(sp)) => cp.distance(sp) <= 500_000.0,
                        _ => false,
                    };
                    if on_grid {
                        if let Ok((_, events)) = sys_handle
                            .set_movement_mode_breaking_protection(
                                m_ship,
                                Some(m_char),
                                MovementMode::Follow { target_id: ship_id, range: 1_000.0 },
                                crate::system_actor::ProtectionBreakReason::SubwarpMovement,
                                ctx.now_unix(),
                            )
                            .await
                        {
                            super::space_destiny::emit_protection_break_notifications(
                                ctx, m_char, m_ship, &events,
                            );
                        }
                    }
                }
            }
            Some(Ok(PyRep::None))
        }
        ("beyonce", "CmdFleetTagTarget") => {
            // parity: feat:fleet.target-tagging
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let Some(target_id) = args.first().and_then(|a| a.as_i64()).filter(|&id| id > 0) else {
                return Some(Err(BridgeRpcError { code: "InvalidArgument".into(), message: "CmdFleetTagTarget requires a positive target itemID".into(), client_error: None }));
            };
            let raw_tag = args.get(1).and_then(|a| match a { PyRep::String(s) => Some(s.trim().to_string()), PyRep::Integer(i) => Some(i.to_string()), _ => None }).unwrap_or_default();
            let tag_str = raw_tag.to_ascii_uppercase();
            let Some(fid) = session.fleet_id.or_else(|| ctx.db.with_snapshot(|s| fleet_of(s, char_id))) else {
                return Some(Err(BridgeRpcError { code: "NotInFleet".into(), message: "Character is not in a fleet".into(), client_error: None }));
            };
            let is_lead = ctx.db.with_snapshot(|snap| {
                let fleet = snap.fleets.get(&fid)?;
                let mem = fleet.member_details.get(&char_id)?;
                Some(fleet.boss_id == char_id || matches!(mem.role, FleetRole::FleetCommander | FleetRole::WingCommander | FleetRole::SquadCommander))
            }).unwrap_or(false);
            if !is_lead {
                return Some(Err(BridgeRpcError { code: "FleetAccessDenied".into(), message: "Only fleet commanders can tag targets".into(), client_error: None }));
            }
            if !tag_str.is_empty() {
                if tag_str.len() != 1 || !tag_str.chars().all(|c| c.is_ascii_uppercase() || ('1'..='9').contains(&c)) {
                    return Some(Err(BridgeRpcError { code: "InvalidTargetTag".into(), message: format!("Target tag '{raw_tag}' must be A-Z or 1-9"), client_error: None }));
                }
                let Some(sys_id) = session.solar_system_id else { return Some(Err(BridgeRpcError::user_error("NotInSpace"))) };
                let Some(ship_id) = session.ship_id else { return Some(Err(BridgeRpcError::user_error("NoActiveShip"))) };
                let is_locked = match ctx.systems.get_handle(sys_id) {
                    Some(sys_handle)
                        if matches!(
                            (
                                sys_handle.get_ball_position_sync(ship_id),
                                sys_handle.get_ball_position_sync(target_id),
                            ),
                            (Some(sp), Some(tp)) if sp.distance(tp) <= 8_000_000.0
                        ) =>
                    {
                        sys_handle
                            .get_target_locks(ship_id)
                            .await
                            .map(|locks| locks.iter().any(|l| l.target_id == target_id && l.locked))
                            .unwrap_or(false)
                    }
                    _ => {
                        return Some(Err(BridgeRpcError {
                            code: "TargetNotOnGrid".into(),
                            message: format!("Target {target_id} is not on grid with caller"),
                            client_error: None,
                        }));
                    }
                };
                if !is_locked {
                    return Some(Err(BridgeRpcError { code: "TargetNotLocked".into(), message: format!("Target {target_id} must be locked before tagging"), client_error: None }));
                }
            }
            {
                let mut ex = ctx.fleet_extras.lock().unwrap();
                let tags = ex.target_tags.entry(fid).or_default();
                if tag_str.is_empty() {
                    tags.remove(&target_id);
                } else {
                    tags.retain(|&tid, existing| tid != target_id && existing != &tag_str);
                    tags.insert(target_id, tag_str);
                }
            }
            let fleet_state = crate::services::fleet_social::fleet_social_notify::build_fleet_state_keyval(ctx, Some(fid), char_id, 1.0, 1.0, 1.0);
            ctx.emit_typed_with_id_type(
                crate::router::NotificationTarget::Fleet(fid),
                "fleetid",
                crate::router::notify_registry::OnFleetStateChange { fleet_state },
            );
            Some(Ok(PyRep::None))
        }
        ("beyonce", "CmdGotoBookmark") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if session.station_id.is_some() || session.structure_id.is_some() {
                return Some(Err(BridgeRpcError {
                    code: "NotInSpace".into(),
                    message: "Docked callers cannot navigate to bookmark".into(),
                    client_error: None,
                }));
            }
            let Some(sys_id) = session.solar_system_id else {
                return Some(Err(BridgeRpcError {
                    code: "NotInSpace".into(),
                    message: "Session has no active solar system".into(),
                    client_error: None,
                }));
            };
            if (32_000_000..=32_999_999).contains(&sys_id) {
                return Some(Err(BridgeRpcError {
                    code: "CannotWarpInAbyssalSpace".into(),
                    message: "Bookmarks and warp navigation are disabled inside Abyssal Deadspace".into(),
                    client_error: None,
                }));
            }
            if sys_id == 30_100_000 {
                return Some(Err(BridgeRpcError::from_user_key(eve_proto::UserErrorKey::DunBlacklistCannotWarp)));
            }
            let Some(ship_id) = session.ship_id else {
                return Some(Err(BridgeRpcError {
                    code: "NoActiveShip".into(),
                    message: "Session has no active ship".into(),
                    client_error: None,
                }));
            };
            if let Err(e) = crate::services::tactical_modules::check_ship_navigation_lock(ctx, ship_id, "align to bookmark") {
                return Some(Err(e));
            }
            if let Err(e) = crate::services::structure_control_ops::reject_if_controlling_structure(ctx, ship_id, "navigate to bookmark") {
                return Some(Err(e));
            }
            let bm_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
            let now_unix = ctx.now_unix();
            let bm_res = ctx.db.with_snapshot(|s| -> Result<eve_db::BookmarkRecord, BridgeRpcError> {
                let Some(bm) = s.bookmarks.get(&bm_id).cloned() else {
                    return Err(BridgeRpcError {
                        code: "BookmarkNotFound".into(),
                        message: format!("Bookmark {bm_id} not found"),
                        client_error: None,
                    });
                };
                if crate::services::fleet_social::is_bookmark_expired_in_snap(s, bm_id, now_unix) {
                    return Err(BridgeRpcError {
                        code: "BookmarkExpired".into(),
                        message: format!("Bookmark {bm_id} has expired"),
                        client_error: None,
                    });
                }
                let caller_corp = session
                    .corporation_id
                    .or_else(|| s.characters.get(&char_id).map(|c| c.corporation_id))
                    .unwrap_or(0);
                let has_acl = bm.folder_id.and_then(|fid| s.bookmark_folders.get(&fid)).is_some_and(|f| {
                    crate::services::fleet_social::fleet_social_access_group_bookmarks::folder_access_level(
                        s, session, char_id, f,
                    ) >= crate::services::fleet_social::fleet_social_access_group_bookmarks::AccessLevel::Use
                });
                let can_access = bm.owner_id == char_id
                    || (caller_corp != 0 && caller_corp == bm.owner_id)
                    || has_acl
                    || (bm.is_shared && bm.folder_id.is_none());
                if !can_access {
                    return Err(BridgeRpcError {
                        code: "AccessDenied".into(),
                        message: "Cannot access bookmark".into(),
                        client_error: None,
                    });
                }
                Ok(bm)
            });
            let bm = match bm_res {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if bm.solar_system_id != sys_id {
                return Some(Err(BridgeRpcError::invalid_navigation_target(
                    Some(bm_id),
                    "bookmark_wrong_solar_system",
                    format!("Bookmark {bm_id} is in another solar system"),
                )));
            }
            let Some(handle) = ctx.systems.get_handle(sys_id) else {
                return Some(Err(BridgeRpcError::ship_not_in_space(
                    ship_id,
                    Some(char_id),
                    Some(sys_id),
                    "CmdGotoBookmark",
                    "Active ship is not spawned in Ballpark",
                )));
            };
            let dest = DVec3::new(bm.x, bm.y, bm.z);
            let (_, ball) = match handle.get_ball_snapshot(ship_id).await {
                Ok(Some(v)) => v,
                _ => {
                    return Some(Err(BridgeRpcError::ship_not_in_space(
                        ship_id,
                        Some(char_id),
                        Some(sys_id),
                        "CmdGotoBookmark",
                        "Active ship is not spawned in Ballpark",
                    )));
                }
            };
            let cur_pos = ball.position;
            let dist = (dest - cur_pos).length();
            let warp_cmd = if dist >= 150_000.0 {
                eve_proto::WarpCommand::WarpTo
            } else {
                eve_proto::WarpCommand::SubwarpBookmarkGoto
            };
            let warp_decision = match crate::services::nav_warp_interdiction::evaluate_warp_command_decision(
                Some(&handle),
                &ball,
                warp_cmd,
                "CmdGotoBookmark",
                true,
            ) {
                Ok(d) => d,
                Err(e) => return Some(Err(e)),
            };
            if dist >= 150_000.0 {
                if let Err(e) = crate::services::nav_warp_interdiction::execute_agency_content_warp(
                    ctx,
                    &handle,
                    char_id,
                    ship_id,
                    sys_id,
                    &ball,
                    dest,
                )
                .await
                {
                    return Some(Err(e));
                }
            } else {
                if crate::services::tactical_modules::has_lance_caster_lock(ctx, ship_id) {
                    return Some(Err(BridgeRpcError {
                        code: "CantMoveWhileModuleActive".into(),
                        message: "Ship is immobilized while superweapon warmup or 5-minute Lance caster lock is active".into(),
                        client_error: None,
                    }));
                }
                if ball.max_velocity <= 1e-9
                    && (crate::services::space_navigation_advanced::check_immobilizing_module_active(
                        ctx,
                        ship_id,
                        "maneuver",
                    )
                    .is_err()
                        || crate::services::inventory_fitting::fitting_cyno_portal::is_ship_cyno_active(
                            ctx, ship_id,
                        ))
                {
                    return Some(Err(BridgeRpcError {
                        code: "CantMoveWhileModuleActive".into(),
                        message: "Ship is immobilized while superweapon warmup, siege/bastion, or cynosural field is active".into(),
                        client_error: None,
                    }));
                }
                if let Err(e) = crate::services::space_destiny::space_nav_travel::ensure_not_mjd_spooling(
                    &handle, ship_id,
                )
                .await
                {
                    return Some(Err(e));
                }
                match warp_decision {
                    crate::services::nav_warp_interdiction::WarpCommandCheck::Proceed => {
                        let res = handle
                            .goto_point_breaking_protection(
                                ship_id,
                                Some(char_id),
                                dest,
                                crate::system_actor::ProtectionBreakReason::SubwarpMovement,
                                ctx.now_unix(),
                            )
                            .await;
                        if let Err(e) = crate::services::space_destiny::space_nav_travel::finish_movement_breaking_protection(
                            ctx, char_id, ship_id, res,
                        ) {
                            return Some(Err(e));
                        }
                        let _ = crate::sp6_lifecycle::maybe_abort_safe_logoff_on_action(
                            ctx,
                            char_id,
                            "SAFE_LOGOFF_ABORT_MOVING",
                        );
                        crate::services::space_destiny::space_nav_travel::sync_ship_cloak_and_mjfg_after_movement(
                            ctx, char_id, sys_id, ship_id,
                        )
                        .await;
                        let _ = crate::services::pve_dungeon_runtime::on_dungeon_approach(
                            ctx, char_id, sys_id, ship_id, None,
                        )
                        .await;
                    }
                    crate::services::nav_warp_interdiction::WarpCommandCheck::DeferredUntilWarpEnd => {
                        if let Err(e) = crate::services::nav_warp_interdiction::commit_deferred_warp_command(
                            &handle,
                            ship_id,
                            eve_proto::WarpPhaseKind::Decelerating,
                            "CmdGotoBookmark",
                            crate::system_actor::PendingPostWarpAction::GotoPoint {
                                point: dest,
                            },
                        )
                        .await
                        {
                            return Some(Err(e));
                        }
                    }
                    crate::services::nav_warp_interdiction::WarpCommandCheck::NoopSuccess => {}
                }
            }
            Some(Ok(PyRep::None))
        }
        ("beyonce", "CmdSelfDestructStructure") => {
            handle_structure_self_destruct(ctx, session, args, true)
        }
        ("beyonce", "CmdAbortSelfDestructStructure") => {
            handle_structure_self_destruct(ctx, session, args, false)
        }
        ("beyonce", "CmdTransferCorpAssetOwnership") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let rpc = crate::router::RpcArgs::positional(args);
            let item_id = match rpc.req_positive_i64(0, "itemID") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let target_corp_id = match rpc.req_i64(1, "targetCorpID") {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            // Protocol security: CEO or Director role required to transfer corporate property.
            let now = ctx.now_unix();
            let (caller_corp, has_role) = ctx.db.with_snapshot(|snap| {
                let actor = eve_db::CorpActor::resolve(snap, &ctx.sde, char_id, now);
                (actor.corp_id, actor.is_director())
            });
            if !has_role || caller_corp == 0 {
                return Some(Err(BridgeRpcError { code: "CrpAccessDenied".into(), message: "Director or CEO role required to transfer corporation assets".into(), client_error: None }));
            }
            // Space mechanics: Caller must be actively uncloaked in space (not docked in station/structure).
            if session.solar_system_id.is_none() || session.station_id.is_some() || session.structure_id.is_some() {
                return Some(Err(BridgeRpcError { code: "NotInSpace".into(), message: "Caller must be in space (not docked)".into(), client_error: None }));
            }
            let sys_id = session.solar_system_id.unwrap();
            let released = ctx.db.try_with_mut_snapshot(|snap| {
                // Invariant: Target corporation must be an existing player corporation (preventing transfer to NPC corps).
                if target_corp_id <= 0 || !snap.corporations.contains_key(&target_corp_id) || ctx.sde.npc_corporations.contains_key(&target_corp_id) {
                    return Err(BridgeRpcError { code: "InvalidTargetCorporation".into(), message: format!("Target {target_corp_id} must be an existing player corporation"), client_error: None });
                }
                let target_accepts = snap
                    .corp_governance
                    .get(&target_corp_id)
                    .map(|g| if g.accept_structures_set { g.accept_structures } else { true })
                    .unwrap_or(true);
                if !target_accepts {
                    return Err(BridgeRpcError {
                        code: "CorpDoesNotAcceptStructures".into(),
                        message: format!("Target corporation {target_corp_id} does not accept structure transfers"),
                        client_error: None,
                    });
                }
                let mut transferred = false;
                let mut released = Vec::new();
                if snap.structures.contains_key(&item_id) {
                    released = super::station_structure::structure_upwell_ops::transfer_structure_corp_ownership_in_snap(
                        snap,
                        item_id,
                        caller_corp,
                        target_corp_id,
                        sys_id,
                    )?;
                    transferred = true;
                }
                if let Some(it) = snap.items.get_mut(&item_id) {
                    if it.owner_id != caller_corp {
                        return Err(BridgeRpcError { code: "CrpAccessDenied".into(), message: "Item is not owned by caller's corporation".into(), client_error: None });
                    }
                    if it.location_id != sys_id as i64 || it.flag != eve_db::InventoryFlag::None {
                        return Err(BridgeRpcError { code: "ItemNotInSpace".into(), message: "Item must be in space in caller's solar system".into(), client_error: None });
                    }
                    it.owner_id = target_corp_id;
                    it.version += 1;
                    transferred = true;
                }
                if !transferred {
                    return Err(BridgeRpcError { code: "ItemNotFound".into(), message: format!("In-space corporation asset {item_id} not found"), client_error: None });
                }
                Ok(released)
            });
            let released = match released {
                Ok(r) => r,
                Err(e) => return Some(Err(e)),
            };
            crate::services::structure_control_ops::notify_released_structure_controllers(ctx, &released);
            Some(Ok(PyRep::keyval([
                ("itemID", PyRep::Integer(item_id)),
                ("ownerID", PyRep::Integer(target_corp_id)),
            ])))
        }
        ("beyonce", "CmdTurboDock") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            // Administrative command: GM role strictly required.
            if !session.has_gm_role() {
                return Some(Err(BridgeRpcError::insufficient_role_with_code(
                    "GmRoleRequired",
                    eve_db::service_roles::ROLE_GM_MASK,
                    session.role,
                    "CmdTurboDock",
                    "CmdTurboDock requires GM role",
                )));
            }
            if let Some(ship_id) = session.ship_id {
                if let Err(e) = crate::services::tactical_modules::check_ship_navigation_lock(ctx, ship_id, "dock")
                    .and_then(|()| crate::services::space_navigation_advanced::check_immobilizing_module_active(ctx, ship_id, "dock"))
                {
                    return Some(Err(e));
                }
            }
            let target_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
            let is_sde_station = ctx.sde.stations.contains_key(&target_id);
            let is_struct = ctx.db.with_snapshot(|snap| snap.structures.contains_key(&target_id));
            if !is_sde_station && !is_struct {
                return Some(Err(BridgeRpcError { code: "DockTargetNotFound".into(), message: format!("Station or structure {target_id} not found"), client_error: None }));
            }
            if let (Some(sys_id), Some(ship_id)) = (session.solar_system_id, session.ship_id) {
                if let Some(handle) = ctx.systems.get_handle(sys_id) {
                    if let Ok(Some((_, ball))) = handle.get_ball_snapshot(ship_id).await {
                        if matches!(ball.mode, eve_destiny::MovementMode::Warp { .. }) {
                            let _ = handle.force_stop_warp(ship_id);
                            crate::services::space_destiny::clear_warp_tracking(
                                &handle,
                                ship_id,
                            );
                        }
                    }
                    handle.clear_warp_stopped_at(ship_id);
                }
            }
            // Game mechanics: Despawn active ship ball from physics simulation and commit atomic dock transition.
            let dock_spec = crate::router::SessionTransitionSpec::for_kind(
                char_id,
                crate::router::TransitionKind::Dock { dock_id: target_id, is_structure: is_struct },
                "turbo_dock",
            )
            .with_validate_destination(false)
            .with_emit_on_session_changed(false);
            let _ = ctx.execute_session_transition(Some(session), dock_spec).await;
            Some(Ok(PyRep::keyval([
                ("locationID", PyRep::Integer(target_id)),
                ("docked", PyRep::Bool(true)),
            ])))
        }
        ("beyonce", "GetCapacityOfSiphon") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let unit_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
            if let Err(e) = authorize_space_siphon_or_container(
                ctx,
                session,
                char_id,
                unit_id,
                SpaceInspectKind::Siphon,
            ) {
                return Some(Err(e));
            }
            let ratio_res = ctx.db.with_snapshot(|s| {
                let it = s.items.get(&unit_id)?;
                let cap = ctx.sde.types.get(&it.type_id).map(|t| t.capacity).unwrap_or(1200.0);
                if cap <= 0.0 {
                    return Some(0.0);
                }
                let used: f64 = s.items.items_in_location(unit_id)
                    .map(|i| ctx.sde.types.get(&i.type_id).map(|t| t.volume).unwrap_or(0.1) * (i.quantity.max(1) as f64))
                    .sum();
                Some((used / cap).clamp(0.0, 1.0))
            });
            let Some(ratio) = ratio_res else {
                return Some(Err(BridgeRpcError {
                    code: "ItemNotFound".into(),
                    message: format!("Siphon unit {unit_id} not found"),
                    client_error: None,
                }));
            };
            Some(Ok(PyRep::keyval([
                ("capacity", PyRep::Real(1_000.0)),
                ("used", PyRep::Real(ratio * 1_000.0)),
            ])))
        }
        ("beyonce", "GetContainerExpiryDate") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let item_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
            if let Err(e) = authorize_space_siphon_or_container(
                ctx,
                session,
                char_id,
                item_id,
                SpaceInspectKind::Container,
            ) {
                return Some(Err(e));
            }
            let (in_items, expiry_unix) = ctx.db.with_snapshot(|s| {
                (
                    s.items.contains_key(&item_id),
                    s.combat_crimewatch_state
                        .container_lifetimes
                        .get(&item_id)
                        .map(|c| c.created_unix + c.lifetime_secs),
                )
            });
            let Some(exp) = expiry_unix.or_else(|| if in_items { Some(ctx.now_unix() + 7200) } else { None }) else {
                return Some(Err(BridgeRpcError {
                    code: "ContainerNotFound".into(),
                    message: format!("Container {item_id} not found or has no expiry"),
                    client_error: None,
                }));
            };
            let expiry_ft = crate::sp6_lifecycle::unix_to_filetime(exp);
            Some(Ok(PyRep::Integer(expiry_ft)))
        }
        ("beyonce", "GetFleetLocationAndInfo") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let mut items = Vec::new();
            if let Some(fid) = session.fleet_id.or_else(|| ctx.db.with_snapshot(|s| fleet_of(s, char_id))) {
                let member_ids = ctx.db.with_snapshot(|s| s.fleets.get(&fid).map(|f| f.members.clone())).unwrap_or_default();
                for mid in member_ids {
                    let member_info = ctx.db.with_snapshot(|s| {
                        let ch = s.characters.get(&mid)?;
                        let st = s.items.get(&ch.active_ship_id).map(|i| i.type_id).unwrap_or(0);
                        Some((ch.solar_system_id, ch.active_ship_id, st))
                    });
                    if let Some((m_sys, m_ship, m_ship_type)) = member_info {
                        let pos = if m_sys != 0 && m_ship != 0 {
                            ctx.systems
                                .get_handle(m_sys)
                                .and_then(|handle| handle.get_ball_position_sync(m_ship))
                                .unwrap_or(DVec3::ZERO)
                        } else {
                            DVec3::ZERO
                        };
                        items.push((
                            PyRep::Integer(mid),
                            PyRep::keyval([
                                ("characterID", PyRep::Integer(mid)),
                                ("solarSystemID", PyRep::Integer(m_sys as i64)),
                                ("shipTypeID", PyRep::Integer(m_ship_type as i64)),
                                ("pos", PyRep::Tuple(vec![PyRep::Real(pos.x), PyRep::Real(pos.y), PyRep::Real(pos.z)])),
                            ]),
                        ));
                    }
                }
            }
            Some(Ok(PyRep::Dict(items)))
        }
        ("beyonce", "GetFleetState") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let fleet_state = ctx.db.with_snapshot(|s| {
                let fid = session.fleet_id.or_else(|| fleet_of(s, char_id))?;
                let fleet = s.fleets.get(&fid)?;
                let mem = fleet.member_details.get(&char_id)?;
                let is_boss = fleet.boss_id == char_id;
                let is_leader = is_boss || matches!(mem.role, FleetRole::FleetCommander);
                Some((
                    fid,
                    is_leader,
                    fleet.boss_id,
                    mem.wing_id.unwrap_or(0),
                    mem.squad_id.unwrap_or(0),
                    mem.role as u8,
                ))
            });
            let Some((fid, is_leader, leader_id, wing_id, squad_id, role)) = fleet_state else {
                return Some(Ok(PyRep::None));
            };
            let tags_dict = ctx
                .fleet_extras
                .lock()
                .unwrap()
                .target_tags
                .get(&fid)
                .map(|m| m.iter().map(|(&tid, t)| (PyRep::Integer(tid), PyRep::String(t.clone()))).collect::<Vec<_>>())
                .unwrap_or_default();
            Some(Ok(PyRep::keyval([
                ("fleetID", PyRep::Integer(fid)),
                ("isLeader", PyRep::Bool(is_leader)),
                ("leaderID", PyRep::Integer(leader_id)),
                ("wingID", PyRep::Integer(wing_id)),
                ("squadID", PyRep::Integer(squad_id)),
                ("role", PyRep::Integer(role as i64)),
                ("booster", PyRep::Integer(0)),
                ("targetTags", PyRep::Dict(tags_dict)),
            ])))
        }
        ("beyonce", "GetOperationSpawnpointPosition") => {
            let (_, _char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(sys_id) = session.solar_system_id else {
                return Some(Err(BridgeRpcError {
                    code: "NotInSpace".into(),
                    message: "Session has no active solar system".into(),
                    client_error: None,
                }));
            };
            let site_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
            if let Some(handle) = ctx.systems.get_handle(sys_id) {
                if let Ok(Some((_, b))) = handle.get_ball_snapshot(site_id).await {
                    return Some(Ok(PyRep::Tuple(vec![
                        PyRep::Real(b.position.x),
                        PyRep::Real(b.position.y),
                        PyRep::Real(b.position.z),
                    ])));
                }
            }
            let site_pos = ctx.db.with_snapshot(|s| {
                if let Some(st) = s.structures.get(&site_id) {
                    if st.solar_system_id == sys_id {
                        return Some(st.position);
                    }
                }
                if let Some(bm) = s.bookmarks.get(&site_id) {
                    if bm.solar_system_id == sys_id {
                        return Some([bm.x, bm.y, bm.z]);
                    }
                }
                None
            });
            if let Some([x, y, z]) = site_pos {
                return Some(Ok(PyRep::Tuple(vec![
                    PyRep::Real(x),
                    PyRep::Real(y),
                    PyRep::Real(z),
                ])));
            }
            Some(Err(BridgeRpcError {
                code: "SiteNotFound".into(),
                message: format!("Operation site {site_id} not found in system {sys_id}"),
                client_error: None,
            }))
        }
        ("beyonce", "GetRelativity") => {
            let client_stamp = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
            let client_time = args.get(1).and_then(|a| a.as_i64()).unwrap_or(0);
            let _client_destiny_time = args.get(2).and_then(|a| a.as_i64()).unwrap_or(0);
            let _client_bp_time = args.get(3).and_then(|a| a.as_i64()).unwrap_or(0);
            let _client_stamp2 = args.get(4).and_then(|a| a.as_i64()).unwrap_or(0);
            let sync_seq = args.get(5).and_then(|a| a.as_i64()).unwrap_or(0);
            let now_ft = ctx.now_blueos_filetime_ticks();
            let now_ms = (ctx.now_unix() * 1000) as i64;
            let latency = if client_time > 0 && now_ms > client_time { (now_ms - client_time) / 2 } else { 0 };
            let tick = ctx.now_unix() as i64;
            Some(Ok(PyRep::Tuple(vec![
                PyRep::Integer(client_stamp),
                PyRep::Integer(now_ft),
                PyRep::Integer(now_ms),
                PyRep::Integer(latency),
                PyRep::Integer(client_time + latency),
                PyRep::Integer(sync_seq),
                PyRep::Integer(tick),
            ])))
        }
        _ => None,
    }
}

async fn handle_cmd_unanchor(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let Some(sys_id) = session
        .solar_system_id
        .or_else(|| bound_entry.and_then(|b| u32::try_from(b.object_id).ok()))
    else {
        return Err(BridgeRpcError {
            code: "NoSolarSystem".into(),
            message: "Session has no active solar system".into(),
            client_error: None,
        });
    };
    let Some(ship_id) = session.ship_id.or_else(|| {
        ctx.db
            .with_snapshot(|s| s.characters.get(&char_id).map(|c| c.active_ship_id))
    }) else {
        return Err(BridgeRpcError {
            code: "NoActiveShip".into(),
            message: "Session has no active ship".into(),
            client_error: None,
        });
    };

    let target_id = kwargs
        .get("targetID")
        .and_then(|v| v.as_i64())
        .or_else(|| match (args.first(), args.get(1)) {
            (Some(PyRep::List(_items) | PyRep::Tuple(_items)), Some(PyRep::Integer(tid))) => Some(*tid),
            (Some(PyRep::Integer(id)), _) => Some(*id),
            _ => None,
        })
        .or_else(|| bound_entry.map(|b| b.object_id))
        .unwrap_or(0);

    if target_id <= 0 {
        return Err(BridgeRpcError {
            code: "TargetRequired".into(),
            message: "CmdUnanchor requires a targetID".into(),
            client_error: None,
        });
    }

    let unanchor_target = match ctx.systems.get_handle(sys_id) {
        Some(sys_handle) => sys_handle
            .get_ball_snapshot(target_id)
            .await
            .ok()
            .flatten()
            .map(|(_, target_ball)| (sys_handle, target_ball)),
        None => None,
    };
    let Some((sys_handle, target_ball)) = unanchor_target else {
        return Err(BridgeRpcError {
            code: "TargetNotInSpace".into(),
            message: format!("Target ball {target_id} is not in space in system {sys_id}"),
            client_error: None,
        });
    };

    let ship_pos = sys_handle
        .get_ball_snapshot(ship_id)
        .await
        .ok()
        .flatten()
        .map(|(_, b)| b.position)
        .unwrap_or(glam::DVec3::ZERO);
    let dist = ship_pos.distance(target_ball.position);
    if dist > 5_000.0 {
        return Err(BridgeRpcError::target_out_of_range(
            crate::services::inventory_fitting::resolve_target_display_name(ctx, target_id),
            0,
            dist,
            format!("Target {target_id} is {dist:.1} m away (max interaction distance 5,000 m)"),
        ));
    }

    let deny_access = || BridgeRpcError {
        code: "AccessDenied".into(),
        message: format!("Character {char_id} does not own entity {target_id}"),
        client_error: None,
    };
    if ctx.db.with_snapshot(|snap| snap.structures.contains_key(&target_id)) {
        return Err(BridgeRpcError {
            code: "CannotUnanchorStructure".into(),
            message: format!("Structure {target_id} must be unanchored via the structure unanchoring lifecycle"),
            client_error: None,
        });
    }
    match sys_handle.active_drone(target_id).map(|d| d.owner_char_id) {
        Some(owner) => {
            if owner != char_id {
                return Err(deny_access());
            }
        }
        None => ctx.db.with_snapshot(|snap| {
            let caller_corp_id = snap.characters.get(&char_id).map(|c| c.corporation_id);
            let item = snap.items.get(&target_id).ok_or_else(deny_access)?;
            if item.owner_id == char_id {
                return Ok(());
            }
            let cid = caller_corp_id.filter(|&cid| cid > 0 && item.owner_id == cid).ok_or_else(deny_access)?;
            let (is_ceo, role) =
                snap.effective_corp_roles_at_db(cid, char_id, None, ctx.now_unix());
            if is_ceo {
                return Ok(());
            }
            const UNANCHOR_ROLES: u64 = eve_db::corp_roles::ROLE_DIRECTOR
                | eve_db::corp_roles::ROLE_STATION_MANAGER
                | eve_db::corp_roles::ROLE_STARBASE_CONFIG
                | eve_db::corp_roles::ROLE_CONFIG_EQUIPMENT;
            if (role & UNANCHOR_ROLES) != 0 {
                Ok(())
            } else {
                Err(BridgeRpcError {
                    code: "CorpRoleDenied".into(),
                    message: format!("Character {char_id} lacks corporate role required to unanchor entity {target_id}"),
                    client_error: None,
                })
            }
        })?,
    }
    let target_grp = ctx.sde.types.get(&target_ball.type_id).map(|t| t.group_id).unwrap_or(0);
    if crate::services::mobile_deployables_ext::is_single_use_deployable(target_grp) {
        return Err(BridgeRpcError {
            code: "CannotUnanchor".into(),
            message: "This single-use mobile deployable cannot be unanchored or scooped".into(),
            client_error: None,
        });
    }

    let _ = sys_handle.set_movement_mode(target_id, MovementMode::Stop).await;
    let _ = sys_handle
        .emit_destiny_event(target_id, eve_destiny::DestinyEvent::Stop { ball_id: target_id })
        .await;

    let unanchored_drone = sys_handle
        .active_drone(target_id)
        .is_some_and(|d| d.owner_char_id == char_id);
    ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
        if snap.structures.contains_key(&target_id) {
            return Err(BridgeRpcError {
                code: "CannotUnanchorStructure".into(),
                message: format!("Structure {target_id} must be unanchored via the structure unanchoring lifecycle"),
                client_error: None,
            });
        }
        if !unanchored_drone {
            let item = snap.items.get(&target_id).ok_or_else(deny_access)?;
            if item.location_id != sys_id as i64 {
                return Err(BridgeRpcError {
                    code: "TargetNotFound".into(),
                    message: format!("Target {target_id} is no longer in solar system {sys_id}"),
                    client_error: None,
                });
            }
            if item.owner_id != char_id {
                let caller_corp_id = snap.characters.get(&char_id).map(|c| c.corporation_id);
                let cid = caller_corp_id.filter(|&cid| cid > 0 && item.owner_id == cid).ok_or_else(deny_access)?;
                let (is_ceo, role) =
                    snap.effective_corp_roles_at_db(cid, char_id, None, ctx.now_unix());
                if !is_ceo {
                    const UNANCHOR_ROLES: u64 = eve_db::corp_roles::ROLE_DIRECTOR
                        | eve_db::corp_roles::ROLE_STATION_MANAGER
                        | eve_db::corp_roles::ROLE_STARBASE_CONFIG
                        | eve_db::corp_roles::ROLE_CONFIG_EQUIPMENT;
                    if (role & UNANCHOR_ROLES) == 0 {
                        return Err(BridgeRpcError {
                            code: "CorpRoleDenied".into(),
                            message: format!("Character {char_id} lacks corporate role required to unanchor entity {target_id}"),
                            client_error: None,
                        });
                    }
                }
            }
        }
        if let Some(meta) = snap.sp6_lifecycle.space_object_meta.get_mut(&target_id) {
            meta.anchor_start_unix = None;
            meta.anchor_completed = false;
        }
        crate::services::mobile_deployables::write_deployable_state_snap(snap, |st| {
            if let Some(r) = st.deployables.get_mut(&target_id) {
                r.anchor_completed = false;
                r.anchor_start_unix = 0;
                r.is_unanchored = true;
            }
        });
        Ok(())
    })?;
    let unanchored_drone = sys_handle
        .mutate_active_drones(move |drones, _, _| {
            if let Some(d) = drones.get_mut(&target_id) {
                d.target_id = None;
                (target_id > 0, true)
            } else {
                (false, false)
            }
        })
        .await
        .unwrap_or(false);
    crate::services::notify_emitters_seasons_tactical::on_deployable_deactivated(ctx, session.fleet_id, target_id);

    Ok(PyRep::keyval([
        ("targetID", PyRep::Integer(target_id)),
        ("unanchored", PyRep::Bool(true)),
        ("isDrone", PyRep::Bool(unanchored_drone)),
        ("typeID", PyRep::Integer(target_ball.type_id as i64)),
    ]))
}

fn resolve_behavior_debugging_system_id(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
) -> Option<u32> {
    session
        .solar_system_id
        .filter(|&sid| sid > 0)
        .or_else(|| {
            ctx.db.with_snapshot(|s| {
                s.characters
                    .get(&char_id)
                    .map(|c| c.solar_system_id)
                    .filter(|&sid| sid > 0)
            })
        })
}

fn handle_enable_behavior_debugging(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    if !session.has_gm_role() {
        return Err(BridgeRpcError::insufficient_role(
            eve_db::service_roles::ROLE_GM_MASK,
            session.role,
            "EnableBehaviorDebugging",
            "EnableBehaviorDebugging requires GM role",
        ));
    }
    let (_, char_id) = ServerContext::require_character(session)?;
    let entity_id = args
        .first()
        .and_then(|a| a.as_i64())
        .or_else(|| kwargs.get("entityID").and_then(|v| v.as_i64()))
        .unwrap_or(char_id);

    if let Some(sys_id) = resolve_behavior_debugging_system_id(ctx, session, char_id) {
        ctx.systems
            .mutate_npc_runtime_for_system_sync(sys_id, move |part| {
                part.behavior_debugging_active.insert(entity_id);
            });
    }

    tracing::info!(
        target: "ai::behavior",
        char_id,
        entity_id,
        "Enabled AI behavior debugging trace"
    );

    Ok(PyRep::keyval([
        ("behaviorDebuggingEnabled", PyRep::Bool(true)),
        ("targetEntityID", PyRep::Integer(entity_id)),
    ]))
}

fn handle_disable_behavior_debugging(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    if !session.has_gm_role() {
        return Err(BridgeRpcError::insufficient_role(
            eve_db::service_roles::ROLE_GM_MASK,
            session.role,
            "DisableBehaviorDebugging",
            "DisableBehaviorDebugging requires GM role",
        ));
    }
    let (_, char_id) = ServerContext::require_character(session)?;
    let entity_id = args
        .first()
        .and_then(|a| a.as_i64())
        .or_else(|| kwargs.get("entityID").and_then(|v| v.as_i64()))
        .unwrap_or(char_id);

    let caller_sys_id = resolve_behavior_debugging_system_id(ctx, session, char_id);
    let active_remaining = ctx
        .systems
        .remove_behavior_debugging_any_system_sync(entity_id, caller_sys_id);

    tracing::info!(
        target: "ai::behavior",
        char_id,
        entity_id,
        "Disabled AI behavior debugging trace"
    );

    Ok(PyRep::keyval([
        ("behaviorDebuggingEnabled", PyRep::Bool(active_remaining)),
        ("targetEntityID", PyRep::Integer(entity_id)),
    ]))
}

fn handle_get_behavior_tree_manager(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    _args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let sys_id = session
        .solar_system_id
        .or_else(|| bound_entry.and_then(|b| u32::try_from(b.object_id).ok()))
        .or_else(|| ctx.db.with_snapshot(|s| s.characters.get(&char_id).map(|c| c.solar_system_id)))
        .unwrap_or(0);

    let matching = extended_npcs_in_system(ctx, sys_id);
    let active_trees = matching.len();
    let archetypes: BTreeSet<String> = matching.into_iter().map(|e| e.archetype).collect();

    let arch_reps: Vec<PyRep> = archetypes.into_iter().map(PyRep::String).collect();
    Ok(PyRep::keyval([
        ("solarSystemID", PyRep::Integer(sys_id as i64)),
        ("activeTreesCount", PyRep::Integer(active_trees as i64)),
        ("archetypes", PyRep::List(arch_reps)),
        ("managerStatus", PyRep::String("Active".into())),
    ]))
}

async fn handle_get_debug_enemy_clusters(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    _args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let sys_id = session
        .solar_system_id
        .or_else(|| bound_entry.and_then(|b| u32::try_from(b.object_id).ok()))
        .or_else(|| ctx.db.with_snapshot(|s| s.characters.get(&char_id).map(|c| c.solar_system_id)))
        .unwrap_or(0);

    let npcs_in_sys = extended_npcs_in_system(ctx, sys_id);
    let mut grouped: HashMap<u32, Vec<crate::services::combat_crimewatch::ExtendedNpcEntity>> =
        HashMap::new();
    for entity in npcs_in_sys {
        grouped.entry(entity.spawn_group_id).or_default().push(entity);
    }
    let mut clusters_data = Vec::new();
    for (gid, members) in grouped {
        let member_ids: Vec<PyRep> = members.iter().map(|m| PyRep::Integer(m.ball_id)).collect();
        let threat: f64 = members.iter().map(|m| m.bounty_isk).sum();
        let arch = members.first().map(|m| m.archetype.as_str()).unwrap_or("Standard");
        clusters_data.push(PyRep::keyval([
            ("clusterID", PyRep::Integer(gid as i64)),
            ("entityIDs", PyRep::List(member_ids)),
            ("archetype", PyRep::String(arch.into())),
            ("threatScore", PyRep::Real(threat)),
        ]));
    }

    Ok(PyRep::List(clusters_data))
}

fn handle_get_extra_fleet_members(
    ctx: &ServerContext,
    session: &SessionState,
    _bound_entry: Option<&BoundObjectEntry>,
    _args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let fleet_id_opt = ctx.db.with_snapshot(|snap| {
        snap.fleets
            .values()
            .find(|f| f.members.contains(&char_id))
            .map(|f| f.fleet_id)
    });

    let extra_members: Vec<PyRep> = match fleet_id_opt {
        Some(fid) => {
            // Check if fleet has any attached NPC assistance entities or extra support members
            ctx.systems
                .all_active_drones()
                .into_iter()
                .filter(|(_, d)| d.ball_id > 0 && (d.assist_char_id == Some(char_id) || d.guard_char_id == Some(char_id)))
                .map(|(_, d)| {
                    PyRep::keyval([
                        ("fleetID", PyRep::Integer(fid)),
                        ("extraMemberID", PyRep::Integer(d.ball_id)),
                        ("memberTypeID", PyRep::Integer(d.type_id as i64)),
                        ("role", PyRep::String(if d.assist_char_id.is_some() { "Assist".into() } else { "Guard".into() })),
                    ])
                })
                .collect()
        }
        None => Vec::new(),
    };

    Ok(PyRep::List(extra_members))
}

async fn handle_open_shipping_unit_storage(
    ctx: &ServerContext,
    session: &SessionState,
    _bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let unit_id = args
        .first()
        .and_then(|a| a.as_i64())
        .or_else(|| kwargs.get("unitID").and_then(|v| v.as_i64()))
        .unwrap_or(0);

    if unit_id <= 0 {
        return Err(BridgeRpcError {
            code: "InvalidArgument".into(),
            message: "OpenShippingUnitStorage requires a valid unitID".into(),
            client_error: None,
        });
    }

    let Some(sys_id) = session.solar_system_id else {
        return Err(BridgeRpcError {
            code: "NoSolarSystem".into(),
            message: "Session has no active solar system".into(),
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

    let shipping_unit = match ctx.systems.get_handle(sys_id) {
        Some(sys_handle) => {
            let ship_pos = sys_handle
                .get_ball_snapshot(ship_id)
                .await
                .ok()
                .flatten()
                .map(|(_, b)| b.position)
                .unwrap_or(DVec3::ZERO);
            sys_handle
                .get_ball_snapshot(unit_id)
                .await
                .ok()
                .flatten()
                .map(|(_, unit_ball)| (ship_pos, unit_ball))
        }
        None => None,
    };
    let Some((ship_pos, unit_ball)) = shipping_unit else {
        return Err(BridgeRpcError {
            code: "UnitNotInSpace".into(),
            message: format!("Shipping unit {unit_id} is not in space in system {sys_id}"),
            client_error: None,
        });
    };

    let dist = ship_pos.distance(unit_ball.position);
    if dist > 5_000.0 {
        return Err(BridgeRpcError::target_out_of_range(
            crate::services::inventory_fitting::resolve_target_display_name(ctx, unit_id),
            0,
            dist,
            format!("Shipping unit is {dist:.1} m away (max interaction distance 5,000 m)"),
        ));
    }

    let unit_type = ctx.sde.types.get(&unit_ball.type_id);
    let is_shipping_or_container = unit_type
        .map(|t| matches!(t.group_id, 12 | 340 | 448 | 649) || t.category_id == 22)
        .unwrap_or(false);
    if !is_shipping_or_container {
        let unit_group_name = unit_type
            .and_then(|t| ctx.sde.groups.get(&t.group_id))
            .map(|g| g.name.as_str())
            .unwrap_or("Unknown");
        return Err(BridgeRpcError::invalid_target_group(
            Some(unit_id),
            unit_group_name,
            "not_shipping_unit_or_container",
            format!("Target entity {unit_id} is not a shipping unit or deployable container"),
        ));
    }

    let (unit_owner, is_authorized) = ctx.db.with_snapshot(|snap| {
        let u_owner = snap.items.get(&unit_id).map(|i| i.owner_id).unwrap_or(0);
        let (cat, grp) = snap.items.get(&unit_id)
            .and_then(|i| ctx.sde.types.get(&i.type_id))
            .map(|t| (t.category_id, t.group_id))
            .unwrap_or((0, 0));
        let is_personal = cat == 22 || grp == 340;
        let auth = session.has_gm_role()
            || u_owner == char_id
            || u_owner == 0
            || (!is_personal && snap.fleets.values().any(|f| f.members.contains(&char_id) && f.members.contains(&u_owner)));
        (u_owner, auth)
    });
    if !is_authorized {
        return Err(BridgeRpcError {
            code: "AccessDenied".into(),
            message: "You are not authorized to access this shipping unit storage".into(),
            client_error: None,
        });
    }

    let now_unix = ctx.now_unix_secs();
    let supplied_pw = kwargs
        .get("password")
        .and_then(|v| v.as_str())
        .or_else(|| args.get(1).and_then(|a| a.as_str()))
        .map(str::to_string);
    let is_alsc = unit_type.map(|t| t.group_id == 448).unwrap_or(false);
    ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
        if unit_owner != char_id && !session.has_gm_role() {
            if let Some(req_pw) =
                fitting_containers_ships::container_password_snap(snap, unit_id, 1)
            {
                if !fitting_containers_ships::is_container_unlocked_snap(snap, unit_id, char_id) {
                    if supplied_pw.as_deref() == Some(req_pw.as_str()) {
                        fitting_containers_ships::set_container_unlocked_snap(
                            snap, unit_id, char_id, true, now_unix,
                        )?;
                    } else {
                        return Err(BridgeRpcError {
                            code: "ALSCPasswordRequired".into(),
                            message: format!("Password required to open container {unit_id}"),
                            client_error: None,
                        });
                    }
                }
            }
        }
        if let Some(meta) = snap.sp6_lifecycle.space_object_meta.get_mut(&unit_id) {
            if meta.anchor_completed || meta.anchor_start_unix.is_some() {
                meta.anchor_start_unix = Some(now_unix);
            }
        }
        if is_alsc {
            fitting_containers_ships::append_alsc_log_snap(
                snap,
                unit_id,
                fitting_containers_ships::AlscLogEntry {
                    timestamp_unix: now_unix,
                    actor_id: char_id,
                    action: "ALSCActionOpen".into(),
                    item_id: unit_id,
                    item_type_id: 0,
                    quantity: 0,
                },
                now_unix,
            )?;
        }
        snap.combat_crimewatch_state
            .as_inner_mut()
            .authorized_shipping_storage
            .insert((unit_id, char_id));
        Ok(())
    })?;

    let (item_count, type_id) = ctx.db.with_snapshot(|snap| {
        let tid = snap.items.get(&unit_id).map(|i| i.type_id).unwrap_or(unit_ball.type_id);
        let count = snap.items.items_in_location(unit_id).count();
        (count, tid)
    });

    Ok(PyRep::keyval([
        ("shippingUnitID", PyRep::Integer(unit_id)),
        ("typeID", PyRep::Integer(type_id as i64)),
        ("storageOpened", PyRep::Bool(true)),
        ("itemCount", PyRep::Integer(item_count as i64)),
        ("distance", PyRep::Real(dist)),
    ]))
}

pub(crate) use crate::services::corp_medals_bulletins::{handle_corp_bulletins, handle_corp_medals};

fn resolve_item_solar_system_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    start_loc: i64,
) -> Option<u32> {
    let mut loc = start_loc;
    for _ in 0..16 {
        if loc <= 0 {
            return None;
        }
        if let Some(st) = ctx.sde.stations.get(&loc) {
            return Some(st.solar_system_id);
        }
        if let Some(st) = snap.structures.get(&loc) {
            return Some(st.solar_system_id);
        }
        if let Ok(sys_id) = u32::try_from(loc) {
            if ctx.sde.solar_systems.contains_key(&sys_id) {
                return Some(sys_id);
            }
        }
        let parent = snap.items.get(&loc)?;
        if parent.location_id <= 0 || parent.location_id == loc {
            return None;
        }
        loc = parent.location_id;
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SpaceInspectKind {
    Siphon,
    Container,
}

fn authorize_space_siphon_or_container(
    ctx: &ServerContext,
    session: &SessionState,
    _char_id: i64,
    target_id: i64,
    kind: SpaceInspectKind,
) -> Result<(), BridgeRpcError> {
    if target_id <= 0 {
        return Err(rpc_err(
            "InvalidItemID",
            format!("Invalid target item ID {target_id}"),
        ));
    }
    let is_gm = session.has_gm_role()
        || (session.role & eve_machonet::service_roles::ROLE_GM_MASK) != 0;
    if is_gm {
        return Ok(());
    }
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(rpc_err(
            "NotInSpace",
            "Caller must be in space to inspect a siphon or container",
        ));
    }
    let Some(caller_sys) = session.solar_system_id else {
        return Err(rpc_err(
            "NotInSpace",
            "Caller must be in a solar system",
        ));
    };
    let Some(ship_id) = session.ship_id else {
        return Err(rpc_err(
            "NoActiveShip",
            "Caller must have an active ship",
        ));
    };
    ctx.db.with_snapshot(|snap| {
        if snap.structures.contains_key(&target_id) {
            return Err(rpc_err(
                "InvalidContainerTarget",
                format!("Target {target_id} is a structure"),
            ));
        }
        let Some(it) = snap.items.get(&target_id) else {
            return match kind {
                SpaceInspectKind::Siphon => Err(rpc_err(
                    "ItemNotFound",
                    format!("Siphon unit {target_id} not found"),
                )),
                SpaceInspectKind::Container => Err(rpc_err(
                    "ContainerNotFound",
                    format!("Container {target_id} not found"),
                )),
            };
        };
        let type_rec = ctx.sde.types.get(&it.type_id);
        let cat_id = type_rec.map(|t| t.category_id).unwrap_or(0);
        let grp_id = type_rec.map(|t| t.group_id).unwrap_or(0);
        let valid_target = !matches!(cat_id, 6 | 65)
            && match kind {
                SpaceInspectKind::Siphon => type_rec.is_some() && grp_id == 1247,
                SpaceInspectKind::Container => {
                    crate::services::fitting_containers_ships::is_container_group(
                        grp_id,
                        it.type_id,
                    ) || grp_id == 186
                }
            };
        if !valid_target {
            return Err(rpc_err(
                "InvalidContainerTarget",
                format!("Target {target_id} is not a valid container or siphon unit"),
            ));
        }
        if it.location_id != i64::from(caller_sys) {
            if let Some(item_sys) = resolve_item_solar_system_in_snap(ctx, snap, it.location_id) {
                if item_sys != caller_sys {
                    return Err(rpc_err(
                        "OutOfSystem",
                        format!("Target {target_id} is not in caller solar system"),
                    ));
                }
            }
            return Err(rpc_err(
                "ItemNotInSpace",
                format!("Target {target_id} must be in space in caller solar system"),
            ));
        }
        Ok(())
    })?;
    let Some(sys_handle) = ctx.systems.get_handle(caller_sys) else {
        return Err(rpc_err(
            "NotInSpace",
            "Solar system runtime is not active",
        ));
    };
    crate::services::inventory_fitting::fitting_module_cycles::enforce_ship_not_cloaked_sync(
        ctx,
        Some(caller_sys),
        Some(ship_id),
        crate::services::inventory_fitting::fitting_module_cycles::CloakGuardScope::AnyCloakIncludingGate,
        "Cannot inspect siphon or container while cloaked",
    )?;
    let view = sys_handle.view();
    let Some(ship_pos) = view.ball_position(ship_id) else {
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            session.character_id,
            Some(caller_sys),
            "space_inspect_container_or_siphon",
            "Caller ship is not spawned in space",
        ));
    };
    let Some(target_pos) = view.ball_position(target_id) else {
        return Err(rpc_err(
            "TargetNotInSpace",
            format!("Target {target_id} is not spawned in space"),
        ));
    };
    if (ship_pos - target_pos).length() > 250_000.0 {
        return Err(rpc_err(
            "OutOfRange",
            format!("Target {target_id} is out of grid range"),
        ));
    }
    Ok(())
}

use crate::router::rpc_registry::{
    rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry, RpcSceneClass,
};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    bound_entry: Option<&'a BoundObjectEntry>,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(handle(ctx, session, bound_entry, service, method, args, kwargs))
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("entity", "CmdUnanchor", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("entity", "EnableBehaviorDebugging", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("entity", "DisableBehaviorDebugging", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("entity", "GetBehaviorTreeManager", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("entity", "GetDebugSpawnPoolFleetEnemyClusters", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("entity", "GetExtraFleetMembers", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("entity", "OpenShippingUnitStorage", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("beyonce", "CmdAbandonLoot", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("beyonce", "CmdFleetRegroup", RpcDispatchHandler::BoundAsync(dispatch_rpc)).with_scene(RpcSceneClass::InSpace),
    rpc_entry("beyonce", "CmdFleetTagTarget", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("beyonce", "CmdGotoBookmark", RpcDispatchHandler::BoundAsync(dispatch_rpc)).with_scene(RpcSceneClass::InSpace),
    rpc_entry("beyonce", "CmdSelfDestructStructure", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("beyonce", "CmdAbortSelfDestructStructure", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("beyonce", "CmdTransferCorpAssetOwnership", RpcDispatchHandler::BoundAsync(dispatch_rpc)).with_scene(RpcSceneClass::InSpace),
    rpc_entry("beyonce", "CmdTurboDock", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("beyonce", "GetCapacityOfSiphon", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("beyonce", "GetContainerExpiryDate", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("beyonce", "GetFleetLocationAndInfo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("beyonce", "GetFleetState", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("beyonce", "GetOperationSpawnpointPosition", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("beyonce", "GetRelativity", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
];

#[cfg(test)]
#[path = "space_entity_ops_tests.rs"]
mod space_entity_ops_tests;
