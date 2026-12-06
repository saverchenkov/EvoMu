//! `agents_missions_accept` — `agentMgr.DoAction` mission accept arms (`3..=5`).

#![forbid(unsafe_code)]

use super::{
    build_mission_briefing_text, finalize_mission_state_cleanup, is_agent_colocated,
    is_mission_remote_eligible, mission_accept_duration_secs, mission_bonus_window_secs,
    mission_site_origin_for_instance, resolve_initial_encounter_wave, resolve_mission_npc_type,
    resolve_target_mission_id, AgentDialogueAction, AGENT_TYPE_BASIC,
};
use crate::router::notify_registry::OnAgentMissionChange;
use crate::router::{NotificationTarget, ServerContext};
use crate::services::notify_emitters_character_services::emit_agent_mission_dialogue;
use eve_db::{InventoryFlag, MintItemSpec, MissionKind, MissionState};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use glam::DVec3;
use std::collections::HashMap;

pub(super) async fn handle_mission_accept_action(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    sys_id: u32,
    action: AgentDialogueAction,
    agent_id: i64,
    explicit_agent: bool,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let lookup_agent_id = if explicit_agent { agent_id } else { 0 };
    let mission_id = match resolve_target_mission_id(ctx, char_id, lookup_agent_id, Some(MissionState::Offered), args, _kwargs) { Ok(v) => v, Err(e) => return Some(Err(e)) };
    let (is_alpha, agent_lvl, actual_agent_id, needs_fallback_wave) =
        ctx.db.with_snapshot(|snap| {
            let alpha = snap
                .characters
                .get(&char_id)
                .is_some_and(|c| c.clone_grade <= 1);
            let m_opt = snap.missions.get_by_character_template(char_id, mission_id);
            let mid_agent = m_opt.map(|m| m.agent_id).unwrap_or(agent_id);
            let lvl = ctx.sde.agents.get(&mid_agent).map_or(1, |a| a.level);
            let needs_wave = m_opt.is_some_and(|m| {
                m.kind == MissionKind::Encounter
                    && m.npcs_remaining() > 0
                    && m.encounter().is_none_or(|e| e.initial_wave_count.is_none())
            });
            (alpha, lvl, mid_agent, needs_wave)
        });
    if is_alpha && agent_lvl >= 4 {
        return Some(Err(BridgeRpcError {
            code: "CantDoMissionAlphaClone".into(),
            message: format!("Agent level {agent_lvl} requires Omega clone state"),
            client_error: None,
        }));
    }
    let tmpl_opt = ctx.sde.missions.get(&mission_id).cloned();
    let agent_info_opt = ctx.sde.agents.get(&actual_agent_id).cloned();
    if let Some(ref agent_info) = agent_info_opt {
        let colocated = is_agent_colocated(ctx, session, sys_id, agent_info).await;
        if matches!(
            action,
            AgentDialogueAction::Accept | AgentDialogueAction::AcceptChoice
        ) && !colocated
        {
            return Some(Err(BridgeRpcError {
                code: "AgentNotCoLocated".into(),
                message: format!(
                    "Agent {actual_agent_id} is in system {:?} / station {:?}, not character's current location (system {sys_id}, station {:?})",
                    agent_info.solar_system_id, agent_info.station_id, session.station_id
                ),
                client_error: None,
            }));
        }
        if action == AgentDialogueAction::AcceptRemotely && !colocated {
            let is_burner = ctx.db.with_snapshot(|snap| {
                snap.missions
                    .get_by_character_template(char_id, mission_id)
                    .is_some_and(|m| m.is_anomic_burner)
            });
            if !is_mission_remote_eligible(agent_info, tmpl_opt.as_ref(), is_burner) {
                let msg = format!(
                    "Mission {mission_id} from agent {actual_agent_id} requires visiting the agent to accept"
                );
                return Some(Err(BridgeRpcError::with_client_error(
                    "CannotAcceptRemotely",
                    msg.clone(),
                    eve_proto::ClientError::CustomInfo(msg),
                )));
            }
        }
    }
    let mission_sys_id = ctx
        .db
        .with_snapshot(|snap| {
            snap.missions
                .get_by_character_template(char_id, mission_id)
                .map(|m| m.solar_system_id)
                .filter(|&s| s > 0)
        })
        .or_else(|| {
            agent_info_opt
                .as_ref()
                .and_then(|a| a.solar_system_id)
                .filter(|&s| s > 0)
        })
        .unwrap_or(sys_id);

    let now = ctx.now_unix();
    let bonus_dur =
        mission_bonus_window_secs(ctx, char_id, actual_agent_id, mission_id);
    let mission_title = tmpl_opt
        .as_ref()
        .map(|m| m.title.clone())
        .unwrap_or_else(|| format!("Mission {mission_id}"));
    // Fallback wave resolution only for pre-seeded fixtures whose offer lacked `initial_wave_count`;
    // offers created via `agents_missions_offer` / storyline persist their canonical wave at offer time.
    let fallback_wave = if needs_fallback_wave {
        Some(match (tmpl_opt.as_ref(), agent_info_opt.as_ref()) {
            (Some(t), Some(a)) => {
                let (cnt, tids, _) = resolve_initial_encounter_wave(ctx, t, a, mission_sys_id);
                (cnt, tids)
            }
            _ => (1_u32, vec![resolve_mission_npc_type(ctx)]),
        })
    } else {
        None
    };

    let expired_sys_cleanup = ctx.db.with_snapshot(|snap| {
        let m = snap.missions.get_by_character_template(char_id, mission_id)?;
        (m.state == MissionState::Offered
            && m.offer_expiry_unix > 0
            && now > m.offer_expiry_unix)
        .then_some(m.solar_system_id)
    });
    if expired_sys_cleanup.is_some() {
        let (clean_sys, ast_id, ball_ids) = ctx.db.with_mut_snapshot(|snap| {
            finalize_mission_state_cleanup(snap, char_id, mission_id, MissionState::Expired, false, now)
        });
        super::agents_missions_dungeon::despawn_mission_cleanup_balls(
            ctx, clean_sys, ast_id, &ball_ids,
        )
        .await;
        return Some(Err(BridgeRpcError {
            code: "MissionOfferExpired".into(),
            message: format!("Mission {mission_id} offer has expired"),
            client_error: None,
        }));
    }

    let res = ctx.db.try_with_mut_snapshot(|snap| {
        let Some(m_check) = snap.missions.get_by_character_template(char_id, mission_id) else {
            if let Some(hist) = snap
                .missions
                .latest_history_for_character_template(char_id, mission_id)
            {
                let msg = format!(
                    "Mission {mission_id} is in terminal state '{}', not Offered",
                    hist.final_state.as_str()
                );
                return Err(BridgeRpcError::with_client_error(
                    "InvalidMissionState",
                    msg.clone(),
                    eve_proto::ClientError::CustomInfo(msg),
                ));
            }
            return Err(BridgeRpcError {
                code: "MissionNotOffered".into(),
                message: format!("Mission {mission_id} has not been offered to character {char_id}"),
                client_error: None,
            });
        };
        if m_check.state != MissionState::Offered {
            return Err(BridgeRpcError {
                code: "InvalidMissionState".into(),
                message: format!(
                    "Mission {mission_id} is in state '{}' (system {}), not Offered",
                    m_check.state.as_str(),
                    m_check.solar_system_id
                ),
                client_error: None,
            });
        }
        if m_check.offer_expiry_unix > 0 && now > m_check.offer_expiry_unix {
            return Err(BridgeRpcError {
                code: "MissionOfferExpired".into(),
                message: format!("Mission {mission_id} offer has expired"),
                client_error: None,
            });
        }

        let m_sys = if m_check.solar_system_id > 0 {
            m_check.solar_system_id
        } else {
            mission_sys_id
        };
        let raw_origin = mission_site_origin_for_instance(ctx, m_sys, m_check.instance_id);
        let origin_m = [
            raw_origin.x.round() as i64,
            raw_origin.y.round() as i64,
            raw_origin.z.round() as i64,
        ];
        let site_origin = DVec3::new(origin_m[0] as f64, origin_m[1] as f64, origin_m[2] as f64);

        let m_kind = m_check.kind;
        let accept_dur = mission_accept_duration_secs(m_kind);
        let need_npc = m_check.npcs_remaining() > 0;
        let is_courier = m_kind == MissionKind::Courier;
        let is_mining = m_kind == MissionKind::Mining;
        let has_deadspace_site = matches!(m_kind, MissionKind::Encounter | MissionKind::Mining);
        let mining_ore_tid = is_mining
            .then(|| m_check.required_delivery().map_or(1230, |(tid, _)| tid));
        let courier_obj = m_check.courier().cloned();
        let m_agent_id = m_check.agent_id;
        let m_origin_station_id = m_check.origin_station_id;
        let old_bookmark_id = m_check.bookmark_id;

        let mut new_courier_grant: Option<(i64, i32)> = None;
        if is_courier {
            if let Some(ref co) = courier_obj {
                if co.granted_item_id.is_none() {
                    let cargo_tid = co.cargo_type_id.ok_or_else(|| BridgeRpcError {
                        code: "InvalidMissionLocation".into(),
                        message: format!(
                            "Courier mission {mission_id} has no delivery item type specified"
                        ),
                        client_error: None,
                    })?;
                    let cargo_qty = co.quantity.max(1);
                    let agent_station = m_origin_station_id
                        .or_else(|| ctx.sde.agents.get(&m_agent_id).and_then(|a| a.station_id))
                        .or_else(|| {
                            ctx.sde
                                .agents
                                .get(&m_agent_id)
                                .and_then(|a| a.solar_system_id)
                                .and_then(|sys| {
                                    ctx.sde
                                        .stations
                                        .values()
                                        .filter(|st| st.solar_system_id == sys)
                                        .map(|st| st.station_id)
                                        .min()
                                })
                        })
                        .ok_or_else(|| BridgeRpcError {
                            code: "InvalidMissionLocation".into(),
                            message: "Agent has no valid station location".into(),
                            client_error: None,
                        })?;
                    let minted = snap
                        .mint_inventory_item_in_snap(MintItemSpec {
                            type_id: cargo_tid,
                            owner_id: char_id,
                            location_id: agent_station,
                            flag: InventoryFlag::Hangar,
                            quantity: cargo_qty,
                            singleton: false,
                            is_blueprint_copy: false,
                            blueprint_runs_remaining: None,
                            merge_existing_stack: false,
                        })
                        .map_err(super::mission_store_rpc_err)?;
                    let cid = minted.item_id;
                    // Retain the `courier_cargo:` tag so `ItemClassPolicy::StackableCommodity`
                    // continues to block selling/refining mission cargo and delivery verifies ownership.
                    snap.item_custom_names
                        .insert(cid, format!("courier_cargo:{char_id}:{mission_id}"));
                    new_courier_grant = Some((cid, cargo_qty));
                }
            }
        }

        let allocated_ast_id = if let Some(ore_tid) = mining_ore_tid {
            let ast_id = snap.alloc_entity_id();
            let ast_pos = site_origin + DVec3::new(8_000.0, 1_000.0, -5_000.0);
            snap.asteroids.insert(
                ast_id,
                eve_db::AsteroidRecord {
                    asteroid_id: ast_id,
                    solar_system_id: m_sys,
                    belt_id: 0,
                    type_id: ore_tid,
                    quantity: 5_000,
                    initial_quantity: 5_000,
                    position: (ast_pos.x, ast_pos.y, ast_pos.z),
                    radius: 50.0,
                },
            );
            Some(ast_id)
        } else {
            None
        };

        // Never leak a prior bookmark on re-accept, and only allocate a deadspace pocket bookmark
        // for missions that actually have an in-space site (`Encounter` / `Mining`).
        if let Some(old_bmid) = old_bookmark_id {
            snap.bookmarks.remove(&old_bmid);
        }
        let allocated_bookmark_id = if has_deadspace_site {
            let bookmark_id = snap.alloc_entity_id();
            snap.bookmarks.insert(
                bookmark_id,
                eve_db::BookmarkRecord {
                    bookmark_id,
                    owner_id: char_id,
                    solar_system_id: m_sys,
                    label: format!("Mission: {mission_title}"),
                    x: site_origin.x,
                    y: site_origin.y,
                    z: site_origin.z,
                    item_id: None,
                    memo: "Mission Pocket Destination".into(),
                    folder_id: None,
                    is_shared: false,
                },
            );
            Some(bookmark_id)
        } else {
            None
        };

        let mut final_accept_expiry = now + accept_dur;
        let mut final_bonus_expiry = now + bonus_dur;
        let mut fallback_wave_opt = fallback_wave;
        snap.missions
            .update_by_character_template(char_id, mission_id, |m| {
                m.state = MissionState::Accepted;
                if m.solar_system_id == 0 {
                    m.solar_system_id = m_sys;
                }
                m.site_origin_m = has_deadspace_site.then_some(origin_m);
                m.bookmark_id = allocated_bookmark_id;
                if let Some(ast_id) = allocated_ast_id {
                    m.asteroid_entity_id = Some(ast_id);
                }
                m.accepted_at_unix.get_or_insert(now);
                final_accept_expiry = *m.accept_expiry_unix.get_or_insert(now + accept_dur);
                final_bonus_expiry = *m.bonus_expiry_unix.get_or_insert(now + bonus_dur);
                if need_npc {
                    if let Some(enc) = m.encounter_mut() {
                        enc.spawned_npc_ball_ids.clear();
                        if enc.initial_wave_count.is_none() {
                            if let Some((wave_count, wave_tids)) = fallback_wave_opt.take() {
                                enc.npcs_remaining = wave_count;
                                enc.initial_wave_count = Some(wave_count);
                                enc.initial_wave_types = wave_tids;
                            }
                        }
                    }
                }
                if let Some((cid, cargo_qty)) = new_courier_grant {
                    if let Some(co) = m.courier_mut() {
                        co.granted_item_id = Some(cid);
                        co.granted_qty = cargo_qty;
                    }
                }
            })
            .map_err(super::mission_store_rpc_err)?;

        let am = snap.missions.get_by_character_template(char_id, mission_id);
        let active_agent_id = am.map_or(agent_id, |m| m.agent_id);
        let active_sys_id = am
            .map(|m| m.solar_system_id)
            .filter(|&s| s > 0)
            .unwrap_or(m_sys);
        let mission_body = build_mission_briefing_text(
            ctx,
            active_agent_id,
            mission_id,
            &mission_title,
            active_sys_id,
            am,
        );
        Ok((
            final_accept_expiry,
            final_bonus_expiry,
            allocated_bookmark_id,
            allocated_ast_id,
            active_agent_id,
            mission_body,
        ))
    });
    let (
        expiry_unix,
        bonus_expiry_unix,
        bookmark_id,
        allocated_ast_id,
        active_agent_id,
        mission_body,
    ) = match res {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };

    let dialogue = PyRep::List(vec![
        super::dialogue_button(AgentDialogueAction::Complete.as_i64()),
        super::dialogue_button(AgentDialogueAction::Quit.as_i64()),
    ]);
    let agent_type_id = ctx
        .sde
        .agents
        .get(&active_agent_id)
        .map(|a| a.agent_type_id)
        .unwrap_or(AGENT_TYPE_BASIC);
    // V24 missionObjectivesTracker / jobboard / JournalSvc expect appConst.agentMissionAccepted ("accepted").
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnAgentMissionChange {
            action: "accepted".into(),
            agent_id: active_agent_id,
        },
    );
    emit_agent_mission_dialogue(
        ctx,
        char_id,
        active_agent_id,
        agent_type_id,
        &mission_title,
        &mission_body,
        false,
    );
    let accept_msg = format!(
        "Excellent. Your mission '{mission_title}' is now active in your journal. Return here once your objectives are complete."
    );
    Some(Ok(PyRep::keyval([
        ("missionID", PyRep::Integer(mission_id as i64)),
        ("contentID", PyRep::Integer(mission_id as i64)),
        ("agentID", PyRep::Integer(active_agent_id)),
        ("title", PyRep::String(mission_title)),
        ("state", PyRep::String(MissionState::Accepted.as_str().into())),
        ("missionState", PyRep::Integer(2)),
        ("agentSays", PyRep::String(accept_msg.clone())),
        ("briefing", PyRep::String(accept_msg)),
        ("dialogue", dialogue),
        ("dungeonID", PyRep::None),
        ("currentRoomID", PyRep::Integer(1)),
        (
            "bookmarkID",
            bookmark_id.map(PyRep::Integer).unwrap_or(PyRep::None),
        ),
        ("expiryUnix", PyRep::Integer(expiry_unix as i64)),
        ("bonusExpiryUnix", PyRep::Integer(bonus_expiry_unix as i64)),
        ("bonusWindowSecs", PyRep::Integer(bonus_dur as i64)),
        ("spawnedNpcBallID", PyRep::None),
        (
            "asteroidEntityID",
            allocated_ast_id.map(PyRep::Integer).unwrap_or(PyRep::None),
        ),
    ])))
}
