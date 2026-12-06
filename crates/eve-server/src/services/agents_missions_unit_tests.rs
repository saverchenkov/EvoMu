//! Unit and mutation-killing tests for `services::agents_missions`.

use super::*;
use crate::router::ServerContext;
use crate::services::agents_missions::agents_standings_arcs::{
    EpicArcStateEntry, RndResearchEntry, save_epic_arc_states, save_rnd_research_entries,
};
use crate::services::mission_fixture;
use eve_db::WorldRepository;
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::{AgentInfo, SdeRegistry};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

fn rowset_len(rep: &PyRep) -> usize {
    match rep {
        PyRep::Rowset { rows, .. } | PyRep::TupleSet { rows, .. } => rows.len(),
        PyRep::IndexRowset { items, .. } => items.len(),
        PyRep::List(items) | PyRep::Tuple(items) => items.len(),
        _ => rep.crowset_rows().map(|r| r.len()).unwrap_or(0),
    }
}

static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

fn test_ctx() -> ServerContext {
    if let Some(sde) = SHARED_SDE.get() {
        ServerContext::with_sde_and_repository(
            Arc::clone(sde),
            Arc::new(WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED)
    } else {
        let ctx = ServerContext::new().with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED);
        let _ = SHARED_SDE.set(Arc::clone(&ctx.sde));
        ctx
    }
}

fn char_session(char_id: i64, sys_id: u32, station_id: Option<i64>) -> SessionState {
    SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        corporation_id: Some(1_000_009),
        solar_system_id: Some(sys_id),
        station_id,
        ship_id: Some(100_000_001),
        ..Default::default()
    }
}

fn find_level1_standard_agent(ctx: &ServerContext) -> AgentInfo {
    ctx.sde
        .agents
        .values()
        .filter(|a| {
            a.level == 1
                && a.agent_type_id == 2
                && a.division_id == 24
                && a.solar_system_id.is_some_and(|sid| {
                    ctx.sde
                        .solar_systems
                        .get(&sid)
                        .is_some_and(|s| s.security_status >= 0.45)
                })
                && a.station_id.is_some()
        })
        .min_by_key(|a| a.agent_id)
        .cloned()
        .expect("SDE must contain a level 1 standard agent")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_agents_and_metadata_queries_cover_filters_and_branches() {
    let ctx = test_ctx();
    let ag = find_level1_standard_agent(&ctx);
    let sys_id = ag.solar_system_id.unwrap();
    let st_id = ag.station_id;
    let mut sess = char_session(90_000_001, sys_id, st_id);

    // GetAgents with level, division, corporation, agentType, and securityStatus filters
    let mut kw = HashMap::new();
    kw.insert("level".into(), PyRep::Integer(ag.level as i64));
    kw.insert("divisionID".into(), PyRep::Integer(ag.division_id as i64));
    kw.insert("corporationID".into(), PyRep::Integer(ag.corporation_id));
    kw.insert("agentTypeID".into(), PyRep::Integer(ag.agent_type_id as i64));
    kw.insert("securityStatus".into(), PyRep::String("highsec".into()));
    let rows_rep = handle(&ctx, &mut sess, "agentMgr", "GetAgents", &[], &kw)
        .await
        .unwrap()
        .unwrap();
    assert!(rowset_len(&rows_rep) > 0);
    if let PyRep::Rowset { columns, rows } = &rows_rep {
        let loc_idx = columns
            .iter()
            .position(|c| c == "isLocatorAgent")
            .expect("GetAgents must include isLocatorAgent column (#636)");
        assert!(matches!(rows[0][loc_idx], PyRep::Bool(_)));
    }

    // Lowsec / nullsec filters exclude highsec agents
    kw.insert("securityStatus".into(), PyRep::String("nullsec".into()));
    let _ = handle(&ctx, &mut sess, "agentMgr", "GetAgents", &[], &kw)
        .await
        .unwrap()
        .unwrap();

    // GetInfoServiceDetails & GetAgentLocationWrap
    let info = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "GetInfoServiceDetails",
        &[PyRep::Integer(ag.agent_id)],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(info.dict_get("agentID"), Some(&PyRep::Integer(ag.agent_id)));
    let loc_wrap = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "GetAgentLocationWrap",
        &[PyRep::Integer(ag.agent_id)],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(loc_wrap.dict_get("agentID"), Some(&PyRep::Integer(ag.agent_id)));

    // GetSolarSystemOfAgent
    let sol = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "GetSolarSystemOfAgent",
        &[PyRep::Integer(ag.agent_id)],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(sol, PyRep::Integer(sys_id as i64));
    assert_eq!(
        handle(
            &ctx,
            &mut sess,
            "agentMgr",
            "GetSolarSystemOfAgent",
            &[PyRep::Integer(999_999_999)],
            &HashMap::new(),
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "UnknownAgent"
    );

    // GetDungeonShipRestrictions, GetEntryPoint, GetMissionKeywords, GetStandingGainsForMission, IsCheatingWithAgent, GotoLocation
    let restr = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "GetDungeonShipRestrictions",
        &[],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        restr.dict_get("restrictedShipTypes"),
        Some(&PyRep::List(vec![]))
    );

    let ep = handle(&ctx, &mut sess, "agentMgr", "GetEntryPoint", &[], &HashMap::new())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ep.dict_get("bookmarkID"), Some(&PyRep::Integer(1)));

    let kw_res = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "GetMissionKeywords",
        &[],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(kw_res, PyRep::Dict(vec![]));

    let gains = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "GetStandingGainsForMission",
        &[PyRep::Integer(ag.agent_id)],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap();
    let PyRep::Dict(gain_entries) = gains else {
        panic!("expected dict");
    };
    assert_eq!(gain_entries.len(), 2);

    assert_eq!(
        handle(
            &ctx,
            &mut sess,
            "agentMgr",
            "IsCheatingWithAgent",
            &[],
            &HashMap::new(),
        )
        .await
        .unwrap()
        .unwrap(),
        PyRep::Bool(false)
    );
    // Docked GotoLocation must fail cleanly rather than succeeding as a no-op stub (#1367).
    let goto_err = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "GotoLocation",
        &[],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(goto_err.code, "ShipDocked");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mission_offer_restrictions_enforce_storyline_alpha_rnd_cosmos_and_standing_gates() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;

    // 1. Storyline agent (type 6 or 7) requires referral
    if let Some(sl_ag) = ctx
        .sde
        .agents
        .values()
        .filter(|a| matches!(a.agent_type_id, 6 | 7) && a.solar_system_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
    {
        let mut sess = char_session(char_id, sl_ag.solar_system_id.unwrap(), sl_ag.station_id);
        let err = handle(
            &ctx,
            &mut sess,
            "agentMgr",
            "GetOffer",
            &[PyRep::Integer(sl_ag.agent_id)],
            &HashMap::new(),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err.code, "StorylineAgentRequiresReferral");
    }

    // 2. Level 4 agent rejects Alpha clone (clone_grade = 1) and insufficient standing for Omega
    if let Some(l4_ag) = ctx
        .sde
        .agents
        .values()
        .filter(|a| {
            a.level == 4
                && a.agent_type_id == 2
                && a.solar_system_id.is_some()
                && a.station_id.is_some()
        })
        .min_by_key(|a| a.agent_id)
        .cloned()
    {
        let mut sess = char_session(char_id, l4_ag.solar_system_id.unwrap(), l4_ag.station_id);
        ctx.db.with_mut_snapshot(|snap| {
            snap.characters.get_mut(&char_id).unwrap().clone_grade = 1;
        });
        let err_alpha = handle(
            &ctx,
            &mut sess,
            "agentMgr",
            "GetOffer",
            &[PyRep::Integer(l4_ag.agent_id)],
            &HashMap::new(),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err_alpha.code, "CantDoMissionAlphaClone");

        // Upgrade to Omega (clone_grade = 2) with 0.0 standing -> InsufficientAgentStanding (needs >= 5.0)
        ctx.db.with_mut_snapshot(|snap| {
            let ch = snap.characters.get_mut(&char_id).unwrap();
            ch.clone_grade = 2;
            ch.standings.clear();
        });
        let err_st = handle(
            &ctx,
            &mut sess,
            "agentMgr",
            "GetOffer",
            &[PyRep::Integer(l4_ag.agent_id)],
            &HashMap::new(),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err_st.code, "InsufficientAgentStanding");

        // DoAction(None) returns Refused dialogue instead of raising InsufficientAgentStanding (#791)
        let refused_rep = handle(
            &ctx,
            &mut sess,
            "agentMgr",
            "DoAction",
            &[PyRep::Integer(l4_ag.agent_id)],
            &HashMap::new(),
        )
        .await
        .unwrap()
        .expect("DoAction(None) on L4 agent with insufficient standing returns Refused greeting");
        let refused_info = agent_action_info(&refused_rep);
        assert_eq!(
            refused_info.dict_get("state"),
            Some(&PyRep::String("Refused".into()))
        );
        assert!(refused_info
            .dict_get("agentSays")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.is_empty()));
        assert_eq!(
            refused_info.dict_get("dialogue"),
            Some(&PyRep::List(Vec::new()))
        );
    }

    // 3. R&D agent (type 4) requires active research for GetOffer, returns Greeting for DoAction(None) (#791)
    if let Some(rnd_ag) = ctx
        .sde
        .agents
        .values()
        .filter(|a| {
            a.agent_type_id == 4
                && a.level == 1
                && a.solar_system_id.is_some()
                && a.station_id.is_some()
        })
        .min_by_key(|a| a.agent_id)
        .cloned()
    {
        let mut sess = char_session(char_id, rnd_ag.solar_system_id.unwrap(), rnd_ag.station_id);
        let err_rnd = handle(
            &ctx,
            &mut sess,
            "agentMgr",
            "GetOffer",
            &[PyRep::Integer(rnd_ag.agent_id)],
            &HashMap::new(),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err_rnd.code, "ResearchNotActive");

        let rnd_greet = handle(
            &ctx,
            &mut sess,
            "agentMgr",
            "DoAction",
            &[PyRep::Integer(rnd_ag.agent_id)],
            &HashMap::new(),
        )
        .await
        .unwrap()
        .expect("DoAction(None) on R&D agent without active research returns Greeting");
        let rnd_greet_info = agent_action_info(&rnd_greet);
        assert_eq!(
            rnd_greet_info.dict_get("state"),
            Some(&PyRep::String("Greeting".into()))
        );
        assert!(matches!(
            rnd_greet_info.dict_get("dialogue"),
            Some(PyRep::List(items)) if !items.is_empty()
        ));
    }

    // 4. Epic Arc agent (type 10) on cooldown returns EpicArcOnCooldown
    if let Some(epic_ag) = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.agent_type_id == 10 && a.solar_system_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
    {
        let now = ctx.now_unix();
        let (arc_id, fac_id) = resolve_epic_arc_id_for_agent(&ctx, epic_ag.agent_id);
        ctx.db.with_mut_snapshot(|snap| {
            save_epic_arc_states(
                snap,
                char_id,
                &[EpicArcStateEntry {
                    epic_arc_id: arc_id,
                    agent_id: epic_ag.agent_id,
                    faction_id: fac_id,
                    chapter: 3,
                    completed_missions: vec![1],
                    chosen_branch: None,
                    completed_at_unix: Some(now),
                    cooldown_until_unix: Some(now + 99_999),
                }],
            );
        });
        let mut sess = char_session(char_id, epic_ag.solar_system_id.unwrap(), epic_ag.station_id);
        let err_cd = handle(
            &ctx,
            &mut sess,
            "agentMgr",
            "GetOffer",
            &[PyRep::Integer(epic_ag.agent_id)],
            &HashMap::new(),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err_cd.code, "EpicArcOnCooldown");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_mission_lifecycle_offer_accept_journal_briefing_complete_and_quit_works() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let ag = find_level1_standard_agent(&ctx);
    let sys_id = ag.solar_system_id.unwrap();
    let st_id = ag.station_id;
    let mut sess = char_session(char_id, sys_id, st_id);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
            ch.station_id = st_id;
            ch.standings.insert(ag.agent_id, 5.0);
            ch.standings.insert(ag.corporation_id, 5.0);
        }
    });

    // 1. Request mission offer (action 2)
    let offer = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "DoAction",
        &[PyRep::Integer(2), PyRep::Integer(ag.agent_id)],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap();
    let offer_info = agent_action_info(&offer);
    assert_eq!(offer_info.dict_get("state"), Some(&PyRep::String("Offered".into())));
    let mid = offer_info.dict_get("missionID").unwrap().as_i64().unwrap() as u32;
    let offer_win = offer_info
        .dict_get("bonusWindowSecs")
        .and_then(|v| v.as_i64())
        .expect("bonusWindowSecs on offer");
    assert!((600..7_200).contains(&offer_win));

    // 2. Accept mission (action 3)
    let accepted = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "DoAction",
        &[
            PyRep::Integer(3),
            PyRep::Integer(ag.agent_id),
            PyRep::Integer(mid as i64),
        ],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap();
    let accepted_info = agent_action_info(&accepted);
    assert_eq!(
        accepted_info.dict_get("state"),
        Some(&PyRep::String("Accepted".into()))
    );
    assert_eq!(accepted_info.dict_get("missionState"), Some(&PyRep::Integer(2)));
    assert_eq!(accepted_info.dict_get("bonusWindowSecs"), Some(&PyRep::Integer(offer_win)));

    // 3. GetMyJournalDetails and GetMissionBriefingInfo
    let now = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        save_rnd_research_entries(
            snap,
            char_id,
            &[RndResearchEntry {
                agent_id: ag.agent_id,
                research_type_id: 11442,
                points_per_day: 25.0,
                started_unix: now.saturating_sub(86_400),
                initial_points: 10.0,
            }],
        );
    });
    let journal = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "GetMyJournalDetails",
        &[],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap();
    let PyRep::Tuple(j_parts) = journal else {
        panic!("expected tuple");
    };
    assert_eq!(j_parts.len(), 2);

    let briefing = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "GetMissionBriefingInfo",
        &[PyRep::Integer(ag.agent_id), PyRep::Integer(mid as i64)],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        briefing.dict_get("ContentID"),
        Some(&PyRep::Integer(mid as i64))
    );
    assert_eq!(briefing.dict_get("Decline Time"), Some(&PyRep::Integer(-1)));
    assert_eq!(briefing.dict_get("Expiration Time"), Some(&PyRep::None));
    assert_eq!(briefing.dict_get("Mission Image"), Some(&PyRep::String(String::new())));
    assert_eq!(briefing.dict_get("Mission Keywords"), Some(&PyRep::Dict(Vec::new())));
    let briefing_str = briefing
        .dict_get("Mission Briefing ID")
        .and_then(|v| v.as_str())
        .expect("GetMissionBriefingInfo must include Mission Briefing ID string");
    assert!(!briefing_str.is_empty());
    assert!(
        !briefing_str.contains("Execute objectives in system"),
        "briefing must use mission-specific SDE details instead of fixed template: {briefing_str}"
    );
    if let Some(tmpl) = ctx.sde.missions.get(&mid) {
        if !tmpl.title.is_empty() {
            assert_eq!(
                briefing.dict_get("Mission Title ID"),
                Some(&PyRep::String(tmpl.title.clone()))
            );
            assert!(
                briefing_str.contains(&tmpl.title),
                "briefing must include mission title {:?}, got: {briefing_str}",
                tmpl.title
            );
        }
    }
    let journal_info = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "GetMissionJournalInfo",
        &[PyRep::Integer(ag.agent_id), PyRep::Integer(mid as i64)],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        journal_info.dict_get("missionID"),
        Some(&PyRep::Integer(mid as i64))
    );
    assert_eq!(
        journal_info.dict_get("bonusWindowSecs"),
        Some(&PyRep::Integer(offer_win))
    );

    // 4. Mark mission objectives ready (0 NPCs remaining and satisfy any required delivery item) and complete (action 6)
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::edit(snap, char_id, mid, |m| {
            m.npcs_remaining = 0;
            if m.has_metadata {
                m.required_delivery_type_id = None;
                m.required_delivery_qty = 0;
                m.destination_station_id = None;
            }
        });
    });
    let bal_before = ctx.db.with_snapshot(|s| s.characters[&char_id].balance.raw_cents());
    let completed = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "DoAction",
        &[
            PyRep::Integer(6),
            PyRep::Integer(ag.agent_id),
            PyRep::Integer(mid as i64),
        ],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap();
    let completed_info = agent_action_info(&completed);
    assert_eq!(
        completed_info.dict_get("state"),
        Some(&PyRep::String("Completed".into()))
    );
    assert_eq!(completed_info.dict_get("missionState"), Some(&PyRep::Integer(4)));
    let bal_after = ctx.db.with_snapshot(|s| s.characters[&char_id].balance.raw_cents());
    assert!(bal_after > bal_before);

    // 5. Offer a second mission and Decline/RemoveOfferFromJournal
    let offer2 = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "GetOffer",
        &[PyRep::Integer(ag.agent_id)],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap();
    let mid2 = agent_action_info(&offer2).dict_get("missionID").unwrap().as_i64().unwrap();
    let removed = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "RemoveOfferFromJournal",
        &[PyRep::Integer(mid2)],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        removed.dict_get("missionID"),
        Some(&PyRep::Integer(mid2))
    );
}

#[tokio::test]
async fn agent_mgr_implicit_greeting_vs_explicit_offer_and_client_compat_states() {
    use crate::router::BoundObjectEntry;
    use crate::services::mission_fixture::MissionFixture;

    // 1. Producer `agents_missions::build_agent_do_action_reply` state & fallback branches (`#796`, `#797`, `#933`)
    for (state_str, m_state, exp_comp, exp_dec, exp_quit) in [
        ("Accepted", 2_i64, false, false, false),
        ("Completed", 4_i64, true, false, false),
        ("Declined", 5_i64, false, true, false),
        ("Quit", 6_i64, false, false, true),
        ("Refused", 0_i64, false, false, false),
    ] {
        let rep = build_agent_do_action_reply(PyRep::keyval([
            ("missionID", PyRep::Integer(901)),
            ("state", PyRep::String(state_str.into())),
            ("missionState", PyRep::Integer(m_state)),
            ("dialogue", PyRep::List(vec![PyRep::Integer(2), PyRep::Tuple(vec![PyRep::Integer(6), PyRep::Integer(6)])])),
        ]));
        let PyRep::Tuple(outer) = rep else { panic!("expected 2-tuple for state={state_str}") };
        let PyRep::Tuple(inner) = &outer[0] else { panic!("expected inner tuple") };
        assert_eq!(inner[1], PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(2), PyRep::Integer(2)]), PyRep::Tuple(vec![PyRep::Integer(6), PyRep::Integer(6)])]));
        assert_eq!(outer[1].dict_get("missionCompleted"), Some(&PyRep::Bool(exp_comp)));
        assert_eq!(outer[1].dict_get("missionDeclined"), Some(&PyRep::Bool(exp_dec)));
        assert_eq!(outer[1].dict_get("missionQuit"), Some(&PyRep::Bool(exp_quit)));
    }

    // 2. `handle_with_bound("agentMgr", "DoAction", &[])` (`is_implicit_greeting == true`) vs explicit `DoAction([2])` (`#796`, `#797`), plus native space GetAgentLocationWrap:
    let mut ctx = ServerContext::new().with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED);
    let char_id = 90_000_001_i64;
    let kw = HashMap::new();

    if let Some(mut space_ag) = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.solar_system_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
    {
        space_ag.agent_id = 3_999_934;
        space_ag.station_id = None;
        std::sync::Arc::make_mut(&mut ctx.sde)
            .agents
            .insert(space_ag.agent_id, space_ag.clone());
        let mut space_sess = SessionState::new(7959);
        space_sess.user_id = Some(1);
        space_sess.character_id = Some(char_id);
        space_sess.solar_system_id = space_ag.solar_system_id;
        let loc_space = handle_with_bound(
            &ctx,
            &mut space_sess,
            None,
            "agentMgr",
            "GetAgentLocationWrap",
            &[PyRep::Integer(space_ag.agent_id)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            loc_space.dict_get("locationID"),
            Some(&PyRep::Integer(i64::from(space_ag.solar_system_id.unwrap())))
        );
        assert_eq!(loc_space.dict_get("typeID"), Some(&PyRep::Integer(5)));
    }

    let l2_ag = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.level == 2 && a.agent_type_id == 2 && a.station_id.is_some() && a.solar_system_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
        .unwrap();
    let (l2_sys, l2_st) = (l2_ag.solar_system_id.unwrap(), l2_ag.station_id.unwrap());
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = l2_sys;
            ch.station_id = Some(l2_st);
            ch.standings.clear();
            ch.standings.insert(l2_ag.agent_id, 0.5);
        }
    });
    let mut sess = SessionState::new(7960);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.solar_system_id = Some(l2_sys);
    sess.station_id = Some(l2_st);
    let sess_id = sess.session_id;
    let make_bound = |aid: i64| BoundObjectEntry {
        bound_id: 1, session_id: sess_id, user_id: 1, character_id: char_id,
        service: "agentMgr".into(), object_id: aid, oid_str: format!("agentMgr:{aid}"), ref_id: 1,
        is_simulated_stub: false,
    };

    let bound_l2 = make_bound(l2_ag.agent_id);
    let greet_l2 = handle_with_bound(&ctx, &mut sess, Some(&bound_l2), "agentMgr", "DoAction", &[], &kw).await.unwrap().unwrap();
    let greet_l2_info = agent_action_info(&greet_l2);
    assert_eq!(greet_l2_info.dict_get("state"), Some(&PyRep::String("Refused".into())));
    assert_eq!(greet_l2_info.dict_get("missionState"), Some(&PyRep::Integer(0)));
    assert_eq!(greet_l2_info.dict_get("dialogue"), Some(&PyRep::List(Vec::new())));

    let explicit_l2_err = handle_with_bound(&ctx, &mut sess, Some(&bound_l2), "agentMgr", "DoAction", &[PyRep::Integer(2)], &kw).await.unwrap().unwrap_err();
    assert_eq!(explicit_l2_err.code, "InsufficientAgentStanding");

    let l1_ag = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.level == 1 && a.agent_type_id == 2 && a.station_id.is_some() && a.solar_system_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
        .unwrap();
    let (l1_sys, l1_st) = (l1_ag.solar_system_id.unwrap(), l1_ag.station_id.unwrap());
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = l1_sys;
            ch.station_id = Some(l1_st);
            ch.standings.clear();
            ch.standings.insert(l1_ag.agent_id, -2.0);
        }
    });
    sess.solar_system_id = Some(l1_sys);
    sess.station_id = Some(l1_st);
    let bound_l1 = make_bound(l1_ag.agent_id);
    let greet_l1 = handle_with_bound(&ctx, &mut sess, Some(&bound_l1), "agentMgr", "DoAction", &[], &kw).await.unwrap().unwrap();
    assert_eq!(agent_action_info(&greet_l1).dict_get("state"), Some(&PyRep::String("Refused".into())));

    let mid = ctx.sde.missions.keys().copied().min().unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) { ch.standings.clear(); }
        mission_fixture::insert(
            snap,
            MissionFixture::accepted(char_id, mid, l1_ag.agent_id, l1_sys)
                .current_room_id(1)
                .npcs_remaining(1),
        );
    });
    let greet_acc = handle_with_bound(&ctx, &mut sess, Some(&bound_l1), "agentMgr", "DoAction", &[], &kw).await.unwrap().unwrap();
    let greet_acc_info = agent_action_info(&greet_acc);
    assert_eq!(greet_acc_info.dict_get("state"), Some(&PyRep::String("Accepted".into())));
    assert_eq!(greet_acc_info.dict_get("missionState"), Some(&PyRep::Integer(2)));
    assert_eq!(greet_acc_info.dict_get("missionID"), Some(&PyRep::Integer(mid as i64)));

    if let Some(rnd_ag) = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.agent_type_id == 4 && a.station_id.is_some() && a.solar_system_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
    {
        let (r_sys, r_st) = (rnd_ag.solar_system_id.unwrap(), rnd_ag.station_id.unwrap());
        ctx.db.with_mut_snapshot(|snap| {
            mission_fixture::clear_all(snap);
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.solar_system_id = r_sys;
                ch.station_id = Some(r_st);
                ch.standings.insert(rnd_ag.agent_id, 10.0);
                ch.standings.insert(rnd_ag.corporation_id, 10.0);
            }
        });
        sess.solar_system_id = Some(r_sys);
        sess.station_id = Some(r_st);
        let bound_rnd = make_bound(rnd_ag.agent_id);
        let greet_rnd = handle_with_bound(&ctx, &mut sess, Some(&bound_rnd), "agentMgr", "DoAction", &[], &kw).await.unwrap().unwrap();
        let greet_rnd_info = agent_action_info(&greet_rnd);
        assert_eq!(greet_rnd_info.dict_get("state"), Some(&PyRep::String("Greeting".into())));
        assert_eq!(greet_rnd_info.dict_get("missionState"), Some(&PyRep::Integer(0)));
        let Some((_, PyRep::List(actions))) = agent_action_dialogue(&greet_rnd) else {
            panic!("expected canonical dialogue actions")
        };
        assert!(actions.contains(&PyRep::Tuple(vec![PyRep::Integer(12), PyRep::Integer(12)])));
    }
}

#[cfg(test)]
#[path = "agents_missions_actions_and_completion_unit_tests.rs"]
mod agents_missions_actions_and_completion_unit_tests;

#[cfg(test)]
#[path = "agents_missions_warp_tests.rs"]
mod warp_tests;
