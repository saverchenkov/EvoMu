//! `agents_missions_offer` — `agentMgr.DoAction` / `GetOffer` mission offer arms (`1 | 2 | 8`).

#![forbid(unsafe_code)]

use super::{
    build_mission_briefing_text, compute_character_mission_rewards, compute_effective_agent_standing,
    is_agent_colocated, is_anomic_burner_title, is_fw_agent, is_rnd_agent, is_storyline_agent_type,
    is_storyline_template, load_epic_arc_states, load_rnd_research_entries,
    mission_bonus_window_secs, mission_matches_agent_pool_with_sde, mission_offer_duration_secs,
    mission_offer_selection_seed, resolve_courier_mission_details, resolve_entry_epic_arc_id,
    resolve_epic_arc_id_for_agent, resolve_fw_warzone_system, resolve_heraldry_mission_details,
    resolve_initial_encounter_wave, resolve_mining_mission_details, resolve_trade_mission_details,
    rnd_tritanium_required_qty, select_weighted_mission_template, AgentDialogueAction,
    CharacterMissionRewards, AGENT_TYPE_AURA, AGENT_TYPE_CAREER, AGENT_TYPE_CONCORD_DATA_CENTER,
    AGENT_TYPE_EPIC_ARC, AGENT_TYPE_EVENT_COSMOS, AGENT_TYPE_FACTIONAL_WARFARE, AGENT_TYPE_HERALDRY,
    AGENT_TYPE_STORYLINE, DIVISION_HERALDRY, TYPE_DEFAULT_PIRATE_TAG, TYPE_TRITANIUM,
};
use crate::router::notify_registry::{OnAgentMissionChange, OnIncomingTransmission};
use crate::router::{NotificationTarget, ServerContext};
use eve_db::{
    decide_mission_kind, CourierObjective, DeliveryObjective, EncounterObjective, MissionInstance,
    MissionKind, MissionObjective, MissionState,
};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use std::collections::HashMap;

pub(super) async fn handle_mission_offer_action(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    sys_id: u32,
    mut agent_id: i64,
    mut explicit_agent: bool,
    bound_agent_id: Option<i64>,
    is_implicit_greeting: bool,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let supplied_id = if args
        .first()
        .and_then(|a| a.as_i64())
        .and_then(AgentDialogueAction::try_from_i64)
        .is_some()
    {
        args.get(1).and_then(|a| a.as_i64())
    } else {
        args.first()
            .and_then(|a| a.as_i64())
            .or_else(|| args.get(1).and_then(|a| a.as_i64()))
            .or_else(|| _kwargs.get("agentID").and_then(|a| a.as_i64()))
    };
    if let Some(sid) = supplied_id.filter(|_| bound_agent_id.is_none()) {
        agent_id = sid;
        explicit_agent = true;
    }
    let Some(agent_info) = ctx.sde.agents.get(&agent_id) else {
        return Some(Err(BridgeRpcError { code: "UnknownAgent".into(), message: format!("Agent {agent_id} does not exist in SDE"), client_error: None }));
    };
    if is_implicit_greeting {
        let existing_accepted = ctx.db.with_snapshot(|snap| {
            snap.missions
                .iter_by_character(char_id)
                .find(|m| m.agent_id == agent_id && m.state == MissionState::Accepted)
                .cloned()
        });
        if let Some(acc) = existing_accepted {
            let mid = acc.template_id;
            let title = ctx
                .sde
                .missions
                .get(&mid)
                .map(|t| t.title.clone())
                .unwrap_or_else(|| format!("Mission {mid}"));
            let msg = format!(
                "Your assignment '{title}' is currently in progress. Return here once your objectives are complete."
            );
            let mut dlg = vec![
                super::dialogue_button(AgentDialogueAction::Complete.as_i64()),
                super::dialogue_button(AgentDialogueAction::Quit.as_i64()),
            ];
            if agent_info.is_locator {
                dlg.push(super::dialogue_button(
                    AgentDialogueAction::LocateCharacter.as_i64(),
                ));
            }
            return Some(Ok(PyRep::keyval([
                ("missionID", PyRep::Integer(mid as i64)),
                ("contentID", PyRep::Integer(mid as i64)),
                ("agentID", PyRep::Integer(agent_id)),
                ("title", PyRep::String(title)),
                ("state", PyRep::String(MissionState::Accepted.as_str().into())),
                ("missionState", PyRep::Integer(2)),
                ("briefing", PyRep::String(msg.clone())),
                ("agentSays", PyRep::String(msg)),
                ("dialogue", PyRep::List(dlg)),
            ])));
        }
    }

    if !is_agent_colocated(ctx, session, sys_id, agent_info).await {
        let sys_label = agent_info
            .solar_system_id
            .map(|sid| {
                ctx.sde
                    .solar_systems
                    .get(&sid)
                    .map(|s| s.name.clone())
                    .unwrap_or_else(|| sid.to_string())
            })
            .unwrap_or_else(|| "unknown system".to_string());
        let station_label = agent_info
            .station_id
            .map(|stid| {
                ctx.sde
                    .stations
                    .get(&stid)
                    .map(|s| s.name.clone())
                    .unwrap_or_else(|| stid.to_string())
            })
            .unwrap_or_else(|| "space".to_string());
        if is_implicit_greeting {
            let msg = format!(
                "Please dock at my station in {sys_label} ({station_label}) if you wish to request a new assignment."
            );
            return Some(Ok(PyRep::keyval([
                ("agentID", PyRep::Integer(agent_id)),
                ("state", PyRep::String("NotCoLocated".into())),
                ("missionState", PyRep::Integer(0)),
                ("briefing", PyRep::String(msg.clone())),
                ("agentSays", PyRep::String(msg)),
                ("dialogue", PyRep::List(Vec::new())),
            ])));
        }
        return Some(Err(BridgeRpcError { code: "AgentNotCoLocated".into(), message: format!("Agent {agent_id} is in system {sys_label} / station {station_label}, not character's current location (system {sys_id}, station {:?})", session.station_id), client_error: None }));
    }
    if is_storyline_agent_type(agent_info.agent_type_id) {
        return Some(Err(BridgeRpcError { code: "StorylineAgentRequiresReferral".into(), message: format!("Storyline agent {agent_id} (agentType {}) cannot be requested directly without a 16-mission referral", agent_info.agent_type_id), client_error: None }));
    }
    // V24 parity (`agents.pyj:OpenDialogueWindow`): `agentTypeAura = 11` rejects tutorial agent
    // dialogue with `NewNPEClickOnTutorialLinkDisabled`; locked as `UnimplementedRPC` by
    // `auth_persistence` and `agents_missions_extra_unit_tests` (#1204).
    if agent_info.agent_type_id == AGENT_TYPE_AURA {
        return Some(Err(BridgeRpcError { code: "UnimplementedRPC".into(), message: format!("Agent {agent_id} (agentType {}) uses Aura node-graph missions which are not yet implemented", agent_info.agent_type_id), client_error: None }));
    }
    let now = ctx.now_unix();
    if agent_info.agent_type_id == AGENT_TYPE_EPIC_ARC {
        let (arc_id, _) = resolve_epic_arc_id_for_agent(ctx, agent_id);
        let on_cd = ctx.db.with_snapshot(|snap| {
            load_epic_arc_states(snap, char_id).iter().any(|a| {
                resolve_entry_epic_arc_id(ctx, a) == arc_id
                    && a.cooldown_until_unix.is_some_and(|until| now < until)
            })
        });
        if on_cd {
            return Some(Err(BridgeRpcError { code: "EpicArcOnCooldown".into(), message: format!("Epic Arc {arc_id} (agent {agent_id}) is on 90-day repeat cooldown"), client_error: None }));
        }
    }
    if agent_info.agent_type_id == AGENT_TYPE_FACTIONAL_WARFARE {
        let req_fac = ctx.sde.factions.values().find(|f| f.militia_corporation_id == Some(agent_info.corporation_id)).map(|f| f.faction_id as i64);
        let ch_fac = ctx.db.with_snapshot(|snap| snap.characters.get(&char_id).and_then(|c| c.war_faction_id));
        if req_fac.is_some() && ch_fac != req_fac {
            return Some(Err(BridgeRpcError { code: "NotEnlistedInMilitia".into(), message: format!("FW agent {agent_id} requires enlistment in militia faction {req_fac:?} (have {ch_fac:?})"), client_error: None }));
        }
    }
    if matches!(
        agent_info.agent_type_id,
        AGENT_TYPE_CONCORD_DATA_CENTER | AGENT_TYPE_EVENT_COSMOS | AGENT_TYPE_CAREER
    ) {
        let already_done = ctx.db.with_snapshot(|snap| {
            snap.missions
                .has_history_for_agent_state(char_id, agent_id, MissionState::Completed)
        });
        if already_done {
            return Some(Err(BridgeRpcError { code: "OneTimeAgentMissionCompleted".into(), message: format!("One-time COSMOS / Data Center / Career agent {agent_id} mission has already been completed"), client_error: None }));
        }
    }

    if matches!(
        agent_info.agent_type_id,
        AGENT_TYPE_CONCORD_DATA_CENTER | AGENT_TYPE_EVENT_COSMOS | AGENT_TYPE_CAREER
    ) {
        let cosmos_expired = ctx.db.with_snapshot(|snap| {
            snap.missions
                .has_history_for_agent_state(char_id, agent_id, MissionState::Expired)
        });
        if cosmos_expired {
            return Some(Err(BridgeRpcError {
                code: "CosmosMissionExpired".into(),
                message: format!("One-time COSMOS agent {agent_id} mission offer has expired and cannot be re-offered"),
                client_error: None,
            }));
        }
    }

    let is_alpha = ctx.db.with_snapshot(|snap| {
        snap.characters.get(&char_id).is_some_and(|c| c.clone_grade <= 1)
    });
    if is_alpha && agent_info.level >= 4 {
        return Some(Err(BridgeRpcError {
            code: "CantDoMissionAlphaClone".into(),
            message: format!("Agent level {} requires Omega clone state", agent_info.level),
            client_error: None,
        }));
    }

    if agent_info.level == 5 {
        let agent_sys = agent_info.solar_system_id.unwrap_or(sys_id);
        let sec = ctx.sde.solar_systems.get(&agent_sys).map(|s| s.security_status).unwrap_or(1.0);
        if sec >= 0.45 {
            return Some(Err(BridgeRpcError {
                code: "CantDoMission".into(),
                message: format!("Level 5 agent {agent_id} cannot operate in high-security space ({sec:.2})"),
                client_error: None,
            }));
        }
    }

    let faction_id = ctx.sde.npc_corporations.get(&agent_info.corporation_id).and_then(|c| c.faction_id).map(|fid| fid as i64);
    let effective_standing = ctx.db.with_snapshot(|snap| {
        compute_effective_agent_standing(ctx, snap, char_id, agent_id, agent_info.corporation_id, faction_id)
    });
    if agent_info.level > 1 {
        let required_standing = ((agent_info.level as f64) - 1.0) * 2.0 - 1.0;
        if effective_standing < required_standing {
            if is_implicit_greeting {
                let refusal = format!(
                    "I am sorry, capsuleer, but I only offer assignments to pilots with an effective standing of at least {required_standing:.1} (yours is {effective_standing:.2})."
                );
                return Some(Ok(PyRep::keyval([
                    ("agentID", PyRep::Integer(agent_id)),
                    ("state", PyRep::String("Refused".into())),
                    ("missionState", PyRep::Integer(0)),
                    ("briefing", PyRep::String(refusal.clone())),
                    ("agentSays", PyRep::String(refusal)),
                    ("dialogue", PyRep::List(Vec::new())),
                ])));
            }
            return Some(Err(BridgeRpcError { code: "InsufficientAgentStanding".into(), message: format!("Agent {agent_id} (level {}) requires agent/corporation/faction standing >= {required_standing:.1}, character has {effective_standing:.2}", agent_info.level), client_error: None }));
        }
    } else if !matches!(
        agent_info.agent_type_id,
        AGENT_TYPE_STORYLINE | AGENT_TYPE_CAREER
    ) && effective_standing <= -2.0
    {
        if is_implicit_greeting {
            let refusal = format!(
                "I do not work with pilots whose standing has fallen so low ({effective_standing:.2}). Improve your standing above -2.0 first."
            );
            return Some(Ok(PyRep::keyval([
                ("agentID", PyRep::Integer(agent_id)),
                ("state", PyRep::String("Refused".into())),
                ("missionState", PyRep::Integer(0)),
                ("briefing", PyRep::String(refusal.clone())),
                ("agentSays", PyRep::String(refusal)),
                ("dialogue", PyRep::List(Vec::new())),
            ])));
        }
        return Some(Err(BridgeRpcError { code: "InsufficientAgentStanding".into(), message: format!("Agent {agent_id} (level 1) requires standing > -2.0, character has {effective_standing:.2}"), client_error: None }));
    }

    let is_rnd = is_rnd_agent(agent_info);
    if is_rnd {
        let has_research = ctx.db.with_snapshot(|snap| {
            load_rnd_research_entries(snap, char_id).iter().any(|r| r.agent_id == agent_id)
        });
        if !has_research {
            if is_implicit_greeting {
                let greeting = "Greetings, capsuleer. We do not have an active research project yet, but we can begin one whenever you are ready.".to_string();
                return Some(Ok(PyRep::keyval([
                    ("agentID", PyRep::Integer(agent_id)),
                    ("state", PyRep::String("Greeting".into())),
                    ("missionState", PyRep::Integer(0)),
                    ("briefing", PyRep::String(greeting.clone())),
                    ("agentSays", PyRep::String(greeting)),
                    (
                        "dialogue",
                        PyRep::List(vec![super::dialogue_button(
                            AgentDialogueAction::StartResearch.as_i64(),
                        )]),
                    ),
                ])));
            }
            return Some(Err(BridgeRpcError {
                code: "ResearchNotActive".into(),
                message: format!("Agent {agent_id} requires active research to offer daily missions"),
                client_error: None,
            }));
        }
    }

    let res = ctx.db.try_with_mut_snapshot(|snap| {
        if let Some(existing_active) = snap
            .missions
            .iter_by_character(char_id)
            .find(|m| m.agent_id == agent_id && m.state == MissionState::Offered)
        {
            let mid = existing_active.template_id;
            let tmpl_opt = ctx.sde.missions.get(&mid);
            let title = tmpl_opt.map(|t| t.title.clone()).unwrap_or_default();
            let dest_sid = existing_active.destination_station_id();
            let briefing = build_mission_briefing_text(
                ctx,
                agent_id,
                mid,
                &title,
                existing_active.solar_system_id,
                Some(existing_active),
            );
            let objectives = super::format_mission_objective_text(ctx, existing_active);
            let offer_expiry_unix = if existing_active.offer_expiry_unix > 0 {
                existing_active.offer_expiry_unix
            } else {
                now + mission_offer_duration_secs(
                    existing_active.kind,
                    tmpl_opt.is_some_and(is_storyline_template),
                )
            };
            return Ok((mid, title, briefing, objectives, dest_sid, offer_expiry_unix));
        }
        let is_heraldry_agent = agent_info.agent_type_id == AGENT_TYPE_HERALDRY
            || agent_info.division_id == DIVISION_HERALDRY;
        let arc_completed: Vec<u32> = if agent_info.agent_type_id == AGENT_TYPE_EPIC_ARC {
            let (arc_id, _) = resolve_epic_arc_id_for_agent(ctx, agent_id);
            load_epic_arc_states(snap, char_id)
                .into_iter()
                .filter(|a| {
                    resolve_entry_epic_arc_id(ctx, a) == arc_id && a.completed_at_unix.is_none()
                })
                .flat_map(|a| a.completed_missions)
                .collect()
        } else {
            Vec::new()
        };
        let recent_templates = snap.missions.recent_templates_for_agent(char_id, agent_id, 3);
        let history_count = snap.missions.count_history_for_agent(char_id, agent_id) as u64;
        let seed = mission_offer_selection_seed(char_id, agent_id, history_count);
        let next_tmpl = if is_heraldry_agent && explicit_agent {
            let candidates: Vec<&eve_sde::MissionTemplate> = ctx
                .sde
                .missions
                .values()
                .filter(|m| {
                    m.content_template
                        .as_deref()
                        .unwrap_or_default()
                        .contains("Heraldry")
                        && !snap.missions.contains_character_template(char_id, m.mission_id)
                })
                .collect();
            select_weighted_mission_template(&candidates, &recent_templates, seed)
        } else {
            let preferred: Vec<&eve_sde::MissionTemplate> = ctx
                .sde
                .missions
                .values()
                .filter(|m| {
                    mission_matches_agent_pool_with_sde(&ctx.sde, m, agent_info)
                        && m.has_standing_rewards
                        && !snap.missions.contains_character_template(char_id, m.mission_id)
                        && !arc_completed.contains(&m.mission_id)
                })
                .collect();
            select_weighted_mission_template(&preferred, &recent_templates, seed).or_else(|| {
                let fallback: Vec<&eve_sde::MissionTemplate> = ctx
                    .sde
                    .missions
                    .values()
                    .filter(|m| {
                        mission_matches_agent_pool_with_sde(&ctx.sde, m, agent_info)
                            && !snap.missions.contains_character_template(char_id, m.mission_id)
                            && !arc_completed.contains(&m.mission_id)
                    })
                    .collect();
                select_weighted_mission_template(&fallback, &recent_templates, seed)
            })
        };
        let Some(tmpl) = next_tmpl else {
            return Err(BridgeRpcError { code: "NoMissionsAvailable".into(), message: format!("No unoffered missions remaining in SDE pool for agent {agent_id} and character {char_id}"), client_error: None });
        };
        let mission_id = tmpl.mission_id;
        let title = tmpl.title.clone();
        let kind = decide_mission_kind(Some(tmpl), Some(agent_info));
        let offer_dur = mission_offer_duration_secs(kind, is_storyline_template(tmpl));
        let offer_expiry_unix = now + offer_dur;

        let target_sys = if is_fw_agent(agent_info) {
            resolve_fw_warzone_system(agent_info.corporation_id)
        } else {
            sys_id
        };
        let (objective, origin_sid, dest_sid, objectives) = match kind {
            MissionKind::ResearchTurnIn => {
                let qty = rnd_tritanium_required_qty(agent_info.level);
                (
                    MissionObjective::Delivery(DeliveryObjective {
                        item_type_id: Some(TYPE_TRITANIUM),
                        quantity: qty,
                    }),
                    agent_info.station_id,
                    None,
                    format!("Deliver {qty} units of Tritanium to agent station hangar."),
                )
            }
            MissionKind::DataCenterTurnIn => (
                MissionObjective::Delivery(DeliveryObjective {
                    item_type_id: Some(TYPE_DEFAULT_PIRATE_TAG),
                    quantity: 1,
                }),
                agent_info.station_id,
                None,
                "Deliver 1 Pirate Tag to agent station hangar.".to_string(),
            ),
            MissionKind::Courier => {
                let cd = resolve_courier_mission_details(ctx, tmpl, agent_info)?;
                let cargo_name = ctx.sde.types.get(&cd.cargo_type_id).map(|t| t.name.as_str()).unwrap_or("cargo");
                let dest_name = ctx.sde.stations.get(&cd.destination_station_id).map(|s| s.name.as_str()).unwrap_or("destination station");
                (
                    MissionObjective::Courier(CourierObjective {
                        cargo_type_id: Some(cd.cargo_type_id),
                        quantity: cd.cargo_quantity,
                        destination_station_id: Some(cd.destination_station_id),
                        granted_item_id: None,
                        granted_qty: 0,
                    }),
                    Some(cd.origin_station_id),
                    Some(cd.destination_station_id),
                    format!("Transport {} units of {} to {}.", cd.cargo_quantity, cargo_name, dest_name),
                )
            }
            MissionKind::Trade => {
                let td = resolve_trade_mission_details(ctx, tmpl);
                let trade_name = ctx.sde.types.get(&td.trade_type_id).map(|t| t.name.as_str()).unwrap_or("goods");
                (
                    MissionObjective::Delivery(DeliveryObjective {
                        item_type_id: Some(td.trade_type_id),
                        quantity: td.trade_quantity,
                    }),
                    agent_info.station_id,
                    None,
                    format!("Acquire and deliver {} units of {} to the agent station hangar.", td.trade_quantity, trade_name),
                )
            }
            MissionKind::Mining => {
                let md = resolve_mining_mission_details(ctx, tmpl);
                (
                    MissionObjective::Delivery(DeliveryObjective {
                        item_type_id: Some(md.ore_type_id),
                        quantity: md.required_units,
                    }),
                    agent_info.station_id,
                    None,
                    md.objective_text,
                )
            }
            MissionKind::Heraldry => {
                let hd = resolve_heraldry_mission_details(ctx, tmpl);
                let ship_name = ctx
                    .sde
                    .types
                    .get(&hd.ship_type_id)
                    .map(|t| t.name.as_str())
                    .unwrap_or("ship hull");
                (
                    MissionObjective::Delivery(DeliveryObjective {
                        item_type_id: Some(hd.ship_type_id),
                        quantity: hd.quantity,
                    }),
                    agent_info.station_id,
                    None,
                    format!(
                        "Deliver {}x {} (packaged) to the Paragon station hangar.",
                        hd.quantity, ship_name
                    ),
                )
            }
            MissionKind::Encounter => {
                let (wave_count, wave_tids, objective_text) =
                    resolve_initial_encounter_wave(ctx, tmpl, agent_info, target_sys);
                (
                    MissionObjective::Encounter(EncounterObjective {
                        npcs_remaining: wave_count,
                        spawned_npc_ball_ids: Vec::new(),
                        initial_wave_count: Some(wave_count),
                        initial_wave_types: wave_tids,
                        awaiting_downtime_respawn: false,
                    }),
                    agent_info.station_id,
                    None,
                    objective_text,
                )
            }
        };

        // Flag only true Anomic/Burner encounters; ordinary L4/L5 Security missions must not
        // inherit Burner hull restrictions or remote completion eligibility.
        let is_burner = is_anomic_burner_title(&title);
        let instance_id = snap.alloc_entity_id();
        let instance = MissionInstance {
            instance_id,
            character_id: char_id,
            agent_id,
            template_id: mission_id,
            state: MissionState::Offered,
            kind,
            solar_system_id: target_sys,
            current_room_id: 1,
            bookmark_id: None,
            origin_station_id: origin_sid,
            offered_level: Some(agent_info.level),
            is_anomic_burner: is_burner,
            offered_at_unix: now,
            offer_expiry_unix,
            accepted_at_unix: None,
            accept_expiry_unix: None,
            bonus_expiry_unix: None,
            site_origin_m: None,
            asteroid_entity_id: None,
            dungeon_instance_id: None,
            objective,
        };
        let briefing = build_mission_briefing_text(
            ctx,
            agent_id,
            mission_id,
            &title,
            target_sys,
            Some(&instance),
        );
        snap.missions
            .upsert_by_character_template(instance)
            .map_err(super::mission_store_rpc_err)?;
        Ok((mission_id, title, briefing, objectives, dest_sid, offer_expiry_unix))
    });

    match res {
        Ok((mission_id, title, briefing, objectives, dest_sid, expiry_unix)) => {
            let dialogue = PyRep::List(vec![
                super::dialogue_button(AgentDialogueAction::Accept.as_i64()),
                super::dialogue_button(AgentDialogueAction::Decline.as_i64()),
            ]);
            let CharacterMissionRewards {
                isk_reward,
                lp_reward,
                bonus_reward,
            } = compute_character_mission_rewards(ctx, char_id, agent_id, mission_id, sys_id);
            let bonus_window_secs =
                mission_bonus_window_secs(ctx, char_id, agent_id, mission_id);
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                OnAgentMissionChange {
                    action: "offered".into(),
                    agent_id,
                },
            );
            let clean_header = title.trim_start_matches("[d]").trim();
            let header_str = if clean_header.is_empty() { "Agent Transmission" } else { clean_header };
            let trans_kv = PyRep::keyval([("header", PyRep::String(header_str.to_string())), ("text", PyRep::String(briefing.clone())), ("icon", PyRep::String("res:/UI/Texture/WindowIcons/agent.png".into())), ("agentID", PyRep::Integer(agent_id))]);
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                OnIncomingTransmission {
                    transmission: trans_kv,
                    is_agent_mission: true,
                },
            );
            let mut offer_kvs = vec![
                ("missionID", PyRep::Integer(mission_id as i64)),
                ("contentID", PyRep::Integer(mission_id as i64)),
                ("agentID", PyRep::Integer(agent_id)),
                ("title", PyRep::String(title)),
                ("state", PyRep::String(MissionState::Offered.as_str().into())),
                ("missionState", PyRep::Integer(1)),
                ("briefing", PyRep::String(briefing.clone())),
                ("agentSays", PyRep::String(briefing)),
                ("objectives", PyRep::String(objectives)),
                ("dialogue", dialogue),
                ("iskReward", PyRep::Integer(isk_reward)),
                ("lpReward", PyRep::Integer(lp_reward)),
                ("bonusReward", PyRep::Integer(bonus_reward)),
                ("bonusWindowSecs", PyRep::Integer(bonus_window_secs as i64)),
                ("expiryUnix", PyRep::Integer(expiry_unix as i64)),
            ];
            if let Some(dsid) = dest_sid {
                offer_kvs.push(("destinationStationID", PyRep::Integer(dsid)));
            }
            Some(Ok(PyRep::keyval(offer_kvs)))
        }
        Err(e) => Some(Err(e)),
    }
}
