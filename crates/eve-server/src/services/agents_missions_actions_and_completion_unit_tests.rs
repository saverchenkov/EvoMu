//! Semantic unit tests split from `agents_missions_extra_unit_tests`.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::agents_missions::*;
use crate::services::mission_fixture::MissionFixture;
use eve_db::WorldRepository;
use eve_machonet::SessionState;
use eve_proto::BridgeRpcError;
use eve_sde::{AgentInfo, SdeRegistry};
use std::sync::{Arc, OnceLock};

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

fn char_session(char_id: i64, sys_id: Option<u32>, station_id: Option<i64>) -> SessionState {
    SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        corporation_id: Some(1_000_009),
        solar_system_id: sys_id,
        station_id,
        ship_id: Some(100_000_001),
        ..Default::default()
    }
}

async fn call_agent_mgr(
    ctx: &ServerContext,
    session: &mut SessionState,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    handle(ctx, session, "agentMgr", method, args, kwargs)
        .await
        .expect("agentMgr method must be dispatched")
}

fn find_standard_agent(ctx: &ServerContext, level: u8) -> AgentInfo {
    ctx.sde
        .agents
        .values()
        .filter(|a| {
            a.level == level
                && a.agent_type_id == 2
                && a.division_id == 24
                && a.solar_system_id.is_some_and(|sid| {
                    ctx.sde
                        .solar_systems
                        .get(&sid)
                        .is_some_and(|s| s.security_status >= 0.5)
                })
                && a.station_id.is_some()
        })
        .min_by_key(|a| a.agent_id)
        .cloned()
        .expect("SDE must contain standard security agent")
}

fn make_timed_mission(
    mid: u32,
    char_id: i64,
    agent_id: i64,
    sys_id: u32,
    state: &str,
    bm_id: Option<i64>,
    offer_exp: u64,
    accept_exp: Option<u64>,
) -> MissionFixture {
    MissionFixture::new(char_id, mid, agent_id, sys_id, state)
        .current_room_id(1)
        .bookmark_id(bm_id)
        .offered_at_unix(100)
        .offer_expiry_unix(offer_exp)
        .accepted_at_unix(accept_exp.map(|_| 100))
        .accept_expiry_unix(accept_exp)
        .offered_level(Some(1))
}

fn make_plain_mission(
    mid: u32,
    char_id: i64,
    agent_id: i64,
    sys_id: u32,
    state: &str,
    bm_id: Option<i64>,
) -> MissionFixture {
    MissionFixture::new(char_id, mid, agent_id, sys_id, state)
        .current_room_id(1)
        .bookmark_id(bm_id)
}
use crate::services::agents_missions::agents_standings_arcs::{
    RndResearchEntry, save_rnd_research_entries,
};
use crate::services::mission_fixture;
use eve_db::{BookmarkRecord, InventoryFlag, InventoryItemRecord};
use eve_proto::PyRep;
use std::collections::HashMap;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn journal_expiration_sweep_and_briefing_objective_formatting_branches() {
    let ctx = test_ctx();
    ctx.set_clock(std::sync::Arc::new(
        eve_db::clock::VirtualServerClock::with_fixed_base(1_800_000_000),
    ));
    let char_id = 90_000_001_i64;
    let ag = find_standard_agent(&ctx, 1);
    let sys_id = ag.solar_system_id.unwrap();
    let st_id = ag.station_id.unwrap();
    let mut sess = char_session(char_id, Some(sys_id), Some(st_id));
    let kw = HashMap::new();
    let now = ctx.now_unix();

    let (mid_exp_offer, mid_exp_accept, mid_active) = (10_001_u32, 10_002_u32, 10_003_u32);

    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::insert(
            snap,
            make_timed_mission(
                mid_exp_offer,
                char_id,
                ag.agent_id,
                sys_id,
                "Offered",
                None,
                now.saturating_sub(10),
                None,
            ),
        );

        mission_fixture::insert(
            snap,
            make_timed_mission(
                mid_exp_accept,
                char_id,
                ag.agent_id,
                sys_id,
                "Accepted",
                None,
                now + 1000,
                Some(now.saturating_sub(5)),
            ),
        );

        mission_fixture::insert(
            snap,
            make_timed_mission(
                mid_active,
                char_id,
                ag.agent_id,
                sys_id,
                "Accepted",
                Some(888_001),
                now + 86_400,
                Some(now + 86_400),
            )
            .required_delivery_type_id(Some(34))
            .required_delivery_qty(250)
            .destination_station_id(Some(st_id))
            .origin_station_id(Some(st_id))
            .offered_level(Some(3)),
        );
        snap.bookmarks.insert(
            888_001,
            BookmarkRecord {
                bookmark_id: 888_001,
                owner_id: char_id,
                solar_system_id: sys_id,
                label: "Pocket BM".into(),
                x: 1000.0,
                y: 2000.0,
                z: 3000.0,
                item_id: None,
                memo: "Mission Pocket Destination".into(),
                folder_id: None,
                is_shared: false,
            },
        );

        save_rnd_research_entries(
            snap,
            char_id,
            &[RndResearchEntry {
                agent_id: ag.agent_id,
                research_type_id: 11442,
                points_per_day: 50.0,
                started_unix: now.saturating_sub(2 * 86_400),
                initial_points: 100.0,
            }],
        );
    });

    let journal = call_agent_mgr(&ctx, &mut sess, "GetMyJournalDetails", &[], &kw).await.unwrap();
    let PyRep::Tuple(parts) = journal else { panic!("expected tuple") };
    let PyRep::List(missions) = &parts[0] else { panic!("expected missions list") };
    assert_eq!(missions.len(), 1);
    let PyRep::Tuple(m0) = &missions[0] else { panic!("expected V24 10-tuple mission row") };
    assert_eq!(m0.len(), 10);
    assert_eq!(m0[0], PyRep::Integer(2));
    assert_eq!(m0[2], PyRep::String("UI/Agents/MissionTypes/Courier".into()));
    assert_eq!(m0[9], PyRep::Integer(mid_active as i64));

    let PyRep::List(research) = &parts[1] else { panic!("expected research list") };
    assert_eq!(research[0].dict_get("points"), Some(&PyRep::Real(200.0)));

    ctx.db.with_snapshot(|snap| {
        assert!(mission_fixture::get(snap, char_id, mid_exp_offer).is_none());
        assert_eq!(
            mission_fixture::latest_history(snap, char_id, mid_exp_offer).as_deref(),
            Some("Expired")
        );
        assert!(mission_fixture::get(snap, char_id, mid_exp_accept).is_none());
        assert_eq!(
            mission_fixture::latest_history(snap, char_id, mid_exp_accept).as_deref(),
            Some("Failed")
        );
    });

    let obj_info = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(ag.agent_id), PyRep::Integer(mid_active as i64)],
        &kw,
    )
    .await
    .unwrap();
    let Some(PyRep::List(objs)) = obj_info.dict_get("objectives") else { panic!("expected V24 objectives list") };
    assert_eq!(objs.len(), 2);
    let PyRep::Tuple(trans_entry) = &objs[1] else { panic!("expected transport tuple") };
    assert_eq!(trans_entry[0], PyRep::String("transport".into()));
    let PyRep::Tuple(trans_args) = &trans_entry[1] else { panic!("expected transport args") };
    assert_eq!(trans_args[4].dict_get("typeID"), Some(&PyRep::Integer(34)));
    assert_eq!(trans_args[4].dict_get("quantity"), Some(&PyRep::Integer(250)));

    let failed_info = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionJournalInfo",
        &[PyRep::Integer(ag.agent_id), PyRep::Integer(mid_exp_accept as i64)],
        &kw,
    )
    .await
    .unwrap();
    assert_eq!(failed_info.dict_get("missionState"), Some(&PyRep::Integer(3)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn do_action_colocation_fw_cosmos_and_standing_error_branches() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let ag = find_standard_agent(&ctx, 1);
    let sys_id = ag.solar_system_id.unwrap();
    let st_id = ag.station_id.unwrap();
    let kw = HashMap::new();

    // 1. AgentNotCoLocated when character is in a different solar system
    let mut wrong_sys_sess = char_session(char_id, Some(sys_id + 1), Some(st_id));
    assert_eq!(
        call_agent_mgr(&ctx, &mut wrong_sys_sess, "DoAction", &[PyRep::Integer(2), PyRep::Integer(ag.agent_id)], &kw)
            .await
            .unwrap_err()
            .code,
        "AgentNotCoLocated"
    );

    // 2. Level 1 standard agent with standing <= -2.0 -> InsufficientAgentStanding
    let mut sess = char_session(char_id, Some(sys_id), Some(st_id));
    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.standings.clear();
        ch.standings.insert(ag.agent_id, -2.0);
        ch.standings.insert(ag.corporation_id, -2.0);
    });
    assert_eq!(
        call_agent_mgr(&ctx, &mut sess, "DoAction", &[PyRep::Integer(2), PyRep::Integer(ag.agent_id)], &kw)
            .await
            .unwrap_err()
            .code,
        "InsufficientAgentStanding"
    );

    // 3. FW agent (agent_type_id == 9) requires militia enlistment
    if let Some(fw_ag) = ctx
        .sde
        .agents
        .values()
        .filter(|a| {
            a.agent_type_id == 9
                && a.solar_system_id.is_some()
                && ctx.sde.factions.values().any(|f| f.militia_corporation_id == Some(a.corporation_id))
        })
        .min_by_key(|a| a.agent_id)
        .cloned()
    {
        let mut fw_sess = char_session(char_id, fw_ag.solar_system_id, fw_ag.station_id);
        ctx.db.with_mut_snapshot(|snap| {
            snap.characters.get_mut(&char_id).unwrap().war_faction_id = None;
        });
        assert_eq!(
            call_agent_mgr(&ctx, &mut fw_sess, "GetOffer", &[PyRep::Integer(fw_ag.agent_id)], &kw)
                .await
                .unwrap_err()
                .code,
            "NotEnlistedInMilitia"
        );
    }

    // 4. One-time COSMOS / Career agent (type 5, 8, or 12) Completed vs Expired checks
    if let Some(cosmos_ag) = ctx
        .sde
        .agents
        .values()
        .filter(|a| matches!(a.agent_type_id, 5 | 8 | 12) && a.solar_system_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
    {
        let mut c_sess = char_session(char_id, cosmos_ag.solar_system_id, cosmos_ag.station_id);
        ctx.db.with_mut_snapshot(|snap| {
            mission_fixture::insert(
                snap,
                make_plain_mission(
                    88_001,
                    char_id,
                    cosmos_ag.agent_id,
                    cosmos_ag.solar_system_id.unwrap(),
                    "Completed",
                    None,
                ),
            );
        });
        assert_eq!(
            call_agent_mgr(&ctx, &mut c_sess, "GetOffer", &[PyRep::Integer(cosmos_ag.agent_id)], &kw)
                .await
                .unwrap_err()
                .code,
            "OneTimeAgentMissionCompleted"
        );

        ctx.db.with_mut_snapshot(|snap| {
            mission_fixture::edit(snap, char_id, 88_001, |m| {
                m.state = "Expired".into();
            });
        });
        assert_eq!(
            call_agent_mgr(&ctx, &mut c_sess, "GetOffer", &[PyRep::Integer(cosmos_ag.agent_id)], &kw)
                .await
                .unwrap_err()
                .code,
            "CosmosMissionExpired"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mission_completion_expiry_penalty_and_courier_delivery_branches() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let ag = find_standard_agent(&ctx, 1);
    let sys_id = ag.solar_system_id.unwrap();
    let st_id = ag.station_id.unwrap();
    let mut sess = char_session(char_id, Some(sys_id), Some(st_id));
    let kw = HashMap::new();
    let now = ctx.now_unix();
    let mid = ctx
        .sde
        .missions
        .iter()
        .filter(|(_, t)| {
            let ct = t.content_template.as_deref().unwrap_or_default();
            t.is_courier && !ct.contains("Trade") && !ct.contains("Heraldry")
        })
        .min_by_key(|&(&id, _)| id)
        .or_else(|| {
            ctx.sde
                .missions
                .iter()
                .filter(|(_, t)| {
                    let ct = t.content_template.as_deref().unwrap_or_default();
                    !ct.contains("Trade") && !ct.contains("Heraldry")
                })
                .min_by_key(|&(&id, _)| id)
        })
        .map(|(&id, _)| id)
        .unwrap_or_else(|| ctx.sde.missions.keys().copied().min().expect("SDE mission"));

    // 1. Accepting an expired offer returns MissionOfferExpired
    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.clone_grade = 2;
        ch.solar_system_id = sys_id;
        ch.station_id = Some(st_id);
        ch.standings.insert(ag.agent_id, 5.0);
        ch.standings.insert(ag.corporation_id, 5.0);
        mission_fixture::insert(
            snap,
            make_timed_mission(mid, char_id, ag.agent_id, sys_id, "Offered", None, now.saturating_sub(1), None),
        );
    });
    assert_eq!(
        call_agent_mgr(
            &ctx,
            &mut sess,
            "DoAction",
            &[PyRep::Integer(3), PyRep::Integer(ag.agent_id), PyRep::Integer(mid as i64)],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "MissionOfferExpired"
    );

    // 2. Completing an expired accepted mission returns MissionExpired and deducts standings
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::insert(
            snap,
            make_timed_mission(mid, char_id, ag.agent_id, sys_id, "Accepted", None, now + 500, Some(now.saturating_sub(1)))
                .npcs_remaining(0),
        );
    });
    assert_eq!(
        call_agent_mgr(
            &ctx,
            &mut sess,
            "DoAction",
            &[PyRep::Integer(6), PyRep::Integer(ag.agent_id), PyRep::Integer(mid as i64)],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "MissionExpired"
    );
    ctx.db.with_snapshot(|snap| {
        assert!(mission_fixture::get(snap, char_id, mid).is_none());
        assert_eq!(
            mission_fixture::latest_history(snap, char_id, mid).as_deref(),
            Some("Failed")
        );
        assert!((snap.characters[&char_id].standings[&ag.agent_id] - 4.90).abs() < 1e-6);
    });

    // 3. Courier mission completion: wrong station -> CourierNotAtDestinationStation, missing cargo -> MissionIncomplete, valid cargo -> Completed
    let dest_st = ctx
        .sde
        .stations
        .keys()
        .copied()
        .filter(|&k| k != st_id)
        .min()
        .unwrap_or(st_id + 1);
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::insert(
            snap,
            make_timed_mission(mid, char_id, ag.agent_id, sys_id, "Accepted", None, now + 86_400, Some(now + 86_400))
                .npcs_remaining(0)
                .bonus_expiry_unix(Some(now.saturating_sub(10))) // expired bonus -> bonusReward == 0
                .required_delivery_type_id(Some(3683))
                .required_delivery_qty(10)
                .granted_courier_item_id(Some(950_001))
                .granted_courier_qty(10)
                .destination_station_id(Some(dest_st))
                .origin_station_id(Some(st_id)),
        );
    });
    let expired_obj = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(ag.agent_id), PyRep::Integer(mid as i64)],
        &kw,
    )
    .await
    .expect("GetMissionObjectiveInfo when bonus expired");
    assert_eq!(
        expired_obj.dict_get("bonusRewards"),
        Some(&PyRep::List(Vec::new())),
        "GetMissionObjectiveInfo must also clear bonusRewards once bonusExpiryUnix passes"
    );
    assert_eq!(
        call_agent_mgr(
            &ctx,
            &mut sess,
            "DoAction",
            &[PyRep::Integer(6), PyRep::Integer(ag.agent_id), PyRep::Integer(mid as i64)],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "CourierNotAtDestinationStation"
    );

    sess.station_id = Some(dest_st);
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().station_id = Some(dest_st);
    });
    assert_eq!(
        call_agent_mgr(
            &ctx,
            &mut sess,
            "DoAction",
            &[PyRep::Integer(6), PyRep::Integer(ag.agent_id), PyRep::Integer(mid as i64)],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "MissionIncomplete"
    );

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            950_001,
            InventoryItemRecord {
                item_id: 950_001,
                type_id: 3683,
                owner_id: char_id,
                location_id: dest_st,
                flag: InventoryFlag::Hangar,
                quantity: 10,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.item_custom_names.insert(950_001, format!("courier_cargo:{char_id}:{mid}"));
    });
    let done = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(6), PyRep::Integer(ag.agent_id), PyRep::Integer(mid as i64)],
        &kw,
    )
    .await
    .unwrap();
    let done_info = agent_action_info(&done);
    assert_eq!(done_info.dict_get("state"), Some(&PyRep::String("Completed".into())));
    assert_eq!(done_info.dict_get("bonusReward"), Some(&PyRep::Integer(0)));
    ctx.db.with_snapshot(|snap| assert!(!snap.items.contains_key(&950_001)));

    // 4. Issue #979: Remote Start Conversation (DoAction(None)) returns KeyVal dialogue
    //    both when no mission is accepted ("NotCoLocated") and when an "Accepted" mission is active,
    //    while explicit DoAction(1) / GetOffer from a remote system still returns AgentNotCoLocated.
    let remote_sys_id = ctx
        .sde
        .solar_systems
        .keys()
        .copied()
        .find(|&s| s != sys_id)
        .unwrap_or(30_000_142);
    let mut remote_sess = char_session(char_id, Some(remote_sys_id), None);
    let mut kw_agent = HashMap::new();
    kw_agent.insert("agentID".into(), PyRep::Integer(ag.agent_id));
    let remote_greet = call_agent_mgr(&ctx, &mut remote_sess, "DoAction", &[PyRep::None], &kw_agent)
        .await
        .expect("remote DoAction(None) greeting should succeed");
    let remote_greet_info = agent_action_info(&remote_greet);
    assert_eq!(
        remote_greet_info.dict_get("state"),
        Some(&PyRep::String("NotCoLocated".into()))
    );
    assert_eq!(
        remote_greet_info.dict_get("dialogue"),
        Some(&PyRep::List(Vec::new()))
    );
    let Some(PyRep::String(agent_says)) = remote_greet_info.dict_get("agentSays") else {
        panic!("remote greeting must include agentSays string");
    };
    assert!(
        !agent_says.contains("Some(") && !agent_says.contains("None"),
        "remote greeting dialogue must not format Rust Option Debug output: {agent_says}"
    );
    assert_eq!(
        remote_greet_info.dict_get("briefing"),
        Some(&PyRep::String(agent_says.clone()))
    );
    assert_eq!(
        call_agent_mgr(
            &ctx,
            &mut remote_sess,
            "DoAction",
            &[PyRep::Integer(1), PyRep::Integer(ag.agent_id)],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "AgentNotCoLocated"
    );

    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::insert(
            snap,
            make_plain_mission(mid, char_id, ag.agent_id, sys_id, "Accepted", None),
        );
    });
    let remote_accepted_greet =
        call_agent_mgr(&ctx, &mut remote_sess, "DoAction", &[PyRep::None], &kw_agent)
            .await
            .expect("remote DoAction(None) with Accepted mission should return mission briefing");
    let remote_accepted_info = agent_action_info(&remote_accepted_greet);
    assert_eq!(
        remote_accepted_info.dict_get("state"),
        Some(&PyRep::String("Accepted".into()))
    );
    assert_eq!(
        remote_accepted_info.dict_get("missionState"),
        Some(&PyRep::Integer(2))
    );

    // 5. Issues #791 & #979: Calling GetMissionBriefingInfo / GetMissionObjectiveInfo on a different
    //    agent when an active mission exists for `ag.agent_id` returns Ok(PyRep::None) instead of
    //    leaking `ag.agent_id`'s mission into another agent's dialogue window (while GetMissionJournalInfo
    //    still returns MissionNotActive).
    let other_agent_id = ctx
        .sde
        .agents
        .keys()
        .copied()
        .find(|&aid| aid != ag.agent_id)
        .unwrap_or(ag.agent_id + 1);
    assert_eq!(
        call_agent_mgr(
            &ctx,
            &mut remote_sess,
            "GetMissionBriefingInfo",
            &[PyRep::Integer(other_agent_id)],
            &kw,
        )
        .await
        .expect("unbound GetMissionBriefingInfo returns None when not active"),
        PyRep::None
    );
    assert_eq!(
        call_agent_mgr(
            &ctx,
            &mut remote_sess,
            "GetMissionJournalInfo",
            &[PyRep::Integer(other_agent_id)],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "MissionNotActive"
    );
    assert_eq!(
        call_agent_mgr(
            &ctx,
            &mut remote_sess,
            "GetMissionObjectiveInfo",
            &[PyRep::Integer(other_agent_id)],
            &kw,
        )
        .await
        .expect("unbound GetMissionObjectiveInfo returns None when not active"),
        PyRep::None
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unbound_briefing_and_objective_info_reject_completed_and_declined_missions() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let ag = find_standard_agent(&ctx, 1);
    let sys_id = ag.solar_system_id.unwrap();
    let st_id = ag.station_id.unwrap();
    let mut sess = char_session(char_id, Some(sys_id), Some(st_id));
    let kw = HashMap::new();

    for (state, mid) in [("Completed", 10_201_u32), ("Declined", 10_202_u32)] {
        ctx.db.with_mut_snapshot(|snap| {
            mission_fixture::clear_all(snap);
            mission_fixture::insert(
                snap,
                make_plain_mission(mid, char_id, ag.agent_id, sys_id, state, None),
            );
        });
        assert_eq!(
            call_agent_mgr(
                &ctx,
                &mut sess,
                "GetMissionBriefingInfo",
                &[PyRep::Integer(ag.agent_id)],
                &kw,
            )
            .await
            .expect("unbound GetMissionBriefingInfo returns None for completed/declined"),
            PyRep::None,
            "unbound GetMissionBriefingInfo(agent_id) must return None for {state} missions"
        );
        assert_eq!(
            call_agent_mgr(
                &ctx,
                &mut sess,
                "GetMissionObjectiveInfo",
                &[PyRep::Integer(ag.agent_id)],
                &kw,
            )
            .await
            .expect("unbound GetMissionObjectiveInfo returns None for completed/declined"),
            PyRep::None,
            "unbound GetMissionObjectiveInfo(agent_id) must return None for {state} missions"
        );
        assert_eq!(
            call_agent_mgr(
                &ctx,
                &mut sess,
                "GetMissionBriefingInfo",
                &[],
                &kw,
            )
            .await
            .expect("unbound GetMissionBriefingInfo() returns None for completed/declined"),
            PyRep::None,
            "unbound GetMissionBriefingInfo() with no args must return None for {state} missions"
        );
    }

    // Regression check: explicit (agent_id, mission_id) still works for completed/declined history lookup
    let ok_obj = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(ag.agent_id), PyRep::Integer(10_202)],
        &kw,
    )
    .await
    .expect("explicit mission_id lookup remains valid");
    assert!(ok_obj.dict_get("objectives").is_some());

    // Unbound Offered mission remains accessible when co-located and blocked when remote
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::insert(
            snap,
            make_plain_mission(10_203, char_id, ag.agent_id, sys_id, "Offered", None),
        );
    });
    assert_ne!(
        call_agent_mgr(
            &ctx,
            &mut sess,
            "GetMissionBriefingInfo",
            &[PyRep::Integer(ag.agent_id)],
            &kw,
        )
        .await
        .expect("co-located GetMissionBriefingInfo"),
        PyRep::None
    );

    let mut remote_sess = char_session(char_id, Some(sys_id + 1), None);
    assert_eq!(
        call_agent_mgr(
            &ctx,
            &mut remote_sess,
            "GetMissionBriefingInfo",
            &[PyRep::Integer(ag.agent_id)],
            &kw,
        )
        .await
        .expect("remote Offered GetMissionBriefingInfo returns None"),
        PyRep::None
    );
    assert_eq!(
        call_agent_mgr(
            &ctx,
            &mut remote_sess,
            "GetMissionObjectiveInfo",
            &[PyRep::Integer(ag.agent_id)],
            &kw,
        )
        .await
        .expect("remote Offered GetMissionObjectiveInfo returns None"),
        PyRep::None
    );
    // Explicit `(agent_id, mission_id)` on a remote Offered mission must also fail closed.
    assert_eq!(
        call_agent_mgr(
            &ctx,
            &mut remote_sess,
            "GetMissionBriefingInfo",
            &[PyRep::Integer(ag.agent_id), PyRep::Integer(10_203)],
            &kw,
        )
        .await
        .expect("remote explicit Offered GetMissionBriefingInfo returns None"),
        PyRep::None
    );
    assert_eq!(
        call_agent_mgr(
            &ctx,
            &mut remote_sess,
            "GetMissionObjectiveInfo",
            &[PyRep::Integer(ag.agent_id), PyRep::Integer(10_203)],
            &kw,
        )
        .await
        .expect("remote explicit Offered GetMissionObjectiveInfo returns None"),
        PyRep::None
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gh998_gh999_gh1000_bookmarks_dungeon_owner_and_courier_item_notification() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let ag = find_standard_agent(&ctx, 1);
    let sys_id = ag.solar_system_id.unwrap();
    let st_id = ag.station_id.unwrap();
    let mut sess = char_session(char_id, Some(sys_id), Some(st_id));
    let kw = HashMap::new();
    let now = ctx.now_unix();

    // Pick a real non-courier mission (#998 bookmark + #999 dungeon ownerID) and a deterministic non-Trade/non-Heraldry courier mission (#1000, #1370).
    let encounter_mid = ctx
        .sde
        .missions
        .values()
        .filter(|m| {
            let ct = m.content_template.as_deref().unwrap_or_default();
            !m.is_courier
                && !ct.contains("Courier")
                && !ct.contains("Trade")
                && !ct.contains("Heraldry")
        })
        .min_by_key(|m| m.mission_id)
        .map(|m| m.mission_id)
        .unwrap_or(10_301);
    let courier_mid = ctx
        .sde
        .missions
        .values()
        .filter(|m| {
            let ct = m.content_template.as_deref().unwrap_or_default();
            m.is_courier && !ct.contains("Trade") && !ct.contains("Heraldry")
        })
        .min_by_key(|m| m.mission_id)
        .map(|m| m.mission_id)
        .expect("SDE should contain at least one courier mission");

    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::insert(
            snap,
            make_timed_mission(
                encounter_mid,
                char_id,
                ag.agent_id,
                sys_id,
                "Accepted",
                Some(888_998),
                now + 86_400,
                Some(now + 86_400),
            ),
        );
        snap.bookmarks.insert(
            888_998,
            BookmarkRecord {
                bookmark_id: 888_998,
                owner_id: char_id,
                solar_system_id: sys_id,
                label: "Mission Pocket".into(),
                x: 100.0,
                y: 200.0,
                z: 300.0,
                item_id: None,
                memo: "Mission Pocket Destination".into(),
                folder_id: None,
                is_shared: false,
            },
        );
    });

    // #998: GetMyJournalDetails bookmarks include hint, locationID, and 0-based locationNumber
    let journal = call_agent_mgr(&ctx, &mut sess, "GetMyJournalDetails", &[], &kw)
        .await
        .expect("GetMyJournalDetails");
    let PyRep::Tuple(j_parts) = journal else {
        panic!("expected tuple from GetMyJournalDetails");
    };
    let PyRep::List(ref j_missions) = j_parts[0] else {
        panic!("expected missions list");
    };
    let PyRep::Tuple(enc_row) = j_missions
        .iter()
        .find(|r| {
            matches!(r, PyRep::Tuple(cols) if cols.get(9) == Some(&PyRep::Integer(encounter_mid as i64)))
        })
        .expect("encounter mission in journal")
    else {
        panic!("expected 10-tuple journal row");
    };
    let PyRep::List(bms) = &enc_row[6] else {
        panic!("expected bookmarks list");
    };
    assert_eq!(bms.len(), 1);
    assert!(
        bms[0]
            .dict_get("hint")
            .and_then(PyRep::as_str)
            .is_some_and(|s| s.starts_with("UI/Agents/"))
    );
    assert_eq!(bms[0].dict_get("locationID"), Some(&PyRep::Integer(sys_id as i64)));
    assert_eq!(bms[0].dict_get("solarSystemID"), Some(&PyRep::Integer(sys_id as i64)));
    assert_eq!(bms[0].dict_get("solarsystemID"), Some(&PyRep::Integer(sys_id as i64)));
    assert_eq!(bms[0].dict_get("locationNumber"), Some(&PyRep::Integer(0)));
    assert_eq!(bms[0].dict_get("agentID"), Some(&PyRep::Integer(ag.agent_id)));
    assert_eq!(bms[0].dict_get("locationType"), Some(&PyRep::String("dungeon".into())));
    assert_eq!(bms[0].dict_get("itemID"), Some(&PyRep::None));
    assert_eq!(bms[0].dict_get("typeID"), Some(&PyRep::Integer(5)));

    // #1017: Bookmark referencing an SDE station item carries itemID and station_type_id
    // ONLY when explicitly linked via `mission.bookmark_id` (not via memo text substring).
    let station_id = ctx
        .sde
        .stations
        .values()
        .find(|s| s.solar_system_id == sys_id)
        .map(|s| (s.station_id, s.station_type_id as i64));
    if let Some((st_id, st_type_id)) = station_id {
        let st_bm_id = 91_000_002_i64;
        ctx.db.with_mut_snapshot(|snap| {
            snap.bookmarks.insert(
                st_bm_id,
                eve_db::BookmarkRecord {
                    bookmark_id: st_bm_id,
                    owner_id: char_id,
                    item_id: Some(st_id),
                    solar_system_id: sys_id,
                    x: 100.0,
                    y: 200.0,
                    z: 300.0,
                    label: "Mission Pocket Station".into(),
                    memo: "Mission Pocket Station".into(),
                    folder_id: None,
                    is_shared: false,
                },
            );
        });
        // While mission.bookmark_id still points to 888_998, an unlinked personal bookmark
        // whose memo happens to contain "Mission Pocket" must NOT be attached to the mission.
        let journal_unlinked = call_agent_mgr(&ctx, &mut sess, "GetMyJournalDetails", &[], &kw)
            .await
            .expect("GetMyJournalDetails before linking station bookmark");
        let PyRep::Tuple(ju_parts) = journal_unlinked else {
            panic!("expected tuple");
        };
        let PyRep::List(ref ju_missions) = ju_parts[0] else {
            panic!("expected missions");
        };
        let PyRep::Tuple(enc_row_unlinked) = ju_missions
            .iter()
            .find(|r| {
                matches!(r, PyRep::Tuple(cols) if cols.get(9) == Some(&PyRep::Integer(encounter_mid as i64)))
            })
            .expect("encounter row unlinked")
        else {
            panic!("expected 10-tuple journal row");
        };
        let PyRep::List(bms_unlinked) = &enc_row_unlinked[6] else {
            panic!("expected bookmarks list");
        };
        assert!(
            bms_unlinked
                .iter()
                .all(|b| b.dict_get("bookmarkID") != Some(&PyRep::Integer(st_bm_id))),
            "unlinked bookmark with 'Mission Pocket' memo must not attach to mission journal"
        );

        // Link the station bookmark to the mission and verify station itemID/typeID serialization.
        ctx.db.with_mut_snapshot(|snap| {
            mission_fixture::edit(snap, char_id, encounter_mid, |m| {
                m.bookmark_id = Some(st_bm_id);
            });
        });
        let journal2 = call_agent_mgr(&ctx, &mut sess, "GetMyJournalDetails", &[], &kw)
            .await
            .expect("GetMyJournalDetails with station bookmark");
        let PyRep::Tuple(j2_parts) = journal2 else {
            panic!("expected tuple");
        };
        let PyRep::List(ref j2_missions) = j2_parts[0] else {
            panic!("expected missions");
        };
        let PyRep::Tuple(enc_row2) = j2_missions
            .iter()
            .find(|r| {
                matches!(r, PyRep::Tuple(cols) if cols.get(9) == Some(&PyRep::Integer(encounter_mid as i64)))
            })
            .expect("encounter row2")
        else {
            panic!("expected 10-tuple journal row2");
        };
        let PyRep::List(bms2) = &enc_row2[6] else {
            panic!("expected bookmarks list2");
        };
        let st_bm = bms2
            .iter()
            .find(|b| b.dict_get("bookmarkID") == Some(&PyRep::Integer(st_bm_id)))
            .expect("station bookmark");
        assert_eq!(st_bm.dict_get("itemID"), Some(&PyRep::Integer(st_id)));
        assert_eq!(st_bm.dict_get("typeID"), Some(&PyRep::Integer(st_type_id)));
        assert_eq!(st_bm.dict_get("solarsystemID"), Some(&PyRep::Integer(sys_id as i64)));
    }

    // #999: GetMissionObjectiveInfo dungeons[].ownerID is an NPC faction or corp ID, never ag.agent_id
    let obj_info = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(ag.agent_id), PyRep::Integer(encounter_mid as i64)],
        &kw,
    )
    .await
    .expect("GetMissionObjectiveInfo");
    let Some(PyRep::List(dungeons)) = obj_info.dict_get("dungeons") else {
        panic!("expected dungeons list");
    };
    assert_eq!(dungeons.len(), 1);
    let dun_owner = dungeons[0]
        .dict_get("ownerID")
        .and_then(PyRep::as_i64)
        .expect("dungeon ownerID");
    assert_ne!(dun_owner, ag.agent_id, "dungeon ownerID must never be agent character ID");
    assert!(
        (500_000..3_000_000).contains(&dun_owner),
        "dungeon ownerID {dun_owner} must be NPC faction or corp ID"
    );

    // #1000: Accepting a Courier mission via DoAction(3) emits OnItemChange for granted_courier_item_id
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::insert(
            snap,
            make_timed_mission(courier_mid, char_id, ag.agent_id, sys_id, "Offered", None, now + 86_400, None)
                .required_delivery_type_id(Some(34))
                .required_delivery_qty(6)
                .origin_station_id(Some(st_id))
                .destination_station_id(Some(st_id)),
        );
    });
    let _ = ctx.db.acquire_online_lock(1, sess.session_id, Some(char_id), false, now);
    let _ = ctx.drain_notifications_for_char(char_id);

    call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[
            PyRep::Integer(3),
            PyRep::Integer(ag.agent_id),
            PyRep::Integer(courier_mid as i64),
        ],
        &kw,
    )
    .await
    .expect("DoAction(3) accept courier");

    let granted_cid = ctx
        .db
        .with_snapshot(|snap| mission_fixture::get(snap, char_id, courier_mid).and_then(|m| m.granted_courier_item_id))
        .expect("granted_courier_item_id recorded");
    let notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        notifs.iter().any(|n| {
            n.event == "OnItemChange"
                && format!("{:?}", n.args).contains(&granted_cid.to_string())
        }),
        "Accepting Courier mission must emit OnItemChange containing granted_courier_item_id={granted_cid}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bound_get_my_journal_details_filters_by_bound_agent_id_1016() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let mut agent_ids: Vec<i64> = ctx.sde.agents.keys().copied().take(2).collect();
    agent_ids.sort_unstable();
    assert_eq!(agent_ids.len(), 2, "expected at least 2 agents in SDE");
    let (ag1_id, ag2_id) = (agent_ids[0], agent_ids[1]);
    let sys_id = ctx.sde.agents[&ag1_id].solar_system_id.unwrap_or(30_000_142);
    let st_id = ctx.sde.agents[&ag1_id].station_id.unwrap_or(60_003_760);
    let mut sess = char_session(char_id, Some(sys_id), Some(st_id));
    let kw = HashMap::new();
    let now = ctx.now_unix();
    let (mid1, mid2) = (21_001_u32, 21_002_u32);

    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::insert(
            snap,
            make_timed_mission(mid1, char_id, ag1_id, sys_id, "Accepted", None, now + 86_400, Some(now + 86_400)),
        );

        mission_fixture::insert(
            snap,
            make_timed_mission(mid2, char_id, ag2_id, sys_id, "Offered", None, now + 86_400, None),
        );

        save_rnd_research_entries(
            snap,
            char_id,
            &[
                RndResearchEntry {
                    agent_id: ag1_id,
                    research_type_id: 11442,
                    points_per_day: 10.0,
                    started_unix: now,
                    initial_points: 5.0,
                },
                RndResearchEntry {
                    agent_id: ag2_id,
                    research_type_id: 11442,
                    points_per_day: 20.0,
                    started_unix: now,
                    initial_points: 15.0,
                },
            ],
        );
    });

    // Unbound call returns all missions and research entries for the character.
    let unbound = call_agent_mgr(&ctx, &mut sess, "GetMyJournalDetails", &[], &kw)
        .await
        .expect("unbound GetMyJournalDetails");
    let PyRep::Tuple(u_parts) = unbound else { panic!("expected tuple") };
    let PyRep::List(u_missions) = &u_parts[0] else { panic!("expected missions list") };
    let PyRep::List(u_research) = &u_parts[1] else { panic!("expected research list") };
    assert_eq!(u_missions.len(), 2);
    assert_eq!(u_research.len(), 2);

    // Bound call on agentMgr object_id = ag1_id returns only ag1_id's mission and research entry (#1016).
    let bound_ag1 = crate::router::BoundObjectEntry {
        bound_id: 10_009,
        session_id: sess.session_id,
        user_id: 1,
        character_id: char_id,
        service: "agentMgr".into(),
        object_id: ag1_id,
        oid_str: format!("agentMgr:{ag1_id}"),
        ref_id: 1,
        is_simulated_stub: false,
    };
    let res_ag1 = crate::services::agents_missions::handle_with_bound(
        &ctx,
        &mut sess,
        Some(&bound_ag1),
        "agentMgr",
        "GetMyJournalDetails",
        &[],
        &kw,
    )
    .await
    .expect("handled")
    .expect("bound GetMyJournalDetails ag1");
    let PyRep::Tuple(b1_parts) = res_ag1 else { panic!("expected tuple") };
    let PyRep::List(b1_missions) = &b1_parts[0] else { panic!("expected missions list") };
    let PyRep::List(b1_research) = &b1_parts[1] else { panic!("expected research list") };
    assert_eq!(b1_missions.len(), 1);
    let PyRep::Tuple(b1_row) = &b1_missions[0] else { panic!("expected 10-tuple b1") };
    assert_eq!(b1_row[4], PyRep::Integer(ag1_id));
    assert_eq!(b1_row[9], PyRep::Integer(mid1 as i64));
    assert_eq!(b1_research.len(), 1);
    assert_eq!(b1_research[0].dict_get("agentID"), Some(&PyRep::Integer(ag1_id)));

    // Bound call on agentMgr object_id = ag2_id returns only ag2_id's mission and research entry.
    let bound_ag2 = crate::router::BoundObjectEntry {
        bound_id: 10_010,
        session_id: sess.session_id,
        user_id: 1,
        character_id: char_id,
        service: "agentMgr".into(),
        object_id: ag2_id,
        oid_str: format!("agentMgr:{ag2_id}"),
        ref_id: 2,
        is_simulated_stub: false,
    };
    let res_ag2 = crate::services::agents_missions::handle_with_bound(
        &ctx,
        &mut sess,
        Some(&bound_ag2),
        "agentMgr",
        "GetMyJournalDetails",
        &[],
        &kw,
    )
    .await
    .expect("handled")
    .expect("bound GetMyJournalDetails ag2");
    let PyRep::Tuple(b2_parts) = res_ag2 else { panic!("expected tuple") };
    let PyRep::List(b2_missions) = &b2_parts[0] else { panic!("expected missions list") };
    let PyRep::List(b2_research) = &b2_parts[1] else { panic!("expected research list") };
    assert_eq!(b2_missions.len(), 1);
    let PyRep::Tuple(b2_row) = &b2_missions[0] else { panic!("expected 10-tuple b2") };
    assert_eq!(b2_row[4], PyRep::Integer(ag2_id));
    assert_eq!(b2_row[9], PyRep::Integer(mid2 as i64));
    assert_eq!(b2_research.len(), 1);
    assert_eq!(b2_research[0].dict_get("agentID"), Some(&PyRep::Integer(ag2_id)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gh1023_courier_objective_info_emits_station_corp_owners_and_normalizes_for_v24() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    // Naki Vikkiras (3016134) at Ikuchi VI - Moon 6 - Ytiri Storage (60000403, corp 1000004),
    // delivering to Hirtamon VII - Moon 5 - Zainou Biotech Production (60001807, corp 1000016),
    // or fallback to any courier mission if specific IDs are absent in a minimal SDE.
    let agent_id = if ctx.sde.agents.contains_key(&3_016_134) {
        3_016_134
    } else {
        find_standard_agent(&ctx, 1).agent_id
    };
    let agent = ctx.sde.agents.get(&agent_id).expect("agent in sde").clone();
    let origin_sid = agent.station_id.unwrap_or(60_000_403);
    let dest_sid = if ctx.sde.stations.contains_key(&60_001_807) {
        60_001_807
    } else {
        ctx.sde
            .stations
            .keys()
            .copied()
            .find(|&sid| sid != origin_sid)
            .unwrap_or(origin_sid)
    };
    let expected_pickup_owner = ctx
        .sde
        .stations
        .get(&origin_sid)
        .map(|s| s.owner_corporation_id)
        .filter(|&v| v > 0)
        .unwrap_or(agent.corporation_id);
    let expected_dropoff_owner = ctx
        .sde
        .stations
        .get(&dest_sid)
        .map(|s| s.owner_corporation_id)
        .filter(|&v| v > 0)
        .unwrap_or(expected_pickup_owner);
    let sys_id = agent.solar_system_id.unwrap_or(30_000_138);
    let mission_id = ctx
        .sde
        .missions
        .values()
        .filter(|m| {
            let ct = m.content_template.as_deref().unwrap_or_default();
            m.is_courier && !ct.contains("Trade") && !ct.contains("Heraldry")
        })
        .min_by_key(|m| m.mission_id)
        .map(|m| m.mission_id)
        .unwrap_or(72_001);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.characters.get_mut(&char_id) {
            c.solar_system_id = sys_id;
            c.station_id = Some(origin_sid);
        }
        mission_fixture::insert(
            snap,
            make_plain_mission(mission_id, char_id, agent_id, sys_id, "Accepted", None)
                .offered_at_unix(1_700_000_000)
                .offer_expiry_unix(1_700_086_400)
                .accepted_at_unix(Some(1_700_000_100))
                .accept_expiry_unix(Some(1_700_086_500))
                .bonus_expiry_unix(Some(1_700_001_900))
                .required_delivery_type_id(Some(3683))
                .required_delivery_qty(6)
                .granted_courier_qty(6)
                .destination_station_id(Some(dest_sid))
                .origin_station_id(Some(origin_sid))
                .offered_level(Some(agent.level)),
        );
    });

    let mut sess = char_session(char_id, Some(sys_id), Some(origin_sid));
    let raw_obj = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(agent_id), PyRep::Integer(mission_id as i64)],
        &HashMap::new(),
    )
    .await
    .expect("raw GetMissionObjectiveInfo");
    let Some(PyRep::List(objs)) = raw_obj.dict_get("objectives") else {
        panic!("expected V24 objectives list");
    };
    assert_eq!(objs.len(), 2);
    let PyRep::Tuple(agent_obj) = &objs[0] else { panic!() };
    let PyRep::Tuple(agent_vals) = &agent_obj[1] else { panic!() };
    assert_eq!(agent_vals[0], PyRep::Integer(agent_id));
    let PyRep::Tuple(trans_obj) = &objs[1] else { panic!() };
    assert_eq!(trans_obj[0], PyRep::String("transport".into()));
    let PyRep::Tuple(trans_vals) = &trans_obj[1] else { panic!() };
    assert_eq!(trans_vals[0], PyRep::Integer(expected_pickup_owner));
    assert_eq!(trans_vals[2], PyRep::Integer(expected_dropoff_owner));
    assert_ne!(trans_vals[0], PyRep::Integer(agent_id));
    assert_ne!(trans_vals[2], PyRep::Integer(agent_id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn per_mission_bonus_window_accept_and_objective_expiry_zeroes_bonus() {
    let ctx = test_ctx();
    let clock = std::sync::Arc::new(eve_db::clock::VirtualServerClock::with_fixed_base(
        1_800_100_000,
    ));
    ctx.set_clock(clock.clone());
    let char_id = 90_000_001_i64;
    let ag1 = find_standard_agent(&ctx, 1);
    let ag4 = find_standard_agent(&ctx, 4);

    // Seed Offered L1 Patriotic Measures (2 of 5) (13_512 -> 44m = 2_640s) and L4 The Sansha Spies (900 -> 4h = 14_400s)
    let sys1 = ag1.solar_system_id.unwrap();
    let st1 = ag1.station_id.unwrap();
    let mut sess = char_session(char_id, Some(sys1), Some(st1));
    let kw = HashMap::new();
    let base_now = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.clone_grade = 2; // Omega so L4 agent acceptance is allowed
            ch.solar_system_id = sys1;
            ch.station_id = Some(st1);
        }
        mission_fixture::insert(
            snap,
            make_timed_mission(13_512, char_id, ag1.agent_id, sys1, "Offered", None, base_now + 86_400, None)
                .current_room_id(1)
                .required_delivery_type_id(Some(3683))
                .required_delivery_qty(4)
                .granted_courier_item_id(Some(960_512))
                .granted_courier_qty(4)
                .origin_station_id(Some(st1))
                .destination_station_id(Some(st1)),
        );
        snap.items.insert(
            960_512,
            InventoryItemRecord {
                item_id: 960_512,
                type_id: 3683,
                owner_id: char_id,
                location_id: st1,
                flag: InventoryFlag::Hangar,
                quantity: 4,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.item_custom_names
            .insert(960_512, format!("courier_cargo:{char_id}:13512"));
    });

    let acc_13512 = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(3), PyRep::Integer(ag1.agent_id), PyRep::Integer(13_512)],
        &kw,
    )
    .await
    .expect("accept 13512");
    let acc_13512_info = agent_action_info(&acc_13512);
    assert_eq!(acc_13512_info.dict_get("bonusWindowSecs"), Some(&PyRep::Integer(2_640)));
    assert_eq!(
        acc_13512_info.dict_get("bonusExpiryUnix"),
        Some(&PyRep::Integer((base_now + 2_640) as i64))
    );

    // Before 2,640s elapse, GetMissionObjectiveInfo shows non-zero Wiki-calibrated bonusReward (25,000 ISK * neg_factor)
    let obj_before = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(ag1.agent_id), PyRep::Integer(13_512)],
        &kw,
    )
    .await
    .expect("GetMissionObjectiveInfo active");
    let Some(PyRep::List(active_bonus)) = obj_before.dict_get("bonusRewards") else {
        panic!("expected bonusRewards list");
    };
    assert_eq!(active_bonus.len(), 1);
    let PyRep::Tuple(bonus_tup) = &active_bonus[0] else { panic!() };
    assert!(bonus_tup[2].as_i64().unwrap_or(0) >= 25_000);
    assert_eq!(bonus_tup[4], PyRep::Integer(44));

    // Advance 2,641s past 13_512's 44-minute window -> GetMissionObjectiveInfo and Complete both return 0 bonusReward
    eve_db::ServerClock::advance_secs(&*clock, 2_641);
    let obj_after = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(ag1.agent_id), PyRep::Integer(13_512)],
        &kw,
    )
    .await
    .expect("GetMissionObjectiveInfo expired");
    assert_eq!(obj_after.dict_get("bonusRewards"), Some(&PyRep::List(Vec::new())));
    let done_13512 = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(6), PyRep::Integer(ag1.agent_id), PyRep::Integer(13_512)],
        &kw,
    )
    .await
    .expect("complete expired 13512");
    assert_eq!(agent_action_info(&done_13512).dict_get("bonusReward"), Some(&PyRep::Integer(0)));

    // L4 Sansha Spies (900) accepts with its 4h (14,400s) window and pays full 510,000*neg bonus before expiry
    let sys4 = ag4.solar_system_id.unwrap();
    let st4 = ag4.station_id.unwrap();
    let now4 = ctx.now_unix();
    let mut sess4 = char_session(char_id, Some(sys4), Some(st4));
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys4;
            ch.station_id = Some(st4);
        }
        snap.skills.remove(&char_id);
        mission_fixture::insert(
            snap,
            make_timed_mission(900, char_id, ag4.agent_id, sys4, "Offered", None, now4 + 86_400, None)
                .current_room_id(1)
                .offered_level(Some(4)),
        );
    });
    let acc_900 = call_agent_mgr(
        &ctx,
        &mut sess4,
        "DoAction",
        &[PyRep::Integer(3), PyRep::Integer(ag4.agent_id), PyRep::Integer(900)],
        &kw,
    )
    .await
    .expect("accept 900");
    let acc_900_info = agent_action_info(&acc_900);
    assert_eq!(acc_900_info.dict_get("bonusWindowSecs"), Some(&PyRep::Integer(14_400)));
    assert_eq!(
        acc_900_info.dict_get("bonusExpiryUnix"),
        Some(&PyRep::Integer((now4 + 14_400) as i64))
    );
    let done_900 = call_agent_mgr(
        &ctx,
        &mut sess4,
        "DoAction",
        &[PyRep::Integer(6), PyRep::Integer(ag4.agent_id), PyRep::Integer(900)],
        &kw,
    )
    .await
    .expect("complete 900 within 4h window");
    let done_900_info = agent_action_info(&done_900);
    assert_eq!(done_900_info.dict_get("iskReward"), Some(&PyRep::Integer(358_000)));
    assert_eq!(done_900_info.dict_get("bonusReward"), Some(&PyRep::Integer(510_000)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reaccept_respawning_missing_npcs_preserves_bonus_expiry_deadline() {
    let ctx = test_ctx();
    let clock = std::sync::Arc::new(eve_db::clock::VirtualServerClock::with_fixed_base(
        1_800_200_000,
    ));
    ctx.set_clock(clock.clone());
    let char_id = 90_000_001_i64;
    let ag1 = find_standard_agent(&ctx, 1);
    let sys1 = ag1.solar_system_id.unwrap();
    let st1 = ag1.station_id.unwrap();
    let mut sess = char_session(char_id, Some(sys1), Some(st1));
    let kw = HashMap::new();
    let base_now = ctx.now_unix();

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys1;
            ch.station_id = Some(st1);
        }
        snap.skills.remove(&char_id);
        mission_fixture::insert(
            snap,
            make_timed_mission(13_777, char_id, ag1.agent_id, sys1, "Offered", None, base_now + 86_400, None)
                .current_room_id(1)
                .npcs_remaining(2),
        );
    });

    let acc1 = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(3), PyRep::Integer(ag1.agent_id), PyRep::Integer(13_777)],
        &kw,
    )
    .await
    .expect("first accept 13_777");
    let acc1_info = agent_action_info(&acc1);
    assert_eq!(acc1_info.dict_get("spawnedNpcBallID"), Some(&PyRep::None));
    assert_eq!(acc1_info.dict_get("bonusWindowSecs"), Some(&PyRep::Integer(3_600)));
    let expected_accept_expiry = base_now + 604_800;
    let expected_bonus_expiry = base_now + 3_600;
    assert_eq!(
        acc1_info.dict_get("expiryUnix"),
        Some(&PyRep::Integer(expected_accept_expiry as i64))
    );
    assert_eq!(
        acc1_info.dict_get("bonusExpiryUnix"),
        Some(&PyRep::Integer(expected_bonus_expiry as i64))
    );

    // Re-accepting an already-Accepted mission must reject cleanly with InvalidMissionState (PVE-020).
    let reaccept_err = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(3), PyRep::Integer(ag1.agent_id), PyRep::Integer(13_777)],
        &kw,
    )
    .await
    .unwrap_err();
    assert_eq!(reaccept_err.code, "InvalidMissionState");

    // Put pilot ship in space and warp to the dungeon pocket -> spawns wave on pocket entry.
    let ship_id = 100_000_001_i64;
    let start_pos = ctx
        .sde
        .stations
        .get(&st1)
        .map(|s| s.position)
        .unwrap_or(glam::DVec3::ZERO);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.solar_system_id = sys1;
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: sys1 as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..InventoryItemRecord::default()
            },
        );
    });
    sess.station_id = None;
    sess.ship_id = Some(ship_id);
    let sys_handle = ctx.systems.get_or_spawn(sys1);
    sys_handle
        .spawn_ball_with_combat(
            eve_destiny::Ball {
                id: ship_id,
                type_id: 587,
                position: start_pos,
                velocity: glam::DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 1.0,
                mass: 1_000_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: eve_destiny::MovementMode::Stop,
            },
            eve_destiny::CombatState::default(),
        )
        .await
        .expect("spawn ship in space");
    call_agent_mgr(
        &ctx,
        &mut sess,
        "WarpToLocation",
        &[PyRep::String("dungeon".into()), PyRep::Integer(13_777)],
        &kw,
    )
    .await
    .expect("initial dungeon warp spawns wave");

    // Despawn NPC balls so pocket re-entry after bonus expiry triggers respawn while preserving deadlines.
    let initial_balls = ctx.db.with_snapshot(|snap| {
        mission_fixture::get(snap, char_id, 13_777)
            .map(|m| m.spawned_npc_ball_ids)
            .unwrap_or_default()
    });
    assert!(!initial_balls.is_empty());
    for bid in initial_balls {
        let _ = sys_handle.remove_ball(bid).await;
    }

    eve_db::ServerClock::advance_secs(&*clock, 3_650);
    let _ = sys_handle.set_ball_position(ship_id, start_pos).await;
    let _ = sys_handle
        .set_movement_mode(ship_id, eve_destiny::MovementMode::Stop)
        .await;
    call_agent_mgr(
        &ctx,
        &mut sess,
        "WarpToLocation",
        &[PyRep::String("dungeon".into()), PyRep::Integer(13_777)],
        &kw,
    )
    .await
    .expect("second dungeon warp respawns missing NPCs");

    ctx.db.with_snapshot(|snap| {
        let meta = mission_fixture::get(snap, char_id, 13_777).expect("fixture preserved");
        assert!(!meta.spawned_npc_ball_ids.is_empty());
        assert_eq!(meta.accepted_at_unix, Some(base_now));
        assert_eq!(meta.accept_expiry_unix, Some(expected_accept_expiry));
        assert_eq!(meta.bonus_expiry_unix, Some(expected_bonus_expiry));
    });

    // Clear the respawned NPCs, dock back at agent station, and complete -> expired bonus deadline must yield bonusReward == 0.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(st1);
        }
        if let Some(ship) = snap.items.get_mut(&ship_id) {
            ship.location_id = st1;
            ship.flag = InventoryFlag::Hangar;
        }
        mission_fixture::edit(snap, char_id, 13_777, |m| {
            m.npcs_remaining = 0;
        });
    });
    sess.station_id = Some(st1);
    let done = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(6), PyRep::Integer(ag1.agent_id), PyRep::Integer(13_777)],
        &kw,
    )
    .await
    .expect("complete respawned 13_777");
    assert_eq!(agent_action_info(&done).dict_get("bonusReward"), Some(&PyRep::Integer(0)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn get_mission_briefing_info_uses_mission_specific_text_instead_of_fixed_template() {
    let mut ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let kw = HashMap::new();

    // Deterministically pick SDE templates across mission categories so each yields its own briefing.
    let combat_tmpl = ctx
        .sde
        .missions
        .values()
        .filter(|m| {
            let ct = m.content_template.as_deref().unwrap_or_default();
            !m.is_courier && ct.contains("BasicKill") && !ct.contains("EpicArc")
        })
        .min_by_key(|m| m.mission_id)
        .cloned()
        .expect("combat mission in SDE");
    let courier_tmpl = ctx
        .sde
        .missions
        .values()
        .filter(|m| {
            let ct = m.content_template.as_deref().unwrap_or_default();
            m.is_courier && !ct.contains("Trade") && !ct.contains("Heraldry") && !ct.contains("EpicArc")
        })
        .min_by_key(|m| m.mission_id)
        .cloned()
        .expect("courier mission in SDE");
    let mining_tmpl = ctx
        .sde
        .missions
        .values()
        .filter(|m| {
            m.content_template
                .as_deref()
                .unwrap_or_default()
                .contains("Mining")
        })
        .min_by_key(|m| m.mission_id)
        .cloned()
        .expect("mining mission in SDE");
    let trade_tmpl = ctx
        .sde
        .missions
        .values()
        .filter(|m| {
            let ct = m.content_template.as_deref().unwrap_or_default();
            ct.contains("Trade") && !ct.contains("EpicArc")
        })
        .min_by_key(|m| m.mission_id)
        .cloned()
        .expect("trade mission in SDE");

    // Add a synthetic mission with explicit non-templatized prose in content_template
    // to verify custom mission text in SDE is surfaced directly.
    let custom_mid = 990_204_u32;
    let custom_prose = "Recover the encrypted Caldari courier beacon from the derelict cruiser wreck before Syndicate salvagers arrive.";
    std::sync::Arc::make_mut(&mut ctx.sde).missions.insert(
        custom_mid,
        eve_sde::MissionTemplate {
            mission_id: custom_mid,
            title: "Recovered Beacon".into(),
            is_courier: false,
            lp_alpha: 100,
            lp_omega: 150,
            has_standing_rewards: true,
            content_template: Some(custom_prose.into()),
            dungeon_id: None,
        },
    );

    let ag = find_standard_agent(&ctx, 1);
    let sys_id = ag.solar_system_id.unwrap();
    let origin_sid = ag.station_id.unwrap();
    let courier_details = resolve_courier_mission_details(&ctx, &courier_tmpl, &ag)
        .expect("courier details");
    let mining_details = resolve_mining_mission_details(&ctx, &mining_tmpl);
    let trade_details = resolve_trade_mission_details(&ctx, &trade_tmpl);
    let combat_enc = resolve_security_mission_encounter(&ctx, &combat_tmpl, &ag, sys_id);

    let mut sess = char_session(char_id, Some(sys_id), Some(origin_sid));
    let now = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        for (mid, req_tid, req_qty, dest_sid) in [
            (combat_tmpl.mission_id, None, 0, None),
            (
                courier_tmpl.mission_id,
                Some(courier_details.cargo_type_id),
                courier_details.cargo_quantity,
                Some(courier_details.destination_station_id),
            ),
            (
                mining_tmpl.mission_id,
                Some(mining_details.ore_type_id),
                mining_details.required_units,
                None,
            ),
            (
                trade_tmpl.mission_id,
                Some(trade_details.trade_type_id),
                trade_details.trade_quantity,
                None,
            ),
            (custom_mid, None, 0, None),
        ] {
            mission_fixture::insert(
                snap,
                make_timed_mission(mid, char_id, ag.agent_id, sys_id, "Offered", None, now + 86_400, None)
                    .required_delivery_type_id(req_tid)
                    .required_delivery_qty(req_qty)
                    .origin_station_id(Some(origin_sid))
                    .destination_station_id(dest_sid),
            );
        }
    });

    let combat_rep = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionBriefingInfo",
        &[PyRep::Integer(ag.agent_id), PyRep::Integer(combat_tmpl.mission_id as i64)],
        &kw,
    )
    .await
    .expect("combat briefing");
    let combat_str = combat_rep.dict_get("Mission Briefing ID").and_then(|v| v.as_str()).unwrap();
    assert!(!combat_str.contains("Execute objectives in system"));
    assert!(combat_str.contains(&combat_enc.dungeon_name));
    assert!(combat_str.contains(&combat_tmpl.title));

    let courier_rep = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionBriefingInfo",
        &[PyRep::Integer(ag.agent_id), PyRep::Integer(courier_tmpl.mission_id as i64)],
        &kw,
    )
    .await
    .expect("courier briefing");
    let courier_str = courier_rep.dict_get("Mission Briefing ID").and_then(|v| v.as_str()).unwrap();
    assert!(!courier_str.contains("Execute objectives in system"));
    assert!(courier_str.contains(&courier_tmpl.title));
    if let Some(cargo_name) = ctx.sde.types.get(&courier_details.cargo_type_id).map(|t| t.name.as_str()) {
        assert!(courier_str.contains(cargo_name), "courier briefing must name cargo {cargo_name}: {courier_str}");
    }
    if let Some(dest_name) = ctx.sde.stations.get(&courier_details.destination_station_id).map(|s| s.name.as_str()) {
        assert!(courier_str.contains(dest_name), "courier briefing must name dest {dest_name}: {courier_str}");
    }

    let mining_rep = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionBriefingInfo",
        &[PyRep::Integer(ag.agent_id), PyRep::Integer(mining_tmpl.mission_id as i64)],
        &kw,
    )
    .await
    .expect("mining briefing");
    let mining_str = mining_rep.dict_get("Mission Briefing ID").and_then(|v| v.as_str()).unwrap();
    assert!(!mining_str.contains("Execute objectives in system"));
    assert!(mining_str.contains(&mining_tmpl.title));
    assert!(mining_str.contains(&mining_details.required_units.to_string()));

    let trade_rep = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionBriefingInfo",
        &[PyRep::Integer(ag.agent_id), PyRep::Integer(trade_tmpl.mission_id as i64)],
        &kw,
    )
    .await
    .expect("trade briefing");
    let trade_str = trade_rep.dict_get("Mission Briefing ID").and_then(|v| v.as_str()).unwrap();
    assert!(!trade_str.contains("Execute objectives in system"));
    assert!(trade_str.contains(&trade_tmpl.title));

    let custom_rep = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionBriefingInfo",
        &[PyRep::Integer(ag.agent_id), PyRep::Integer(custom_mid as i64)],
        &kw,
    )
    .await
    .expect("custom prose briefing");
    let custom_str = custom_rep.dict_get("Mission Briefing ID").and_then(|v| v.as_str()).unwrap();
    assert!(custom_str.contains(custom_prose), "custom prose must be returned: {custom_str}");

    // Distinct missions produce distinct briefings.
    assert_ne!(combat_str, courier_str);
    assert_ne!(courier_str, mining_str);
    assert_ne!(mining_str, trade_str);

    // Re-opening an existing Offered mission via DoAction(2) also uses the rich briefing builder.
    ctx.db.with_mut_snapshot(|snap| {
        for m in mission_fixture::list_for_character(snap, char_id) {
            if m.mission_id != combat_tmpl.mission_id {
                mission_fixture::remove(snap, char_id, m.mission_id);
            }
        }
    });
    let reoffer = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(2), PyRep::Integer(ag.agent_id)],
        &kw,
    )
    .await
    .expect("re-offer via DoAction(2)");
    let reoffer_briefing = agent_action_info(&reoffer).dict_get("briefing").and_then(|v| v.as_str()).unwrap();
    assert_eq!(reoffer_briefing, combat_str);
    assert!(!reoffer_briefing.contains("assignment:"));

    // Negative path: unseeded mission/agent ID returns Ok(PyRep::None) on GetMissionBriefingInfo
    // and fails cleanly with MissionNotActive on GetMissionJournalInfo once cleared.
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
    });
    let missing_brief = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionBriefingInfo",
        &[PyRep::Integer(999_888_777)],
        &kw,
    )
    .await
    .expect("unknown mission briefing returns None");
    assert_eq!(missing_brief, PyRep::None);
    let missing_err = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionJournalInfo",
        &[PyRep::Integer(999_888_777)],
        &kw,
    )
    .await
    .expect_err("unknown mission journal must fail");
    assert_eq!(missing_err.code, "MissionNotActive");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn briefing_distinguishes_data_center_cosmos_heraldry_div23_mining_and_initial_offer() {
    let mut ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let kw = HashMap::new();
    let now = ctx.now_unix();

    let combat_tmpl = ctx
        .sde
        .missions
        .values()
        .filter(|m| {
            let ct = m.content_template.as_deref().unwrap_or_default();
            !m.is_courier && ct.contains("BasicKill") && !ct.contains("EpicArc")
        })
        .min_by_key(|m| m.mission_id)
        .cloned()
        .expect("combat mission in SDE");

    // 1. Data Center (agent_type_id == 5): initial DoAction(2) offer and GetMissionBriefingInfo
    // both emit Data Center Pirate Tag turn-in copy, even on a BasicKill template.
    let dc_ag = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.agent_type_id == 5 && a.level == 1 && a.solar_system_id.is_some() && a.station_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
        .expect("L1 Data Center agent in SDE");
    let dc_sys = dc_ag.solar_system_id.unwrap();
    let dc_st = dc_ag.station_id.unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = dc_sys;
            ch.station_id = Some(dc_st);
            ch.standings.insert(dc_ag.agent_id, 10.0);
            ch.standings.insert(dc_ag.corporation_id, 10.0);
        }
    });
    let mut dc_sess = char_session(char_id, Some(dc_sys), Some(dc_st));
    let dc_offer = call_agent_mgr(
        &ctx,
        &mut dc_sess,
        "DoAction",
        &[PyRep::Integer(2), PyRep::Integer(dc_ag.agent_id)],
        &kw,
    )
    .await
    .expect("Data Center DoAction(2)");
    let dc_offer_info = agent_action_info(&dc_offer);
    let dc_mid = dc_offer_info.dict_get("missionID").and_then(|v| v.as_i64()).unwrap() as u32;
    let dc_offer_brief = dc_offer_info.dict_get("briefing").and_then(|v| v.as_str()).unwrap().to_string();
    let dc_tag_name = ctx.sde.types.get(&17202).map_or("Pirate Tag", |t| t.name.as_str());
    assert!(dc_offer_brief.contains("Data Center commission"), "unexpected Data Center briefing: {dc_offer_brief}");
    assert!(dc_offer_brief.contains(dc_tag_name), "expected {dc_tag_name} in {dc_offer_brief}");
    assert!(!dc_offer_brief.contains("Data Center Agent "));
    let dc_info = call_agent_mgr(
        &ctx,
        &mut dc_sess,
        "GetMissionBriefingInfo",
        &[PyRep::Integer(dc_ag.agent_id), PyRep::Integer(dc_mid as i64)],
        &kw,
    )
    .await
    .expect("Data Center GetMissionBriefingInfo");
    assert_eq!(dc_info.dict_get("Mission Briefing ID").and_then(|v| v.as_str()), Some(dc_offer_brief.as_str()));

    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::insert(
            snap,
            make_timed_mission(combat_tmpl.mission_id, char_id, dc_ag.agent_id, dc_sys, "Offered", None, now + 86_400, None)
                .required_delivery_type_id(Some(17202))
                .required_delivery_qty(1)
                .origin_station_id(Some(dc_st)),
        );
    });
    let dc_kill_info = call_agent_mgr(
        &ctx,
        &mut dc_sess,
        "GetMissionBriefingInfo",
        &[PyRep::Integer(dc_ag.agent_id), PyRep::Integer(combat_tmpl.mission_id as i64)],
        &kw,
    )
    .await
    .expect("Data Center BasicKill template briefing");
    let dc_kill_str = dc_kill_info.dict_get("Mission Briefing ID").and_then(|v| v.as_str()).unwrap();
    assert!(dc_kill_str.contains("Data Center commission"), "Data Center must not fall back to combat: {dc_kill_str}");
    assert!(dc_kill_str.contains(dc_tag_name), "expected {dc_tag_name} in {dc_kill_str}");

    // 2. COSMOS (agent_type_id == 8): must NOT hit Data Center branch; flows into security combat briefing.
    let cosmos_ag = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.agent_type_id == 8 && a.solar_system_id.is_some() && a.station_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
        .expect("COSMOS agent in SDE");
    let cosmos_sys = cosmos_ag.solar_system_id.unwrap();
    let cosmos_st = cosmos_ag.station_id.unwrap();
    let cosmos_enc = resolve_security_mission_encounter(&ctx, &combat_tmpl, &cosmos_ag, cosmos_sys);
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = cosmos_sys;
            ch.station_id = Some(cosmos_st);
        }
        mission_fixture::insert(
            snap,
            make_timed_mission(combat_tmpl.mission_id, char_id, cosmos_ag.agent_id, cosmos_sys, "Offered", None, now + 86_400, None)
                .origin_station_id(Some(cosmos_st)),
        );
    });
    let mut cosmos_sess = char_session(char_id, Some(cosmos_sys), Some(cosmos_st));
    let cosmos_info = call_agent_mgr(
        &ctx,
        &mut cosmos_sess,
        "GetMissionBriefingInfo",
        &[PyRep::Integer(cosmos_ag.agent_id), PyRep::Integer(combat_tmpl.mission_id as i64)],
        &kw,
    )
    .await
    .expect("COSMOS GetMissionBriefingInfo");
    let cosmos_str = cosmos_info.dict_get("Mission Briefing ID").and_then(|v| v.as_str()).unwrap();
    assert!(!cosmos_str.contains("Data Center"), "COSMOS must not use Data Center copy: {cosmos_str}");
    assert!(!cosmos_str.contains(dc_tag_name));
    assert!(cosmos_str.contains(&cosmos_enc.dungeon_name));
    assert!(cosmos_str.contains(&combat_tmpl.title));

    // 3. Division 23 Mining predicate: matches non-kill templates without "Mining" in content_template,
    // while preserving combat briefing for BasicKill templates on the same division-23 agent.
    let div23_ag = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.division_id == 23 && a.solar_system_id.is_some() && a.station_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
        .expect("division 23 agent in SDE");
    let d23_sys = div23_ag.solar_system_id.unwrap();
    let d23_st = div23_ag.station_id.unwrap();
    let div23_mid = 990_205_u32;
    let div23_tmpl = eve_sde::MissionTemplate {
        mission_id: div23_mid,
        title: "Belt Survey Operation".into(),
        is_courier: false,
        lp_alpha: 100,
        lp_omega: 150,
        has_standing_rewards: true,
        content_template: Some("agent.missionTemplatizedContent_GenericExtraction".into()),
        dungeon_id: None,
    };
    let div23_details = resolve_mining_mission_details(&ctx, &div23_tmpl);
    std::sync::Arc::make_mut(&mut ctx.sde).missions.insert(div23_mid, div23_tmpl);
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = d23_sys;
            ch.station_id = Some(d23_st);
        }
        mission_fixture::insert(
            snap,
            make_timed_mission(div23_mid, char_id, div23_ag.agent_id, d23_sys, "Offered", None, now + 86_400, None)
                .required_delivery_type_id(Some(div23_details.ore_type_id))
                .required_delivery_qty(div23_details.required_units)
                .origin_station_id(Some(d23_st)),
        );

        mission_fixture::insert(
            snap,
            make_timed_mission(combat_tmpl.mission_id, char_id, div23_ag.agent_id, d23_sys, "Offered", None, now + 86_400, None)
                .origin_station_id(Some(d23_st)),
        );
    });
    let mut d23_sess = char_session(char_id, Some(d23_sys), Some(d23_st));
    let d23_mining_str = call_agent_mgr(
        &ctx,
        &mut d23_sess,
        "GetMissionBriefingInfo",
        &[PyRep::Integer(div23_ag.agent_id), PyRep::Integer(div23_mid as i64)],
        &kw,
    )
    .await
    .expect("div23 generic mining briefing")
    .dict_get("Mission Briefing ID")
    .and_then(|v| v.as_str())
    .unwrap()
    .to_string();
    assert!(d23_mining_str.contains("Mining operation"), "div23 non-kill mission must get mining briefing: {d23_mining_str}");
    assert!(d23_mining_str.contains(&div23_details.required_units.to_string()));
    let d23_kill_str = call_agent_mgr(
        &ctx,
        &mut d23_sess,
        "GetMissionBriefingInfo",
        &[PyRep::Integer(div23_ag.agent_id), PyRep::Integer(combat_tmpl.mission_id as i64)],
        &kw,
    )
    .await
    .expect("div23 BasicKill briefing")
    .dict_get("Mission Briefing ID")
    .and_then(|v| v.as_str())
    .unwrap()
    .to_string();
    assert!(!d23_kill_str.contains("Mining operation"), "div23 BasicKill must remain security combat: {d23_kill_str}");

    // 4. Heraldry (is_courier = 1 + HeraldryMission) & Courier (division_id = 22) & R&D (agent_type_id = 4):
    // initial DoAction(2) offer text matches GetMissionBriefingInfo identically.
    let her_ag = ctx
        .sde
        .agents
        .values()
        .filter(|a| (a.agent_type_id == 13 || a.division_id == 37) && a.solar_system_id.is_some() && a.station_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
        .expect("Heraldry agent in SDE");
    let her_sys = her_ag.solar_system_id.unwrap();
    let her_st = her_ag.station_id.unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = her_sys;
            ch.station_id = Some(her_st);
            ch.standings.insert(her_ag.agent_id, 10.0);
        }
    });
    let mut her_sess = char_session(char_id, Some(her_sys), Some(her_st));
    let her_offer = call_agent_mgr(
        &ctx,
        &mut her_sess,
        "DoAction",
        &[PyRep::Integer(2), PyRep::Integer(her_ag.agent_id)],
        &kw,
    )
    .await
    .expect("Heraldry DoAction(2)");
    let her_offer_info = agent_action_info(&her_offer);
    let her_mid = her_offer_info.dict_get("missionID").and_then(|v| v.as_i64()).unwrap() as u32;
    let her_brief = her_offer_info.dict_get("briefing").and_then(|v| v.as_str()).unwrap().to_string();
    assert!(her_brief.contains("Heraldry commission"), "Heraldry offer must use heraldry copy: {her_brief}");
    let her_info = call_agent_mgr(
        &ctx,
        &mut her_sess,
        "GetMissionBriefingInfo",
        &[PyRep::Integer(her_ag.agent_id), PyRep::Integer(her_mid as i64)],
        &kw,
    )
    .await
    .expect("Heraldry GetMissionBriefingInfo");
    assert_eq!(her_info.dict_get("Mission Briefing ID").and_then(|v| v.as_str()), Some(her_brief.as_str()));

    let dist_ag = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.agent_type_id == 2 && a.division_id == 22 && a.level == 1 && a.solar_system_id.is_some() && a.station_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
        .expect("L1 Distribution agent in SDE");
    let dist_sys = dist_ag.solar_system_id.unwrap();
    let dist_st = dist_ag.station_id.unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = dist_sys;
            ch.station_id = Some(dist_st);
        }
    });
    let mut dist_sess = char_session(char_id, Some(dist_sys), Some(dist_st));
    let dist_offer = call_agent_mgr(
        &ctx,
        &mut dist_sess,
        "DoAction",
        &[PyRep::Integer(2), PyRep::Integer(dist_ag.agent_id)],
        &kw,
    )
    .await
    .expect("Distribution DoAction(2)");
    let dist_offer_info = agent_action_info(&dist_offer);
    let dist_mid = dist_offer_info.dict_get("missionID").and_then(|v| v.as_i64()).unwrap() as u32;
    let dist_brief = dist_offer_info.dict_get("briefing").and_then(|v| v.as_str()).unwrap().to_string();
    assert!(dist_brief.contains("Courier contract"), "initial courier offer must use Courier contract builder: {dist_brief}");
    assert!(!dist_brief.contains("operation:"));
    let dist_info = call_agent_mgr(
        &ctx,
        &mut dist_sess,
        "GetMissionBriefingInfo",
        &[PyRep::Integer(dist_ag.agent_id), PyRep::Integer(dist_mid as i64)],
        &kw,
    )
    .await
    .expect("Distribution GetMissionBriefingInfo");
    assert_eq!(dist_info.dict_get("Mission Briefing ID").and_then(|v| v.as_str()), Some(dist_brief.as_str()));

    let rnd_ag = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.agent_type_id == 4 && a.level == 1 && a.solar_system_id.is_some() && a.station_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
        .expect("L1 R&D agent in SDE");
    let rnd_sys = rnd_ag.solar_system_id.unwrap();
    let rnd_st = rnd_ag.station_id.unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = rnd_sys;
            ch.station_id = Some(rnd_st);
            ch.standings.insert(rnd_ag.agent_id, 10.0);
        }
        save_rnd_research_entries(
            snap,
            char_id,
            &[RndResearchEntry {
                agent_id: rnd_ag.agent_id,
                research_type_id: 11442,
                points_per_day: 50.0,
                started_unix: now.saturating_sub(86_400),
                initial_points: 100.0,
            }],
        );
    });
    let mut rnd_sess = char_session(char_id, Some(rnd_sys), Some(rnd_st));
    let rnd_offer = call_agent_mgr(
        &ctx,
        &mut rnd_sess,
        "DoAction",
        &[PyRep::Integer(2), PyRep::Integer(rnd_ag.agent_id)],
        &kw,
    )
    .await
    .expect("R&D DoAction(2)");
    let rnd_offer_info = agent_action_info(&rnd_offer);
    let rnd_mid = rnd_offer_info.dict_get("missionID").and_then(|v| v.as_i64()).unwrap() as u32;
    let rnd_brief = rnd_offer_info.dict_get("briefing").and_then(|v| v.as_str()).unwrap().to_string();
    assert!(rnd_brief.contains("Research assignment"), "initial R&D offer must use Research assignment builder: {rnd_brief}");
    assert!(!rnd_brief.contains("R&D Agent "));
    let rnd_info = call_agent_mgr(
        &ctx,
        &mut rnd_sess,
        "GetMissionBriefingInfo",
        &[PyRep::Integer(rnd_ag.agent_id), PyRep::Integer(rnd_mid as i64)],
        &kw,
    )
    .await
    .expect("R&D GetMissionBriefingInfo");
    assert_eq!(rnd_info.dict_get("Mission Briefing ID").and_then(|v| v.as_str()), Some(rnd_brief.as_str()));
}

// Regression coverage for #1367 (V24 dungeon bookmark locations and Telecom dialogue).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v24_dungeon_bookmark_locations_and_telecom_dialogue_are_warpable_and_human_readable() {
    let mut ctx = test_ctx();
    ctx.set_clock(std::sync::Arc::new(
        eve_db::clock::VirtualServerClock::with_fixed_base(1_800_000_000),
    ));
    let char_id = 90_000_001_i64;
    let ag = find_standard_agent(&ctx, 1);
    let sys_id = ag.solar_system_id.unwrap();
    let st_id = ag.station_id.unwrap();
    let now = ctx.now_unix();
    ctx.db
        .acquire_online_lock(1, 501, Some(char_id), true, now)
        .expect("online lock");

    let mid_kill = 999_875_u32;
    let mid_other = 999_876_u32;
    let mut sde = (*ctx.sde).clone();
    let dun_id = sde.dungeons.keys().copied().min();
    sde.missions.insert(
        mid_kill,
        eve_sde::MissionTemplate {
            mission_id: mid_kill,
            title: "The Guristas Spies".into(),
            is_courier: false,
            lp_alpha: 100,
            lp_omega: 100,
            has_standing_rewards: true,
            content_template: Some("agent.missionTemplatizedContent_BasicKillMission".into()),
            dungeon_id: dun_id,
        },
    );
    sde.missions.insert(
        mid_other,
        eve_sde::MissionTemplate {
            mission_id: mid_other,
            title: "Other Patrol".into(),
            is_courier: false,
            lp_alpha: 100,
            lp_omega: 100,
            has_standing_rewards: true,
            content_template: Some("agent.missionTemplatizedContent_BasicKillMission".into()),
            dungeon_id: dun_id,
        },
    );
    ctx.sde = std::sync::Arc::new(sde);

    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
            ch.station_id = Some(st_id);
            ch.standings.insert(ag.agent_id, 10.0);
        }
        mission_fixture::insert(
            snap,
            make_timed_mission(mid_kill, char_id, ag.agent_id, sys_id, "Offered", None, now + 3_600, None)
                .offered_at_unix(now.saturating_sub(60))
                .origin_station_id(Some(st_id)),
        );

        let other_bm_id = 888_999_002_i64;
        snap.bookmarks.insert(
            other_bm_id,
            BookmarkRecord {
                bookmark_id: other_bm_id,
                owner_id: char_id,
                solar_system_id: sys_id,
                label: "Other Pocket".into(),
                x: 9_000.0,
                y: 8_000.0,
                z: 7_000.0,
                item_id: None,
                memo: "Mission Pocket Destination".into(),
                folder_id: None,
                is_shared: false,
            },
        );
        mission_fixture::insert(
            snap,
            make_timed_mission(mid_other, char_id, ag.agent_id, sys_id, "Accepted", Some(other_bm_id), now + 3_600, Some(now + 7_200)),
        );
    });

    let mut sess = char_session(char_id, Some(sys_id), Some(st_id));
    let kw = HashMap::new();
    let _ = ctx.drain_notifications_for_char(char_id);

    call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(3), PyRep::Integer(ag.agent_id), PyRep::Integer(mid_kill as i64)],
        &kw,
    )
    .await
    .expect("DoAction(3) accept must succeed");

    let accept_notifs = ctx.drain_notifications_for_char(char_id);
    let accept_dialogue = accept_notifs
        .iter()
        .find(|n| n.event == "OnIncomingAgentMessage")
        .expect("accept must emit OnIncomingAgentMessage for Telecom");
    let accept_args_dbg = format!("{:?}", accept_dialogue.args);
    assert!(
        accept_args_dbg.contains("UI/Agents/Dialogue/StandardMissionAccepted"),
        "accept dialogue must use StandardMissionAccepted label: {accept_args_dbg}"
    );
    assert!(
        accept_args_dbg.contains("The Guristas Spies")
            && !accept_args_dbg.contains("agent.missionTemplatizedContent_"),
        "accept dialogue must include readable mission title instead of raw content_template key: {accept_args_dbg}"
    );
    let accept_tx = accept_notifs
        .iter()
        .find(|n| n.event == "OnIncomingTransmission")
        .expect("accept must emit OnIncomingTransmission for Telecom");
    let accept_tx_dbg = format!("{:?}", accept_tx.args);
    let accept_tx_text = accept_tx
        .args
        .first()
        .and_then(|kv| kv.dict_get("text"))
        .and_then(PyRep::as_str)
        .unwrap_or("");
    assert!(
        accept_tx_text.contains("The Guristas Spies")
            && accept_tx_text.contains("report back")
            && !accept_tx_text.contains("agent.missionTemplatizedContent_"),
        "accept transmission text must emit human-readable briefing prose instead of raw content_template key: {accept_tx_dbg}"
    );

    let (bm_id, bx, by, bz) = ctx.db.with_snapshot(|snap| {
        let m = mission_fixture::get(snap, char_id, mid_kill)
            .expect("accepted mission record");
        let bmid = m.bookmark_id.expect("accept must create pocket bookmark");
        let bm = snap.bookmarks.get(&bmid).expect("pocket bookmark stored");
        (bmid, bm.x, bm.y, bm.z)
    });

    // GetMyJournalDetails emits creatorID/created/expiry/deadspace/note and never leaks mid_other's bookmark.
    let journal = call_agent_mgr(&ctx, &mut sess, "GetMyJournalDetails", &[], &kw)
        .await
        .expect("GetMyJournalDetails");
    let PyRep::Tuple(j_parts) = journal else {
        panic!("expected tuple from GetMyJournalDetails");
    };
    let PyRep::List(ref j_missions) = j_parts[0] else {
        panic!("expected missions list");
    };
    let PyRep::Tuple(kill_row) = j_missions
        .iter()
        .find(|r| {
            matches!(r, PyRep::Tuple(cols) if cols.get(9) == Some(&PyRep::Integer(mid_kill as i64)))
        })
        .expect("mid_kill present in journal")
    else {
        panic!("expected 10-tuple kill row");
    };
    let PyRep::List(bms) = &kill_row[6] else {
        panic!("expected bookmarks list");
    };
    assert_eq!(bms.len(), 1, "must include only mid_kill's pocket bookmark");
    assert_eq!(bms[0].dict_get("bookmarkID"), Some(&PyRep::Integer(bm_id)));
    assert_eq!(bms[0].dict_get("creatorID"), Some(&PyRep::None));
    assert_eq!(bms[0].dict_get("expiry"), Some(&PyRep::None));
    assert_eq!(bms[0].dict_get("deadspace"), Some(&PyRep::Integer(1)));
    assert_eq!(bms[0].dict_get("note"), Some(&PyRep::String(String::new())));
    assert_eq!(bms[0].dict_get("itemID"), Some(&PyRep::None));
    assert_eq!(bms[0].dict_get("typeID"), Some(&PyRep::Integer(5)));
    assert_eq!(bms[0].dict_get("locationID"), Some(&PyRep::Integer(sys_id as i64)));
    assert_eq!(bms[0].dict_get("locationType"), Some(&PyRep::String("dungeon".into())));
    let expected_ft = (now as i64 + 11_644_473_600) * 10_000_000;
    assert_eq!(bms[0].dict_get("created"), Some(&PyRep::Integer(expected_ft)));

    // GetMissionObjectiveInfo and GetMissionJournalInfo expose warpable dungeon location + coords.
    for method in ["GetMissionObjectiveInfo", "GetMissionJournalInfo"] {
        let info = call_agent_mgr(
            &ctx,
            &mut sess,
            method,
            &[PyRep::Integer(ag.agent_id), PyRep::Integer(mid_kill as i64)],
            &kw,
        )
        .await
        .expect(method);
        let Some(PyRep::List(locs)) = info.dict_get("locations") else {
            panic!("{method} must include locations list");
        };
        assert!(
            locs.iter()
                .any(|l| l.dict_get("locationType") == Some(&PyRep::String("agenthomebase".into()))),
            "{method} locations must keep agenthomebase"
        );
        let dun_loc = locs
            .iter()
            .find(|l| l.dict_get("locationType") == Some(&PyRep::String("dungeon".into())))
            .expect("locations must include warpable dungeon entry");
        assert_eq!(dun_loc.dict_get("locationID"), Some(&PyRep::Integer(sys_id as i64)));
        assert_eq!(dun_loc.dict_get("solarsystemID"), Some(&PyRep::Integer(sys_id as i64)));
        assert_eq!(dun_loc.dict_get("stationID"), Some(&PyRep::None));
        assert_eq!(dun_loc.dict_get("typeID"), Some(&PyRep::Integer(5)));
        assert_eq!(dun_loc.dict_get("BookmarkID"), Some(&PyRep::Integer(bm_id)));
        assert_eq!(
            dun_loc.dict_get("coords"),
            Some(&PyRep::Tuple(vec![
                PyRep::Real(bx),
                PyRep::Real(by),
                PyRep::Real(bz),
            ]))
        );

        let Some(PyRep::List(dungeons)) = info.dict_get("dungeons") else {
            panic!("{method} must include dungeons list");
        };
        if dun_id.is_some() {
            assert_eq!(dungeons.len(), 1);
            assert_eq!(dungeons[0].dict_get("locationID"), Some(&PyRep::Integer(sys_id as i64)));
            assert_eq!(dungeons[0].dict_get("stationID"), Some(&PyRep::None));
            assert_eq!(dungeons[0].dict_get("typeID"), Some(&PyRep::Integer(5)));
            let inner_loc = dungeons[0]
                .dict_get("location")
                .expect("dungeons[0].location present");
            assert_eq!(
                inner_loc.dict_get("locationType"),
                Some(&PyRep::String("dungeon".into()))
            );
            assert_eq!(
                inner_loc.dict_get("coords"),
                Some(&PyRep::Tuple(vec![
                    PyRep::Real(bx),
                    PyRep::Real(by),
                    PyRep::Real(bz),
                ]))
            );
        }
    }

    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::edit(snap, char_id, mid_kill, |m| {
            m.npcs_remaining = 0;
        });
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(6), PyRep::Integer(ag.agent_id), PyRep::Integer(mid_kill as i64)],
        &kw,
    )
    .await
    .expect("DoAction(6) complete must succeed");

    let complete_notifs = ctx.drain_notifications_for_char(char_id);
    let complete_dialogue = complete_notifs
        .iter()
        .find(|n| n.event == "OnIncomingAgentMessage")
        .expect("complete must emit OnIncomingAgentMessage for Telecom");
    let complete_args_dbg = format!("{:?}", complete_dialogue.args);
    assert!(
        complete_args_dbg.contains("UI/Agents/Dialogue/StandardMissionCompleted"),
        "complete dialogue must use StandardMissionCompleted label: {complete_args_dbg}"
    );
    assert!(
        complete_args_dbg.contains("The Guristas Spies")
            && !complete_args_dbg.contains("agent.missionTemplatizedContent_"),
        "complete dialogue must include readable mission title instead of raw content_template key: {complete_args_dbg}"
    );
    let complete_tx = complete_notifs
        .iter()
        .find(|n| n.event == "OnIncomingTransmission")
        .expect("complete must emit OnIncomingTransmission for Telecom");
    let complete_tx_dbg = format!("{:?}", complete_tx.args);
    assert!(
        complete_tx_dbg.contains("Well done!")
            && !complete_tx_dbg.contains("agent.missionTemplatizedContent_"),
        "complete transmission must emit readable completion prose instead of content_template key: {complete_tx_dbg}"
    );
}

// Regression coverage for #1368 (F-2: Data Center / R&D journal/objective suppression of dungeon warps and R&D completion).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn data_center_and_rnd_objective_and_journal_suppress_dungeons_and_auto_complete() {
    let mut ctx = test_ctx();
    ctx.set_clock(std::sync::Arc::new(
        eve_db::clock::VirtualServerClock::with_fixed_base(1_800_000_000),
    ));
    let char_id = 90_000_001_i64;
    let dc_ag = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.agent_type_id == 5 && a.solar_system_id.is_some() && a.station_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
        .expect("Data Center agent in SDE");
    let rnd_ag = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.agent_type_id == 4 && a.solar_system_id.is_some() && a.station_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
        .expect("R&D agent in SDE");

    let mid_dc = 999_901_u32;
    let mid_rnd = 999_902_u32;
    let mut sde = (*ctx.sde).clone();
    let dun_id = sde.dungeons.keys().copied().min();
    sde.missions.insert(
        mid_dc,
        eve_sde::MissionTemplate {
            mission_id: mid_dc,
            title: "Tag Turn-In".into(),
            is_courier: false,
            lp_alpha: 0,
            lp_omega: 0,
            has_standing_rewards: true,
            content_template: Some("agent.missionTemplatizedContent_BasicKillMission".into()),
            dungeon_id: dun_id,
        },
    );
    sde.missions.insert(
        mid_rnd,
        eve_sde::MissionTemplate {
            mission_id: mid_rnd,
            title: "R&D Synthesis".into(),
            is_courier: true,
            lp_alpha: 0,
            lp_omega: 0,
            has_standing_rewards: true,
            content_template: Some("agent.missionTemplatizedContent_Research".into()),
            dungeon_id: dun_id,
        },
    );
    ctx.sde = std::sync::Arc::new(sde);

    let dc_sys = dc_ag.solar_system_id.unwrap();
    let rnd_sys = rnd_ag.solar_system_id.unwrap();
    let now = ctx.now_unix();
    let bm_dc_id = 888_999_101_i64;
    let bm_rnd_id = 888_999_102_i64;
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        snap.bookmarks.insert(
            bm_dc_id,
            BookmarkRecord {
                bookmark_id: bm_dc_id,
                owner_id: char_id,
                solar_system_id: dc_sys,
                label: "DC Turn-in".into(),
                x: 100.0,
                y: 200.0,
                z: 300.0,
                item_id: None,
                memo: "Mission Pocket Destination".into(),
                folder_id: None,
                is_shared: false,
            },
        );
        snap.bookmarks.insert(
            bm_rnd_id,
            BookmarkRecord {
                bookmark_id: bm_rnd_id,
                owner_id: char_id,
                solar_system_id: rnd_sys,
                label: "R&D Turn-in".into(),
                x: 400.0,
                y: 500.0,
                z: 600.0,
                item_id: None,
                memo: "Mission Pocket Destination".into(),
                folder_id: None,
                is_shared: false,
            },
        );
        mission_fixture::insert(
            snap,
            make_timed_mission(mid_dc, char_id, dc_ag.agent_id, dc_sys, "Accepted", Some(bm_dc_id), now + 3_600, Some(now + 7_200))
                .required_delivery_type_id(Some(17202))
                .required_delivery_qty(1),
        );

        mission_fixture::insert(
            snap,
            make_timed_mission(mid_rnd, char_id, rnd_ag.agent_id, rnd_sys, "Accepted", Some(bm_rnd_id), now + 3_600, Some(now + 7_200))
                .required_delivery_type_id(Some(34))
                .required_delivery_qty(300),
        );
    });

    let mut sess = char_session(char_id, Some(dc_sys), dc_ag.station_id);
    let kw = HashMap::new();
    let journal = ctx
        .dispatch_rpc(
            &mut sess,
            "agentMgr",
            None,
            "GetMyJournalDetails",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("GetMyJournalDetails");
    let PyRep::Tuple(j_parts) = journal else {
        panic!("expected tuple from GetMyJournalDetails");
    };
    let PyRep::List(ref j_missions) = j_parts[0] else {
        panic!("expected missions list");
    };
    for mid in [mid_dc, mid_rnd] {
        let PyRep::Tuple(row) = j_missions
            .iter()
            .find(|r| {
                matches!(r, PyRep::Tuple(cols) if cols.get(9) == Some(&PyRep::Integer(mid as i64)))
            })
            .expect("mission present in journal")
        else {
            panic!("expected 10-tuple mission row");
        };
        assert_eq!(row.len(), 10);
        assert_eq!(
            row.get(2),
            Some(&PyRep::String("UI/Agents/MissionTypes/Trade".into())),
            "#1368 F-2: V24 journal slot [2] must report Trade rather than Encounter"
        );
        let PyRep::List(bms) = &row[6] else {
            panic!("expected bookmarks list");
        };
        assert_eq!(bms.len(), 1);
        assert_eq!(
            bms[0].dict_get("hint"),
            Some(&PyRep::String("UI/Agents/MissionTypes/Trade".into())),
            "Data Center / R&D journal hint must not classify as Encounter or Mining"
        );
        assert_eq!(
            bms[0].dict_get("locationType"),
            Some(&PyRep::String("objective.destination".into()))
        );
        assert_eq!(bms[0].dict_get("deadspace"), Some(&PyRep::Integer(0)));
    }

    let dc_obj = ctx
        .dispatch_rpc(
            &mut sess,
            "agentMgr",
            None,
            "GetMissionObjectiveInfo",
            &[PyRep::Integer(dc_ag.agent_id), PyRep::Integer(mid_dc as i64)],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("DC GetMissionObjectiveInfo");
    assert_eq!(dc_obj.dict_get("completionStatus"), Some(&PyRep::Integer(0)));
    assert_eq!(dc_obj.dict_get("dungeons"), Some(&PyRep::List(Vec::new())));
    let Some(PyRep::List(dc_objs)) = dc_obj.dict_get("objectives") else {
        panic!("expected DC objectives list");
    };
    assert_eq!(dc_objs.len(), 2);
    let PyRep::Tuple(dc_fetch) = &dc_objs[1] else {
        panic!("expected DC fetch tuple");
    };
    assert_eq!(dc_fetch[0], PyRep::String("fetch".into()));
    let PyRep::Tuple(dc_fetch_args) = &dc_fetch[1] else {
        panic!("expected DC fetch args");
    };
    assert_eq!(dc_fetch_args[2].dict_get("typeID"), Some(&PyRep::Integer(17202)));
    assert_eq!(dc_fetch_args[2].dict_get("quantity"), Some(&PyRep::Integer(1)));
    assert_eq!(dc_fetch_args[2].dict_get("hasCargo"), Some(&PyRep::Bool(false)));
    let dc_expected_vol = ctx.sde.types.get(&17202).map_or(1.0, |t| t.volume);
    let Some(PyRep::Real(dc_vol)) = dc_fetch_args[2].dict_get("volume") else {
        panic!("expected Real volume on DC fetch cargo dict");
    };
    assert!(
        (dc_vol - dc_expected_vol).abs() < 1e-6,
        "DC fetch volume must equal qty * type.volume ({dc_expected_vol}), got {dc_vol}"
    );
    let Some(PyRep::List(dc_locs)) = dc_obj.dict_get("locations") else {
        panic!("expected DC locations");
    };
    assert!(
        dc_locs
            .iter()
            .all(|l| l.dict_get("locationType") != Some(&PyRep::String("dungeon".into()))),
        "DC locations must not emit deadspace dungeon location"
    );

    let mut rnd_sess = char_session(char_id, Some(rnd_sys), rnd_ag.station_id);
    let rnd_obj = ctx
        .dispatch_rpc(
            &mut rnd_sess,
            "agentMgr",
            None,
            "GetMissionObjectiveInfo",
            &[PyRep::Integer(rnd_ag.agent_id), PyRep::Integer(mid_rnd as i64)],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("R&D GetMissionObjectiveInfo");
    assert_eq!(rnd_obj.dict_get("completionStatus"), Some(&PyRep::Integer(0)));
    assert_eq!(rnd_obj.dict_get("dungeons"), Some(&PyRep::List(Vec::new())));
    let Some(PyRep::List(rnd_objs)) = rnd_obj.dict_get("objectives") else {
        panic!("expected R&D objectives list");
    };
    assert_eq!(rnd_objs.len(), 2);
    let PyRep::Tuple(rnd_fetch) = &rnd_objs[1] else {
        panic!("expected R&D fetch tuple");
    };
    assert_eq!(rnd_fetch[0], PyRep::String("fetch".into()));
    let PyRep::Tuple(rnd_fetch_args) = &rnd_fetch[1] else {
        panic!("expected R&D fetch args");
    };
    assert_eq!(rnd_fetch_args[2].dict_get("typeID"), Some(&PyRep::Integer(34)));
    assert_eq!(rnd_fetch_args[2].dict_get("quantity"), Some(&PyRep::Integer(300)));
    assert_eq!(rnd_fetch_args[2].dict_get("hasCargo"), Some(&PyRep::Bool(false)));
    let trit_unit_vol = ctx.sde.types.get(&34).expect("Tritanium in SDE").volume;
    let rnd_expected_vol = 300.0 * trit_unit_vol;
    let Some(PyRep::Real(rnd_vol)) = rnd_fetch_args[2].dict_get("volume") else {
        panic!("expected Real volume on R&D fetch cargo dict");
    };
    assert!(
        (rnd_vol - rnd_expected_vol).abs() < 1e-6 && (rnd_vol - 3.0).abs() < 1e-6,
        "R&D Tritanium volume must be 300 * 0.01 = 3.0 m3, got {rnd_vol}"
    );
    let Some(PyRep::List(rnd_locs)) = rnd_obj.dict_get("locations") else {
        panic!("expected R&D locations");
    };
    assert!(
        rnd_locs
            .iter()
            .all(|l| l.dict_get("locationType") != Some(&PyRep::String("dungeon".into()))),
        "R&D locations must not emit deadspace dungeon location"
    );

    // #1367: Space encounter dungeon dispatched over machoNet:26000 preserves `stationID: None` + `typeID: 5`.
    let combat_ag = find_standard_agent(&ctx, 1);
    let combat_sys = combat_ag.solar_system_id.unwrap();
    let combat_mid = ctx
        .sde
        .missions
        .values()
        .filter(|m| {
            let ct = m.content_template.as_deref().unwrap_or_default();
            !m.is_courier
                && m.dungeon_id
                    .is_some_and(|did| ctx.sde.dungeons.contains_key(&did))
                && (ct.contains("BasicKill") || ct.contains("Kill") || ct.contains("Encounter"))
        })
        .min_by_key(|m| m.mission_id)
        .map(|m| m.mission_id)
        .expect("SDE combat mission");
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::insert(
            snap,
            make_plain_mission(combat_mid, char_id, combat_ag.agent_id, combat_sys, "Accepted", None),
        );
    });
    let mut combat_sess = char_session(char_id, Some(combat_sys), combat_ag.station_id);
    let combat_wire = ctx
        .dispatch_rpc(
            &mut combat_sess,
            "agentMgr",
            None,
            "GetMissionObjectiveInfo",
            &[PyRep::Integer(combat_ag.agent_id), PyRep::Integer(combat_mid as i64)],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("#1367 combat GetMissionObjectiveInfo");
    let Some(PyRep::List(combat_duns)) = combat_wire.dict_get("dungeons") else {
        panic!("expected combat dungeons list");
    };
    assert_eq!(combat_duns.len(), 1);
    assert_eq!(
        combat_duns[0].dict_get("stationID"),
        Some(&PyRep::None),
        "#1367: deadspace dungeon must preserve stationID == None over MachoNet"
    );
    assert_eq!(combat_duns[0].dict_get("typeID"), Some(&PyRep::Integer(5)));
    assert_eq!(
        combat_duns[0].dict_get("locationID"),
        Some(&PyRep::Integer(i64::from(combat_sys)))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetch_objective_has_cargo_eligibility_and_volume_parity() {
    let mut ctx = test_ctx();
    ctx.set_clock(std::sync::Arc::new(
        eve_db::clock::VirtualServerClock::with_fixed_base(1_800_000_000),
    ));
    let char_id = 90_000_001_i64;
    let rnd_ag = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.agent_type_id == 4 && a.solar_system_id.is_some() && a.station_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
        .expect("R&D agent in SDE");
    let mine_ag = find_standard_agent(&ctx, 1);
    let rnd_sys = rnd_ag.solar_system_id.unwrap();
    let rnd_st = rnd_ag.station_id.unwrap();
    let mine_sys = mine_ag.solar_system_id.unwrap();
    let mine_st = mine_ag.station_id.unwrap();

    let mid_rnd = 999_911_u32;
    let mid_mine = 999_912_u32;
    let mut sde = (*ctx.sde).clone();
    sde.missions.insert(
        mid_rnd,
        eve_sde::MissionTemplate {
            mission_id: mid_rnd,
            title: "R&D Tritanium Delivery".into(),
            is_courier: false,
            lp_alpha: 0,
            lp_omega: 0,
            has_standing_rewards: true,
            content_template: Some("agent.missionTemplatizedContent_Research".into()),
            dungeon_id: None,
        },
    );
    sde.missions.insert(
        mid_mine,
        eve_sde::MissionTemplate {
            mission_id: mid_mine,
            title: "Mine Veldspar".into(),
            is_courier: false,
            lp_alpha: 0,
            lp_omega: 0,
            has_standing_rewards: true,
            content_template: Some("agent.missionTemplatizedContent_BasicMiningMission".into()),
            dungeon_id: None,
        },
    );
    ctx.sde = std::sync::Arc::new(sde);

    let now = ctx.now_unix();
    let ship_id = ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        let ship_id = snap
            .characters
            .get(&char_id)
            .map(|c| c.active_ship_id)
            .filter(|&id| id > 0)
            .unwrap_or(100_000_001);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = ship_id;
            ch.station_id = Some(rnd_st);
        }
        mission_fixture::insert_with_sde(
            snap,
            &ctx.sde,
            make_timed_mission(mid_rnd, char_id, rnd_ag.agent_id, rnd_sys, "Accepted", None, now + 3_600, Some(now + 7_200))
                .origin_station_id(Some(rnd_st))
                .required_delivery_type_id(Some(34))
                .required_delivery_qty(300),
        );

        mission_fixture::insert_with_sde(
            snap,
            &ctx.sde,
            make_timed_mission(mid_mine, char_id, mine_ag.agent_id, mine_sys, "Accepted", None, now + 3_600, Some(now + 7_200))
                .origin_station_id(Some(mine_st))
                .required_delivery_type_id(Some(1230))
                .required_delivery_qty(500),
        );
        ship_id
    });

    let mut sess = char_session(char_id, Some(rnd_sys), Some(rnd_st));
    sess.ship_id = Some(ship_id);
    let kw = HashMap::new();
    let fetch_cargo_dict = |obj: &PyRep| -> PyRep {
        let Some(PyRep::List(objs)) = obj.dict_get("objectives") else {
            panic!("expected objectives list");
        };
        let PyRep::Tuple(entry) = &objs[1] else {
            panic!("expected fetch tuple");
        };
        assert_eq!(entry[0], PyRep::String("fetch".into()));
        let PyRep::Tuple(args) = &entry[1] else {
            panic!("expected fetch args");
        };
        args[2].clone()
    };

    // 1. Accepted with 0 items -> hasCargo == false, volume == 300 * 0.01 = 3.0
    let empty_obj = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(rnd_ag.agent_id), PyRep::Integer(mid_rnd as i64)],
        &kw,
    )
    .await
    .expect("R&D GetMissionObjectiveInfo empty");
    let empty_dict = fetch_cargo_dict(&empty_obj);
    assert_eq!(empty_dict.dict_get("hasCargo"), Some(&PyRep::Bool(false)));
    let Some(PyRep::Real(empty_vol)) = empty_dict.dict_get("volume") else {
        panic!("expected Real volume");
    };
    assert!((empty_vol - 3.0).abs() < 1e-6, "expected 3.0 m3, got {empty_vol}");

    // 2. Contract-locked, fitted, courier-tagged, and wrong-station stacks must all keep hasCargo == false
    let (id_locked, id_fitted, id_courier, id_wrong_st) = (990_001, 990_002, 990_003, 990_004);
    ctx.db.with_mut_snapshot(|snap| {
        for (iid, loc, flag) in [
            (id_locked, rnd_st, InventoryFlag::Hangar),
            (id_fitted, ship_id, InventoryFlag::HiSlot0),
            (id_courier, rnd_st, InventoryFlag::Hangar),
            (id_wrong_st, rnd_st + 1, InventoryFlag::Hangar),
        ] {
            snap.items.insert(
                iid,
                InventoryItemRecord {
                    item_id: iid,
                    type_id: 34,
                    owner_id: char_id,
                    location_id: loc,
                    flag,
                    quantity: 300,
                    singleton: false,
                    ..Default::default()
                },
            );
        }
        snap.contracts.insert(
            990_901,
            eve_db::ContractRecord {
                contract_id: 990_901,
                status: "Outstanding".into(),
                item_ids: vec![id_locked],
                ..Default::default()
            },
        );
        snap.item_custom_names
            .insert(id_courier, format!("courier_cargo:{char_id}:777"));
    });
    let ineligible_obj = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(rnd_ag.agent_id), PyRep::Integer(mid_rnd as i64)],
        &kw,
    )
    .await
    .expect("R&D GetMissionObjectiveInfo ineligible");
    assert_eq!(
        fetch_cargo_dict(&ineligible_obj).dict_get("hasCargo"),
        Some(&PyRep::Bool(false)),
        "contract-locked, fitted, courier-tagged, and wrong-station items must not set hasCargo"
    );

    // 3. 299 eligible units (< 300) still false; adding 1 more eligible unit in ship Cargo flips true
    let (id_hangar, id_cargo) = (990_005, 990_006);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            id_hangar,
            InventoryItemRecord {
                item_id: id_hangar,
                type_id: 34,
                owner_id: char_id,
                location_id: rnd_st,
                flag: InventoryFlag::Hangar,
                quantity: 299,
                singleton: false,
                ..Default::default()
            },
        );
    });
    let partial_obj = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(rnd_ag.agent_id), PyRep::Integer(mid_rnd as i64)],
        &kw,
    )
    .await
    .expect("R&D GetMissionObjectiveInfo partial");
    assert_eq!(
        fetch_cargo_dict(&partial_obj).dict_get("hasCargo"),
        Some(&PyRep::Bool(false))
    );

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            id_cargo,
            InventoryItemRecord {
                item_id: id_cargo,
                type_id: 34,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 1,
                singleton: false,
                ..Default::default()
            },
        );
    });
    let ready_obj = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(rnd_ag.agent_id), PyRep::Integer(mid_rnd as i64)],
        &kw,
    )
    .await
    .expect("R&D GetMissionObjectiveInfo ready");
    assert_eq!(
        fetch_cargo_dict(&ready_obj).dict_get("hasCargo"),
        Some(&PyRep::Bool(true))
    );

    // 4. Turn-in succeeds using the exact same eligible items, leaving locked/fitted/courier/wrong-st intact;
    // Completed mission still reports hasCargo == true via completion_status > 0
    let done = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[
            PyRep::Integer(6),
            PyRep::Integer(rnd_ag.agent_id),
            PyRep::Integer(mid_rnd as i64),
        ],
        &kw,
    )
    .await
    .expect("R&D DoAction(6) complete");
    assert_eq!(agent_action_info(&done).dict_get("state"), Some(&PyRep::String("Completed".into())));
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&id_hangar));
        assert!(!snap.items.contains_key(&id_cargo));
        for iid in [id_locked, id_fitted, id_courier, id_wrong_st] {
            assert_eq!(snap.items.get(&iid).map(|i| i.quantity), Some(300));
        }
    });
    let completed_obj = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(rnd_ag.agent_id), PyRep::Integer(mid_rnd as i64)],
        &kw,
    )
    .await
    .expect("R&D GetMissionObjectiveInfo completed");
    assert_eq!(
        fetch_cargo_dict(&completed_obj).dict_get("hasCargo"),
        Some(&PyRep::Bool(true))
    );

    // 5. Mining fetch checks SpecializedOreHold eligibility and Veldspar volume (500 * 0.1 = 50.0 m3)
    let mut sess_mine = char_session(char_id, Some(mine_sys), Some(mine_st));
    sess_mine.ship_id = Some(ship_id);
    let mine_empty = call_agent_mgr(
        &ctx,
        &mut sess_mine,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(mine_ag.agent_id), PyRep::Integer(mid_mine as i64)],
        &kw,
    )
    .await
    .expect("Mining GetMissionObjectiveInfo empty");
    let mine_empty_dict = fetch_cargo_dict(&mine_empty);
    assert_eq!(mine_empty_dict.dict_get("hasCargo"), Some(&PyRep::Bool(false)));
    let Some(PyRep::Real(mine_vol)) = mine_empty_dict.dict_get("volume") else {
        panic!("expected Real volume on mining objective");
    };
    let veldspar_unit_vol = ctx.sde.types.get(&1230).expect("Veldspar in SDE").volume;
    assert!(
        (mine_vol - 500.0 * veldspar_unit_vol).abs() < 1e-6 && (mine_vol - 50.0).abs() < 1e-6,
        "Mining Veldspar volume must be 500 * 0.1 = 50.0 m3, got {mine_vol}"
    );

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            990_007,
            InventoryItemRecord {
                item_id: 990_007,
                type_id: 1230,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::SpecializedOreHold,
                quantity: 500,
                singleton: false,
                ..Default::default()
            },
        );
    });
    let mine_ready = call_agent_mgr(
        &ctx,
        &mut sess_mine,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(mine_ag.agent_id), PyRep::Integer(mid_mine as i64)],
        &kw,
    )
    .await
    .expect("Mining GetMissionObjectiveInfo ore hold ready");
    assert_eq!(
        fetch_cargo_dict(&mine_ready).dict_get("hasCargo"),
        Some(&PyRep::Bool(true))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn do_action_expiry_cleans_bookmarks_and_rnd_courier_uses_archetype() {
    let mut ctx = test_ctx();
    ctx.set_clock(std::sync::Arc::new(
        eve_db::clock::VirtualServerClock::with_fixed_base(1_800_000_000),
    ));
    let char_id = 90_000_001_i64;
    let std_ag = find_standard_agent(&ctx, 1);
    let std_sys = std_ag.solar_system_id.unwrap();
    let std_st = std_ag.station_id.unwrap();
    let rnd_ag = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.agent_type_id == 4 && a.solar_system_id.is_some() && a.station_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
        .expect("R&D agent in SDE");
    let rnd_sys = rnd_ag.solar_system_id.unwrap();
    let rnd_st = rnd_ag.station_id.unwrap();
    let dest_st = ctx
        .sde
        .stations
        .keys()
        .copied()
        .filter(|&s| s != rnd_st)
        .min()
        .unwrap_or(rnd_st);
    let dest_sys = ctx
        .sde
        .stations
        .get(&dest_st)
        .map_or(rnd_sys, |s| s.solar_system_id);

    let (mid_offer, mid_accept, mid_rnd_courier) = (999_921_u32, 999_922_u32, 999_923_u32);
    let mut sde = (*ctx.sde).clone();
    for (mid, title, is_courier, ct) in [
        (mid_offer, "Expiring Offer", false, "agent.missionTemplatizedContent_BasicKillMission"),
        (mid_accept, "Expiring Accept", false, "agent.missionTemplatizedContent_BasicKillMission"),
        (mid_rnd_courier, "R&D Courier", true, "agent.missionTemplatizedContent_BasicCourierMission"),
    ] {
        sde.missions.insert(
            mid,
            eve_sde::MissionTemplate {
                mission_id: mid,
                title: title.into(),
                is_courier,
                lp_alpha: 0,
                lp_omega: 0,
                has_standing_rewards: true,
                content_template: Some(ct.into()),
                dungeon_id: None,
            },
        );
    }
    ctx.sde = std::sync::Arc::new(sde);

    let now = ctx.now_unix();
    let (bm_offer, bm_accept) = (888_999_201_i64, 888_999_202_i64);
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        for (bmid, label) in [(bm_offer, "Offer BM"), (bm_accept, "Accept BM")] {
            snap.bookmarks.insert(
                bmid,
                BookmarkRecord {
                    bookmark_id: bmid,
                    owner_id: char_id,
                    solar_system_id: std_sys,
                    label: label.into(),
                    x: 10.0,
                    y: 20.0,
                    z: 30.0,
                    item_id: None,
                    memo: "Mission Pocket Destination".into(),
                    folder_id: None,
                    is_shared: false,
                },
            );
        }
        mission_fixture::insert(
            snap,
            make_timed_mission(mid_offer, char_id, std_ag.agent_id, std_sys, "Offered", Some(bm_offer), now.saturating_sub(10), None),
        );

        mission_fixture::insert(
            snap,
            make_timed_mission(mid_accept, char_id, std_ag.agent_id, std_sys, "Accepted", Some(bm_accept), now + 1000, Some(now.saturating_sub(5))),
        );

        mission_fixture::insert(
            snap,
            make_timed_mission(mid_rnd_courier, char_id, rnd_ag.agent_id, rnd_sys, "Accepted", None, now + 3_600, Some(now + 7_200))
                .origin_station_id(Some(rnd_st))
                .destination_station_id(Some(dest_st)),
        );
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(dest_st);
        }
    });

    let mut sess_std = char_session(char_id, Some(std_sys), Some(std_st));
    let kw = HashMap::new();

    // P2-1: DoAction Offer expiry clears stale bookmark_id and removes bookmark
    let offer_err = call_agent_mgr(
        &ctx,
        &mut sess_std,
        "DoAction",
        &[
            PyRep::Integer(3),
            PyRep::Integer(std_ag.agent_id),
            PyRep::Integer(mid_offer as i64),
        ],
        &kw,
    )
    .await
    .unwrap_err();
    assert_eq!(offer_err.code, "MissionOfferExpired");

    // P2-1: DoAction Accept expiry clears stale bookmark_id and removes bookmark
    let accept_err = call_agent_mgr(
        &ctx,
        &mut sess_std,
        "DoAction",
        &[
            PyRep::Integer(6),
            PyRep::Integer(std_ag.agent_id),
            PyRep::Integer(mid_accept as i64),
        ],
        &kw,
    )
    .await
    .unwrap_err();
    assert_eq!(accept_err.code, "MissionExpired");

    ctx.db.with_snapshot(|snap| {
        assert!(mission_fixture::get(snap, char_id, mid_offer).is_none());
        assert_eq!(
            mission_fixture::latest_history(snap, char_id, mid_offer).as_deref(),
            Some("Expired")
        );
        assert!(!snap.bookmarks.contains_key(&bm_offer));

        assert!(mission_fixture::get(snap, char_id, mid_accept).is_none());
        assert_eq!(
            mission_fixture::latest_history(snap, char_id, mid_accept).as_deref(),
            Some("Failed")
        );
        assert!(!snap.bookmarks.contains_key(&bm_accept));
    });

    // P2-2: R&D agent courier mission uses arch.is_rnd_turnin == false (does not force Tritanium turn-in)
    let mut sess_rnd = char_session(char_id, Some(dest_sys), Some(dest_st));
    let rnd_courier_obj = call_agent_mgr(
        &ctx,
        &mut sess_rnd,
        "GetMissionObjectiveInfo",
        &[
            PyRep::Integer(rnd_ag.agent_id),
            PyRep::Integer(mid_rnd_courier as i64),
        ],
        &kw,
    )
    .await
    .expect("R&D courier GetMissionObjectiveInfo");
    let Some(PyRep::List(objs)) = rnd_courier_obj.dict_get("objectives") else {
        panic!("expected objectives");
    };
    let PyRep::Tuple(second_obj) = &objs[1] else {
        panic!("expected second objective tuple");
    };
    assert_eq!(second_obj[0], PyRep::String("transport".into()));

    let done = call_agent_mgr(
        &ctx,
        &mut sess_rnd,
        "DoAction",
        &[
            PyRep::Integer(6),
            PyRep::Integer(rnd_ag.agent_id),
            PyRep::Integer(mid_rnd_courier as i64),
        ],
        &kw,
    )
    .await
    .expect("R&D courier DoAction(6) must not require Tritanium turn-in");
    assert_eq!(agent_action_info(&done).dict_get("state"), Some(&PyRep::String("Completed".into())));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetch_objective_and_completion_exclude_boarded_active_ship() {
    let mut ctx = test_ctx();
    ctx.set_clock(std::sync::Arc::new(
        eve_db::clock::VirtualServerClock::with_fixed_base(1_800_000_000),
    ));
    let char_id = 90_000_001_i64;
    let ag = find_standard_agent(&ctx, 1);
    let sys_id = ag.solar_system_id.unwrap();
    let st_id = ag.station_id.unwrap();
    let mid_ship = 999_931_u32;
    let mut sde = (*ctx.sde).clone();
    sde.missions.insert(
        mid_ship,
        eve_sde::MissionTemplate {
            mission_id: mid_ship,
            title: "Deliver Velator Hull".into(),
            is_courier: false,
            lp_alpha: 0,
            lp_omega: 0,
            has_standing_rewards: true,
            content_template: Some("agent.missionTemplatizedContent_BasicTradeMission".into()),
            dungeon_id: None,
        },
    );
    ctx.sde = std::sync::Arc::new(sde);

    let now = ctx.now_unix();
    let ship_id = ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        let ship_id = snap
            .characters
            .get(&char_id)
            .map(|c| c.active_ship_id)
            .filter(|&id| id > 0)
            .unwrap_or(100_000_001);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = ship_id;
            ch.station_id = Some(st_id);
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 606,
                owner_id: char_id,
                location_id: st_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        mission_fixture::insert(
            snap,
            make_timed_mission(mid_ship, char_id, ag.agent_id, sys_id, "Accepted", None, now + 3_600, Some(now + 7_200))
                .origin_station_id(Some(st_id))
                .required_delivery_type_id(Some(606))
                .required_delivery_qty(1),
        );
        ship_id
    });

    let mut sess = char_session(char_id, Some(sys_id), Some(st_id));
    sess.ship_id = Some(ship_id);
    let kw = HashMap::new();
    let fetch_has_cargo = |obj: &PyRep| -> Option<PyRep> {
        let Some(PyRep::List(objs)) = obj.dict_get("objectives") else {
            return None;
        };
        let PyRep::Tuple(entry) = &objs[1] else {
            return None;
        };
        let PyRep::Tuple(args) = &entry[1] else {
            return None;
        };
        args[2].dict_get("hasCargo").cloned()
    };

    // Boarded active_ship with no spare hull -> hasCargo == false and DoAction(6) fails closed
    let obj_one = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(ag.agent_id), PyRep::Integer(mid_ship as i64)],
        &kw,
    )
    .await
    .expect("GetMissionObjectiveInfo with boarded ship only");
    assert_eq!(fetch_has_cargo(&obj_one), Some(PyRep::Bool(false)));
    let err_one = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(6), PyRep::Integer(ag.agent_id), PyRep::Integer(mid_ship as i64)],
        &kw,
    )
    .await
    .unwrap_err();
    assert_eq!(err_one.code, "MissionIncomplete");

    // req_units == 2 with boarded active_ship + 1 spare hull -> still hasCargo == false & fails closed
    let spare_ship = 990_102_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            spare_ship,
            InventoryItemRecord {
                item_id: spare_ship,
                type_id: 606,
                owner_id: char_id,
                location_id: st_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        mission_fixture::edit(snap, char_id, mid_ship, |m| {
            m.required_delivery_qty = 2;
        });
    });
    let obj_two = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(ag.agent_id), PyRep::Integer(mid_ship as i64)],
        &kw,
    )
    .await
    .expect("GetMissionObjectiveInfo with boarded ship + 1 spare hull for qty=2");
    assert_eq!(fetch_has_cargo(&obj_two), Some(PyRep::Bool(false)));
    let err_two = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(6), PyRep::Integer(ag.agent_id), PyRep::Integer(mid_ship as i64)],
        &kw,
    )
    .await
    .unwrap_err();
    assert_eq!(err_two.code, "MissionIncomplete");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(mission_fixture::get(snap, char_id, mid_ship).unwrap().state, "Accepted");
        assert!(snap.items.contains_key(&ship_id));
        assert!(snap.items.contains_key(&spare_ship));
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn in_space_agent_excludes_acl_denied_structure_hangar_delivery() {
    let mut ctx = test_ctx();
    ctx.set_clock(std::sync::Arc::new(
        eve_db::clock::VirtualServerClock::with_fixed_base(1_800_000_000),
    ));
    let char_id = 90_000_001_i64;
    let struct_id = 1_000_000_777_i64;
    let mut dc_ag = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.agent_type_id == 5 && a.solar_system_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
        .expect("Data Center agent in SDE");
    // Host the agent inside the Upwell structure so Hangar delivery is tied to `struct_id`
    // and governed by `structure_docking_acl_denied` (in-space agents with `station_id: None`
    // never accept hangar items from unrelated stations/structures).
    dc_ag.station_id = Some(struct_id);
    let dc_sys = dc_ag.solar_system_id.unwrap();
    let mid_inspace = 999_932_u32;
    let mut sde = (*ctx.sde).clone();
    sde.agents.insert(dc_ag.agent_id, dc_ag.clone());
    sde.missions.insert(
        mid_inspace,
        eve_sde::MissionTemplate {
            mission_id: mid_inspace,
            title: "Structure Tag Turn-In".into(),
            is_courier: false,
            lp_alpha: 0,
            lp_omega: 0,
            has_standing_rewards: true,
            content_template: Some("agent.missionTemplatizedContent_BasicKillMission".into()),
            dungeon_id: None,
        },
    );
    ctx.sde = std::sync::Arc::new(sde);

    let now = ctx.now_unix();
    let tag_id = 990_201_i64;
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(struct_id);
        }
        snap.items.insert(
            tag_id,
            InventoryItemRecord {
                item_id: tag_id,
                type_id: 17202,
                owner_id: char_id,
                location_id: struct_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                ..Default::default()
            },
        );
        snap.structure_docking_acl_denied
            .entry(struct_id)
            .or_default()
            .insert(char_id);
        mission_fixture::insert(
            snap,
            make_timed_mission(
                mid_inspace,
                char_id,
                dc_ag.agent_id,
                dc_sys,
                "Accepted",
                None,
                now + 3_600,
                Some(now + 7_200),
            )
            .origin_station_id(Some(struct_id))
            .required_delivery_type_id(Some(17202))
            .required_delivery_qty(1),
        );
    });

    let mut sess = char_session(char_id, Some(dc_sys), Some(struct_id));
    let kw = HashMap::new();
    let fetch_has_cargo = |obj: &PyRep| -> Option<PyRep> {
        let Some(PyRep::List(objs)) = obj.dict_get("objectives") else {
            return None;
        };
        let PyRep::Tuple(entry) = &objs[1] else {
            return None;
        };
        let PyRep::Tuple(args) = &entry[1] else {
            return None;
        };
        args[2].dict_get("hasCargo").cloned()
    };

    let denied_obj = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(dc_ag.agent_id), PyRep::Integer(mid_inspace as i64)],
        &kw,
    )
    .await
    .expect("structure GetMissionObjectiveInfo ACL denied");
    assert_eq!(fetch_has_cargo(&denied_obj), Some(PyRep::Bool(false)));
    let denied_err = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(6), PyRep::Integer(dc_ag.agent_id), PyRep::Integer(mid_inspace as i64)],
        &kw,
    )
    .await
    .unwrap_err();
    assert_eq!(denied_err.code, "MissionIncomplete");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(mission_fixture::get(snap, char_id, mid_inspace).unwrap().state, "Accepted");
        assert_eq!(snap.items.get(&tag_id).map(|i| i.quantity), Some(1));
    });

    // Clearing structure ACL denial makes the item eligible for both hasCargo and completion
    ctx.db.with_mut_snapshot(|snap| {
        snap.structure_docking_acl_denied.remove(&struct_id);
    });
    let allowed_obj = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(dc_ag.agent_id), PyRep::Integer(mid_inspace as i64)],
        &kw,
    )
    .await
    .expect("structure GetMissionObjectiveInfo ACL allowed");
    assert_eq!(fetch_has_cargo(&allowed_obj), Some(PyRep::Bool(true)));
    let done = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(6), PyRep::Integer(dc_ag.agent_id), PyRep::Integer(mid_inspace as i64)],
        &kw,
    )
    .await
    .expect("structure DoAction(6) completes once ACL allowed");
    assert_eq!(agent_action_info(&done).dict_get("state"), Some(&PyRep::String("Completed".into())));
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&tag_id));
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missions_colocation_bookmarks_remote_burner_defer_keywords_and_waves() {
    let mut ctx = test_ctx();
    ctx.set_clock(std::sync::Arc::new(
        eve_db::clock::VirtualServerClock::with_fixed_base(1_800_000_000),
    ));
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    let kw = HashMap::new();
    let now = ctx.now_unix();

    // 1. In-space agent (`station_id: None`): fails closed when agent ball is missing,
    //    rejects unrelated hangar items, and accepts active ship Cargo once co-located.
    let mut dc_ag = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.agent_type_id == 5 && a.solar_system_id.is_some())
        .min_by_key(|a| a.agent_id)
        .cloned()
        .expect("Data Center agent in SDE");
    dc_ag.station_id = None;
    let dc_sys = dc_ag.solar_system_id.unwrap();
    let mid_inspace = 999_942_u32;
    let mid_no_dun = 999_943_u32;
    let mut sde = (*ctx.sde).clone();
    sde.agents.insert(dc_ag.agent_id, dc_ag.clone());
    sde.missions.insert(
        mid_inspace,
        eve_sde::MissionTemplate {
            mission_id: mid_inspace,
            title: "In-Space Ship Cargo Turn-In".into(),
            is_courier: false,
            lp_alpha: 0,
            lp_omega: 0,
            has_standing_rewards: true,
            content_template: Some("agent.missionTemplatizedContent_BasicKillMission".into()),
            dungeon_id: None,
        },
    );
    sde.missions.insert(
        mid_no_dun,
        eve_sde::MissionTemplate {
            mission_id: mid_no_dun,
            title: "Encounter Without SDE Dungeon".into(),
            is_courier: false,
            lp_alpha: 0,
            lp_omega: 0,
            has_standing_rewards: true,
            content_template: Some("agent.missionTemplatizedContent_BasicKillMission".into()),
            dungeon_id: None,
        },
    );
    ctx.sde = std::sync::Arc::new(sde);

    let mut space_sess = char_session(char_id, Some(dc_sys), None);
    space_sess.ship_id = Some(ship_id);
    // Agent ball not spawned -> DoAction(2) must fail closed with AgentNotCoLocated.
    let missing_ball_err = call_agent_mgr(
        &ctx,
        &mut space_sess,
        "DoAction",
        &[PyRep::Integer(2), PyRep::Integer(dc_ag.agent_id)],
        &kw,
    )
    .await
    .unwrap_err();
    assert_eq!(missing_ball_err.code, "AgentNotCoLocated");

    // Spawn in-space agent ball and pilot ship within 2,500m.
    let dc_handle = ctx.systems.get_or_spawn(dc_sys);
    let _ = dc_handle
        .spawn_ball_with_meta(
            eve_destiny::Ball {
                id: dc_ag.agent_id,
                type_id: 3764,
                position: eve_destiny::DVec3::ZERO,
                velocity: eve_destiny::DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 1.0,
                mass: 1e6,
                radius: 50.0,
                speed_fraction: 0.0,
                mode: eve_destiny::MovementMode::Stop,
            },
            Default::default(),
            Default::default(),
        )
        .await;
    let _ = dc_handle
        .spawn_ball_with_meta(
            eve_destiny::Ball {
                id: ship_id,
                type_id: 587,
                position: eve_destiny::DVec3::new(1_000.0, 0.0, 0.0),
                velocity: eve_destiny::DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 1.0,
                mass: 1e6,
                radius: 30.0,
                speed_fraction: 0.0,
                mode: eve_destiny::MovementMode::Stop,
            },
            Default::default(),
            Default::default(),
        )
        .await;

    let tag_id = 990_301_i64;
    let unrelated_hangar_id = 1_000_000_888_i64;
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(
            tag_id,
            InventoryItemRecord {
                item_id: tag_id,
                type_id: 17202,
                owner_id: char_id,
                location_id: unrelated_hangar_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                ..Default::default()
            },
        );
        mission_fixture::insert(
            snap,
            make_timed_mission(
                mid_inspace,
                char_id,
                dc_ag.agent_id,
                dc_sys,
                "Accepted",
                None,
                now + 3_600,
                Some(now + 7_200),
            )
            .origin_station_id(None)
            .required_delivery_type_id(Some(17202))
            .required_delivery_qty(1),
        );
    });
    let fetch_has_cargo = |obj: &PyRep| -> Option<PyRep> {
        let Some(PyRep::List(objs)) = obj.dict_get("objectives") else {
            return None;
        };
        let PyRep::Tuple(entry) = &objs[1] else {
            return None;
        };
        let PyRep::Tuple(args) = &entry[1] else {
            return None;
        };
        args[2].dict_get("hasCargo").cloned()
    };
    let hangar_obj = call_agent_mgr(
        &ctx,
        &mut space_sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(dc_ag.agent_id), PyRep::Integer(mid_inspace as i64)],
        &kw,
    )
    .await
    .expect("in-space GetMissionObjectiveInfo with unrelated hangar item");
    assert_eq!(fetch_has_cargo(&hangar_obj), Some(PyRep::Bool(false)));
    assert_eq!(
        call_agent_mgr(
            &ctx,
            &mut space_sess,
            "DoAction",
            &[PyRep::Integer(6), PyRep::Integer(dc_ag.agent_id), PyRep::Integer(mid_inspace as i64)],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "MissionIncomplete"
    );

    // Moving the delivery item into the active ship Cargo allows turn-in to the in-space agent.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(it) = snap.items.get_mut(&tag_id) {
            it.location_id = ship_id;
            it.flag = InventoryFlag::Cargo;
        }
    });
    let cargo_obj = call_agent_mgr(
        &ctx,
        &mut space_sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(dc_ag.agent_id), PyRep::Integer(mid_inspace as i64)],
        &kw,
    )
    .await
    .expect("in-space GetMissionObjectiveInfo with ship Cargo item");
    assert_eq!(fetch_has_cargo(&cargo_obj), Some(PyRep::Bool(true)));
    let done_inspace = call_agent_mgr(
        &ctx,
        &mut space_sess,
        "DoAction",
        &[PyRep::Integer(6), PyRep::Integer(dc_ag.agent_id), PyRep::Integer(mid_inspace as i64)],
        &kw,
    )
    .await
    .expect("in-space DoAction(6) completes from ship Cargo");
    assert_eq!(
        agent_action_info(&done_inspace).dict_get("state"),
        Some(&PyRep::String("Completed".into()))
    );

    // 2. Station agent co-location, encounter without SDE dungeon, bookmarks, remote completion,
    //    Defer vs RemoveOfferFromJournal, GetDungeonShipRestrictions, GetMissionKeywords, waves.
    let ag = find_standard_agent(&ctx, 1);
    let sys_id = ag.solar_system_id.unwrap();
    let st_id = ag.station_id.unwrap();
    let mut sess = char_session(char_id, Some(sys_id), Some(st_id));
    sess.ship_id = Some(ship_id);

    // Undocked pilot in the station agent's system is NOT co-located with the docked station agent.
    let mut undocked_same_sys = char_session(char_id, Some(sys_id), None);
    assert_eq!(
        call_agent_mgr(
            &ctx,
            &mut undocked_same_sys,
            "DoAction",
            &[PyRep::Integer(2), PyRep::Integer(ag.agent_id)],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "AgentNotCoLocated"
    );

    // Encounter mission without an SDE dungeon emits empty `dungeons: []` (no stand-in dungeon).
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        mission_fixture::insert(
            snap,
            make_plain_mission(mid_no_dun, char_id, ag.agent_id, sys_id, "Accepted", None),
        );
    });
    let no_dun_obj = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionObjectiveInfo",
        &[PyRep::Integer(ag.agent_id), PyRep::Integer(mid_no_dun as i64)],
        &kw,
    )
    .await
    .expect("GetMissionObjectiveInfo for dungeonless encounter");
    assert_eq!(no_dun_obj.dict_get("dungeons"), Some(&PyRep::List(Vec::new())));

    // Accepting a Courier mission does NOT allocate a deadspace pocket bookmark.
    let courier_mid = ctx
        .sde
        .missions
        .values()
        .filter(|m| {
            let ct = m.content_template.as_deref().unwrap_or_default();
            m.is_courier && !ct.contains("Trade") && !ct.contains("Heraldry")
        })
        .min_by_key(|m| m.mission_id)
        .map(|m| m.mission_id)
        .expect("SDE courier mission");
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        mission_fixture::insert(
            snap,
            make_timed_mission(
                courier_mid,
                char_id,
                ag.agent_id,
                sys_id,
                "Offered",
                None,
                now + 3_600,
                None,
            )
            .required_delivery_type_id(Some(34))
            .required_delivery_qty(10)
            .origin_station_id(Some(st_id))
            .destination_station_id(Some(st_id)),
        );
    });
    let courier_acc = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(3), PyRep::Integer(ag.agent_id), PyRep::Integer(courier_mid as i64)],
        &kw,
    )
    .await
    .expect("accept courier mission");
    assert_eq!(agent_action_info(&courier_acc).dict_get("bookmarkID"), Some(&PyRep::None));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            snap.missions
                .get_by_character_template(char_id, courier_mid)
                .and_then(|m| m.bookmark_id),
            None
        );
    });

    // Re-accepting an Encounter mission removes any previous bookmark without leaking.
    let enc_mid = ctx
        .sde
        .missions
        .values()
        .filter(|m| {
            let ct = m.content_template.as_deref().unwrap_or_default();
            !m.is_courier
                && m.dungeon_id
                    .is_some_and(|did| ctx.sde.dungeons.contains_key(&did))
                && ct.contains("BasicKill")
        })
        .min_by_key(|m| m.mission_id)
        .map(|m| m.mission_id)
        .expect("SDE dungeon-backed encounter mission");
    let stale_bm_id = 888_777_i64;
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        snap.bookmarks.insert(
            stale_bm_id,
            BookmarkRecord {
                bookmark_id: stale_bm_id,
                owner_id: char_id,
                solar_system_id: sys_id,
                label: "Stale Pocket".into(),
                x: 1.0,
                y: 2.0,
                z: 3.0,
                item_id: None,
                memo: "Stale".into(),
                folder_id: None,
                is_shared: false,
            },
        );
        mission_fixture::insert(
            snap,
            make_timed_mission(
                enc_mid,
                char_id,
                ag.agent_id,
                sys_id,
                "Offered",
                Some(stale_bm_id),
                now + 3_600,
                None,
            )
            .origin_station_id(Some(st_id)),
        );
    });
    let enc_acc = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(3), PyRep::Integer(ag.agent_id), PyRep::Integer(enc_mid as i64)],
        &kw,
    )
    .await
    .expect("accept encounter mission replaces prior bookmark");
    let new_bm_id = agent_action_info(&enc_acc)
        .dict_get("bookmarkID")
        .and_then(PyRep::as_i64)
        .expect("encounter accept allocates new pocket bookmark");
    assert_ne!(new_bm_id, stale_bm_id);
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.bookmarks.contains_key(&stale_bm_id));
        assert!(snap.bookmarks.contains_key(&new_bm_id));
    });

    // RemoveOfferFromJournal must reject Accepted missions without touching state or bookmark.
    assert_eq!(
        call_agent_mgr(
            &ctx,
            &mut sess,
            "RemoveOfferFromJournal",
            &[PyRep::Integer(enc_mid as i64)],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "InvalidMissionState"
    );
    ctx.db.with_snapshot(|snap| {
        let m = snap
            .missions
            .get_by_character_template(char_id, enc_mid)
            .expect("accepted mission preserved after rejected RemoveOfferFromJournal");
        assert_eq!(m.state, eve_db::MissionState::Accepted);
        assert!(snap.bookmarks.contains_key(&new_bm_id));
    });

    // Remote DoAction(7) rejects regular L1 encounter, succeeds for Anomic Burner.
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::edit(snap, char_id, enc_mid, |m| {
            m.npcs_remaining = 0;
            m.is_anomic_burner = false;
        });
    });
    let mut remote_sess = char_session(char_id, Some(sys_id + 1), None);
    assert_eq!(
        call_agent_mgr(
            &ctx,
            &mut remote_sess,
            "DoAction",
            &[PyRep::Integer(7), PyRep::Integer(ag.agent_id), PyRep::Integer(enc_mid as i64)],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "CannotCompleteRemotely"
    );

    // GetDungeonShipRestrictions returns restricted hulls for Burner missions,
    // and GetMissionKeywords returns populated mission keywords.
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::edit(snap, char_id, enc_mid, |m| {
            m.is_anomic_burner = true;
        });
    });
    let restrictions = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetDungeonShipRestrictions",
        &[PyRep::Integer(enc_mid as i64)],
        &kw,
    )
    .await
    .expect("GetDungeonShipRestrictions for active burner mission");
    let Some(PyRep::List(restricted_types)) = restrictions.dict_get("restrictedShipTypes") else {
        panic!("expected restrictedShipTypes list");
    };
    assert!(
        !restricted_types.is_empty(),
        "Anomic Burner dungeon must report restricted heavy ship types"
    );
    assert!(
        !restricted_types.contains(&PyRep::Integer(587)),
        "T1 Frigate (Rifter 587) must not be restricted from Burner dungeon"
    );
    let keywords = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetMissionKeywords",
        &[PyRep::Integer(enc_mid as i64)],
        &kw,
    )
    .await
    .expect("GetMissionKeywords for active mission");
    assert_eq!(keywords.dict_get("missionID"), Some(&PyRep::Integer(enc_mid as i64)));
    assert_eq!(keywords.dict_get("agentID"), Some(&PyRep::Integer(ag.agent_id)));
    assert_eq!(keywords.dict_get("solarSystemID"), Some(&PyRep::Integer(sys_id as i64)));

    // Burner mission completes remotely via DoAction(7).
    let burner_done = call_agent_mgr(
        &ctx,
        &mut remote_sess,
        "DoAction",
        &[PyRep::Integer(7), PyRep::Integer(ag.agent_id), PyRep::Integer(enc_mid as i64)],
        &kw,
    )
    .await
    .expect("Anomic Burner DoAction(7) completes remotely");
    assert_eq!(
        agent_action_info(&burner_done).dict_get("state"),
        Some(&PyRep::String("Completed".into()))
    );

    // DoAction(10) Defer keeps Offered mission intact with zero standing penalty,
    // and RemoveOfferFromJournal cleans up Offered missions.
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        mission_fixture::insert(
            snap,
            make_timed_mission(
                enc_mid,
                char_id,
                ag.agent_id,
                sys_id,
                "Offered",
                None,
                now + 3_600,
                None,
            ),
        );
    });
    let defer_res = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(10), PyRep::Integer(ag.agent_id), PyRep::Integer(enc_mid as i64)],
        &kw,
    )
    .await
    .expect("DoAction(10) Defer succeeds on Offered mission");
    assert_eq!(agent_action_info(&defer_res).dict_get("deferred"), Some(&PyRep::Bool(true)));
    assert_eq!(
        agent_action_info(&defer_res).dict_get("state"),
        Some(&PyRep::String("Offered".into()))
    );
    assert_eq!(
        agent_action_info(&defer_res).dict_get("standingPenaltyApplied"),
        Some(&PyRep::Bool(false))
    );
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            snap.missions
                .get_by_character_template(char_id, enc_mid)
                .map(|m| m.state),
            Some(eve_db::MissionState::Offered)
        );
    });
    let removed_offer = call_agent_mgr(
        &ctx,
        &mut sess,
        "RemoveOfferFromJournal",
        &[PyRep::Integer(enc_mid as i64)],
        &kw,
    )
    .await
    .expect("RemoveOfferFromJournal succeeds on Offered mission");
    assert_eq!(
        removed_offer.dict_get("state"),
        Some(&PyRep::String("Declined".into()))
    );

    // Offer persists initial encounter wave and Accept preserves the exact wave without resetting.
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
    });
    let offer_rep = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(2), PyRep::Integer(ag.agent_id)],
        &kw,
    )
    .await
    .expect("docked DoAction(2) offers security mission");
    let offered_mid = agent_action_info(&offer_rep)
        .dict_get("missionID")
        .and_then(PyRep::as_i64)
        .expect("offered missionID") as u32;
    let (offered_kind, offered_npcs, offered_wave_count, offered_wave_types) =
        ctx.db.with_snapshot(|snap| {
            let m = snap
                .missions
                .get_by_character_template(char_id, offered_mid)
                .expect("persisted offered mission");
            let enc = m.encounter().expect("offered mission must carry EncounterObjective");
            (
                m.kind,
                enc.npcs_remaining,
                enc.initial_wave_count,
                enc.initial_wave_types.clone(),
            )
        });
    assert_eq!(offered_kind, eve_db::MissionKind::Encounter);
    assert!(offered_npcs >= 1);
    assert_eq!(offered_wave_count, Some(offered_npcs));

    let _ = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(3), PyRep::Integer(ag.agent_id), PyRep::Integer(offered_mid as i64)],
        &kw,
    )
    .await
    .expect("DoAction(3) accepts offered encounter");
    ctx.db.with_snapshot(|snap| {
        let m = snap
            .missions
            .get_by_character_template(char_id, offered_mid)
            .expect("persisted accepted mission");
        let enc = m.encounter().expect("accepted mission must carry EncounterObjective");
        assert_eq!(enc.npcs_remaining, offered_npcs);
        assert_eq!(enc.initial_wave_count, offered_wave_count);
        assert_eq!(enc.initial_wave_types, offered_wave_types);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn epic_arc_legacy_state_coalescing_prevents_reoffering_completed_missions() {
    use crate::services::agents_missions::agents_standings_arcs::{
        save_epic_arc_states, EpicArcStateEntry,
    };

    let mut ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let kw = HashMap::new();

    // Pick a Caldari Epic Arc agent (faction 500_001 -> canonical SDE arc_id 40 "Penumbra").
    let arc_ag = ctx
        .sde
        .agents
        .values()
        .filter(|a| {
            a.agent_type_id == AGENT_TYPE_EPIC_ARC
                && a.solar_system_id.is_some()
                && a.station_id.is_some()
                && ctx
                    .sde
                    .npc_corporations
                    .get(&a.corporation_id)
                    .and_then(|c| c.faction_id)
                    == Some(500_001)
        })
        .min_by_key(|a| a.agent_id)
        .cloned()
        .expect("Caldari Epic Arc agent in SDE");
    let sys_id = arc_ag.solar_system_id.unwrap();
    let st_id = arc_ag.station_id.unwrap();

    // Restrict EpicArc templates in cloned SDE to 14_603 & 14_616 so pool selection is deterministic.
    let mut sde = (*ctx.sde).clone();
    sde.missions.clear();
    for (mid, title) in [(14_603_u32, "Meet Sinas"), (14_616_u32, "Meet Sinas (Followup)")] {
        sde.missions.insert(
            mid,
            eve_sde::MissionTemplate {
                mission_id: mid,
                title: title.into(),
                is_courier: false,
                lp_alpha: 0,
                lp_omega: 0,
                has_standing_rewards: true,
                content_template: Some(
                    "agent.missionTemplatizedContent_EpicArcTalkToAgentMission".into(),
                ),
                dungeon_id: None,
            },
        );
    }
    ctx.sde = std::sync::Arc::new(sde);

    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.standings.insert(arc_ag.corporation_id, 5.0);
            ch.standings.insert(500_001, 5.0);
        }
        // Pre-existing legacy `epic_arc_id = 2` (faction 500_001) with 14_603 already completed.
        save_epic_arc_states(
            snap,
            char_id,
            &[EpicArcStateEntry {
                epic_arc_id: 2,
                agent_id: arc_ag.agent_id,
                faction_id: 500_001,
                chapter: 1,
                completed_missions: vec![14_603],
                chosen_branch: None,
                completed_at_unix: None,
                cooldown_until_unix: None,
            }],
        );
    });

    let mut sess = char_session(char_id, Some(sys_id), Some(st_id));
    let offer_rep = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(1), PyRep::Integer(arc_ag.agent_id)],
        &kw,
    )
    .await
    .expect("Epic Arc offer skips legacy-completed 14_603 and returns 14_616");
    let offered_mid = agent_action_info(&offer_rep)
        .dict_get("missionID")
        .and_then(PyRep::as_i64)
        .expect("offered Epic Arc missionID") as u32;
    assert_eq!(
        offered_mid, 14_616,
        "legacy epic_arc_id=2 entry must exclude completed mission 14_603"
    );

    // Combining legacy (epic_arc_id=2) and canonical (epic_arc_id=40) incomplete records
    // must aggregate completed_missions and exhaust the pool -> NoMissionsAvailable.
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        save_epic_arc_states(
            snap,
            char_id,
            &[
                EpicArcStateEntry {
                    epic_arc_id: 2,
                    agent_id: arc_ag.agent_id,
                    faction_id: 500_001,
                    chapter: 1,
                    completed_missions: vec![14_603],
                    chosen_branch: None,
                    completed_at_unix: None,
                    cooldown_until_unix: None,
                },
                EpicArcStateEntry {
                    epic_arc_id: 40,
                    agent_id: arc_ag.agent_id,
                    faction_id: 500_001,
                    chapter: 2,
                    completed_missions: vec![14_616],
                    chosen_branch: None,
                    completed_at_unix: None,
                    cooldown_until_unix: None,
                },
            ],
        );
    });
    let exhausted_err = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(1), PyRep::Integer(arc_ag.agent_id)],
        &kw,
    )
    .await
    .expect_err("all Epic Arc missions completed across coalesced entries must exhaust pool");
    assert_eq!(exhausted_err.code, "NoMissionsAvailable");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn l4_security_vs_anomic_burner_ship_restrictions_and_remote_completion() {
    let mut ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let kw = HashMap::new();
    let ag4 = find_standard_agent(&ctx, 4);
    let sys_id = ag4.solar_system_id.unwrap();
    let st_id = ag4.station_id.unwrap();

    let did_normal = 9_900_101_u32;
    let did_burner = 9_900_102_u32;
    let mid_normal = 990_101_u32;
    let mid_burner = 16_154_u32;

    let mut base_sde = (*ctx.sde).clone();
    base_sde.dungeons.insert(
        did_normal,
        eve_sde::DungeonTemplate {
            dungeon_id: did_normal,
            name: "The Blockade (Level 4)".into(),
            archetype_id: Some(20),
            faction_id: Some(500_001),
            difficulty: Some(4),
        },
    );
    base_sde.dungeons.insert(
        did_burner,
        eve_sde::DungeonTemplate {
            dungeon_id: did_burner,
            name: "Anomic Base (Level 4)".into(),
            archetype_id: Some(20),
            faction_id: Some(500_010),
            difficulty: Some(5),
        },
    );

    // 1. Normal non-Anomic L4 Security mission must NOT set is_anomic_burner, must report
    //    shipRestrictions == 0, empty restrictedShipTypes, and reject remote DoAction(7).
    let mut sde_normal = base_sde.clone();
    sde_normal.missions.clear();
    sde_normal.missions.insert(
        mid_normal,
        eve_sde::MissionTemplate {
            mission_id: mid_normal,
            title: "The Blockade".into(),
            is_courier: false,
            lp_alpha: 1_000,
            lp_omega: 2_000,
            has_standing_rewards: true,
            content_template: Some("agent.missionTemplatizedContent_BasicKillMission".into()),
            dungeon_id: Some(did_normal),
        },
    );
    ctx.sde = std::sync::Arc::new(sde_normal);
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.standings.insert(ag4.corporation_id, 6.0);
        }
    });

    let mut sess = char_session(char_id, Some(sys_id), Some(st_id));
    let normal_offer = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(1), PyRep::Integer(ag4.agent_id)],
        &kw,
    )
    .await
    .expect("L4 Security non-Anomic offer succeeds");
    assert_eq!(
        agent_action_info(&normal_offer).dict_get("missionID"),
        Some(&PyRep::Integer(mid_normal as i64))
    );
    ctx.db.with_snapshot(|snap| {
        let m = snap
            .missions
            .get_by_character_template(char_id, mid_normal)
            .expect("offered normal L4 mission");
        assert!(
            !m.is_anomic_burner,
            "normal L4 Security mission must not be flagged is_anomic_burner"
        );
    });
    call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[
            PyRep::Integer(3),
            PyRep::Integer(ag4.agent_id),
            PyRep::Integer(mid_normal as i64),
        ],
        &kw,
    )
    .await
    .expect("Accept normal L4 Security mission");

    for method in ["GetMissionObjectiveInfo", "GetMissionJournalInfo"] {
        let info = call_agent_mgr(
            &ctx,
            &mut sess,
            method,
            &[PyRep::Integer(ag4.agent_id), PyRep::Integer(mid_normal as i64)],
            &kw,
        )
        .await
        .expect(method);
        let Some(PyRep::List(duns)) = info.dict_get("dungeons") else {
            panic!("{method} must include dungeons list");
        };
        assert_eq!(duns.len(), 1);
        assert_eq!(
            duns[0].dict_get("dungeonID"),
            Some(&PyRep::Integer(did_normal as i64))
        );
        assert_eq!(
            duns[0].dict_get("shipRestrictions"),
            Some(&PyRep::Integer(0)),
            "normal L4 Security mission must emit shipRestrictions == 0 in {method}"
        );
    }

    let normal_restr = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetDungeonShipRestrictions",
        &[PyRep::Integer(did_normal as i64)],
        &kw,
    )
    .await
    .expect("GetDungeonShipRestrictions for normal L4 Security mission");
    assert_eq!(
        normal_restr.dict_get("restrictedShipTypes"),
        Some(&PyRep::List(Vec::new()))
    );

    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::edit(snap, char_id, mid_normal, |m| {
            m.npcs_remaining = 0;
        });
    });
    let mut remote_sess = char_session(char_id, Some(sys_id + 1), None);
    let remote_err = call_agent_mgr(
        &ctx,
        &mut remote_sess,
        "DoAction",
        &[
            PyRep::Integer(7),
            PyRep::Integer(ag4.agent_id),
            PyRep::Integer(mid_normal as i64),
        ],
        &kw,
    )
    .await
    .expect_err("normal L4 Security mission must reject remote DoAction(7)");
    assert_eq!(remote_err.code, "CannotCompleteRemotely");

    // 2. Anomic Burner mission must emit shipRestrictions == 1, non-empty restrictedShipTypes,
    //    and preserve consistent template restrictions before & after accept.
    let mut sde_burner = base_sde;
    sde_burner.missions.clear();
    sde_burner.missions.insert(
        mid_burner,
        eve_sde::MissionTemplate {
            mission_id: mid_burner,
            title: "Anomic Base ".into(),
            is_courier: false,
            lp_alpha: 10_000,
            lp_omega: 14_500,
            has_standing_rewards: true,
            content_template: Some("agent.missionTemplatizedContent_BasicKillMission".into()),
            dungeon_id: Some(did_burner),
        },
    );
    ctx.sde = std::sync::Arc::new(sde_burner);
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
    });

    let template_restr = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetDungeonShipRestrictions",
        &[PyRep::Integer(did_burner as i64)],
        &kw,
    )
    .await
    .expect("GetDungeonShipRestrictions by Anomic template dungeonID");
    let Some(PyRep::List(template_restricted_list)) =
        template_restr.dict_get("restrictedShipTypes")
    else {
        panic!("expected restrictedShipTypes list for Anomic dungeon");
    };
    assert!(
        !template_restricted_list.is_empty(),
        "Anomic template dungeon lookup must report restricted heavy ship types"
    );

    let burner_offer = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(1), PyRep::Integer(ag4.agent_id)],
        &kw,
    )
    .await
    .expect("L4 Security Anomic Burner offer succeeds");
    assert_eq!(
        agent_action_info(&burner_offer).dict_get("missionID"),
        Some(&PyRep::Integer(mid_burner as i64))
    );
    ctx.db.with_snapshot(|snap| {
        let m = snap
            .missions
            .get_by_character_template(char_id, mid_burner)
            .expect("offered Anomic Burner mission");
        assert!(m.is_anomic_burner);
    });
    call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[
            PyRep::Integer(3),
            PyRep::Integer(ag4.agent_id),
            PyRep::Integer(mid_burner as i64),
        ],
        &kw,
    )
    .await
    .expect("Accept Anomic Burner mission");

    for method in ["GetMissionObjectiveInfo", "GetMissionJournalInfo"] {
        let info = call_agent_mgr(
            &ctx,
            &mut sess,
            method,
            &[PyRep::Integer(ag4.agent_id), PyRep::Integer(mid_burner as i64)],
            &kw,
        )
        .await
        .expect(method);
        let Some(PyRep::List(duns)) = info.dict_get("dungeons") else {
            panic!("{method} must include dungeons list");
        };
        assert_eq!(duns.len(), 1);
        assert_eq!(
            duns[0].dict_get("dungeonID"),
            Some(&PyRep::Integer(did_burner as i64))
        );
        assert_eq!(
            duns[0].dict_get("shipRestrictions"),
            Some(&PyRep::Integer(1)),
            "Anomic Burner mission must emit shipRestrictions == 1 in {method}"
        );
    }

    let burner_restr = call_agent_mgr(
        &ctx,
        &mut sess,
        "GetDungeonShipRestrictions",
        &[PyRep::Integer(did_burner as i64)],
        &kw,
    )
    .await
    .expect("GetDungeonShipRestrictions for active Anomic Burner mission");
    let Some(PyRep::List(burner_restricted_list)) = burner_restr.dict_get("restrictedShipTypes")
    else {
        panic!("expected restrictedShipTypes list");
    };
    assert_eq!(burner_restricted_list, template_restricted_list);
    assert!(burner_restricted_list.contains(&PyRep::Integer(638)));
    assert!(!burner_restricted_list.contains(&PyRep::Integer(587)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn epic_arc_dual_legacy_and_canonical_coalescing_across_completion_restart_branching_and_status() {
    use crate::services::agents_missions::agents_standings_arcs::{
        handle_extended, load_epic_arc_states, resolve_entry_epic_arc_id,
        resolve_epic_arc_id_for_agent, save_epic_arc_states, EpicArcStateEntry,
    };

    let mut ctx = test_ctx();
    ctx.set_clock(std::sync::Arc::new(
        eve_db::clock::VirtualServerClock::with_fixed_base(1_800_000_000),
    ));
    let char_id = 90_000_001_i64;
    let kw = HashMap::new();
    let now = ctx.now_unix();

    let arc_ag = ctx
        .sde
        .agents
        .values()
        .filter(|a| {
            a.agent_type_id == AGENT_TYPE_EPIC_ARC
                && a.solar_system_id.is_some()
                && a.station_id.is_some()
                && ctx
                    .sde
                    .npc_corporations
                    .get(&a.corporation_id)
                    .and_then(|c| c.faction_id)
                    == Some(500_001)
        })
        .min_by_key(|a| a.agent_id)
        .cloned()
        .expect("Caldari Epic Arc agent in SDE");
    let sys_id = arc_ag.solar_system_id.unwrap();
    let st_id = arc_ag.station_id.unwrap();
    let (arc_id, _) = resolve_epic_arc_id_for_agent(&ctx, arc_ag.agent_id);
    assert_eq!(arc_id, 40);

    let mut sde = (*ctx.sde).clone();
    sde.missions.clear();
    for (mid, title) in [(14_603_u32, "Meet Sinas"), (14_616_u32, "Meet Sinas (Followup)")] {
        sde.missions.insert(
            mid,
            eve_sde::MissionTemplate {
                mission_id: mid,
                title: title.into(),
                is_courier: false,
                lp_alpha: 0,
                lp_omega: 0,
                has_standing_rewards: true,
                content_template: Some(
                    "agent.missionTemplatizedContent_EpicArcTalkToAgentMission".into(),
                ),
                dungeon_id: None,
            },
        );
    }
    let unmapped_corp_id = 1_999_500_i64;
    let unmapped_ag_id = 3_999_500_i64;
    sde.npc_corporations.insert(
        unmapped_corp_id,
        eve_sde::NpcCorporationInfo {
            corporation_id: unmapped_corp_id,
            name: "Unmapped Epic Corp".into(),
            ticker_name: "UEC".into(),
            faction_id: Some(500_999),
            solar_system_id: Some(sys_id),
            station_id: Some(st_id),
            tax_rate: 0.1,
            ceo_id: None,
        },
    );
    sde.agents.insert(
        unmapped_ag_id,
        eve_sde::AgentInfo {
            agent_id: unmapped_ag_id,
            name: "Unmapped Epic Agent".into(),
            corporation_id: unmapped_corp_id,
            division_id: 24,
            level: 1,
            station_id: Some(st_id),
            solar_system_id: Some(sys_id),
            agent_type_id: AGENT_TYPE_EPIC_ARC,
            is_locator: false,
            research_skills: vec![],
        },
    );
    ctx.sde = std::sync::Arc::new(sde);

    // Unmapped-faction fallback on empty legacy entry matches resolve_epic_arc_id_for_agent.
    let (expected_fallback_arc, _) = resolve_epic_arc_id_for_agent(&ctx, unmapped_ag_id);
    let empty_unmapped_entry = EpicArcStateEntry {
        epic_arc_id: 2,
        agent_id: unmapped_ag_id,
        faction_id: 500_999,
        chapter: 1,
        completed_missions: Vec::new(),
        chosen_branch: None,
        completed_at_unix: None,
        cooldown_until_unix: None,
    };
    assert_eq!(
        resolve_entry_epic_arc_id(&ctx, &empty_unmapped_entry),
        expected_fallback_arc
    );

    let req_count = ctx
        .sde
        .epic_arcs
        .get(&arc_id)
        .and_then(|e| (e.missions_count > 0).then_some(e.missions_count as usize))
        .unwrap_or(3)
        .max(2);
    let split = req_count / 2;
    let mut legacy_done = vec![14_603_u32];
    for offset in 1..split {
        legacy_done.push(90_100 + offset as u32);
    }
    let canon_needed = (req_count - 1).saturating_sub(legacy_done.len());
    let canon_done: Vec<u32> = (0..canon_needed).map(|offset| 90_200 + offset as u32).collect();
    assert_eq!(legacy_done.len() + canon_done.len(), req_count - 1);

    let mut sess = char_session(char_id, Some(sys_id), Some(st_id));

    // A. Split completions across legacy (2) + canonical (40) entries coalesce on DoAction(6),
    //    complete the arc cleanly without soft-locking, and enforce the 90-day cooldown.
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.standings.insert(arc_ag.corporation_id, 6.0);
            ch.standings.insert(500_001, 6.0);
        }
        save_epic_arc_states(
            snap,
            char_id,
            &[
                EpicArcStateEntry {
                    epic_arc_id: 2,
                    agent_id: arc_ag.agent_id,
                    faction_id: 500_001,
                    chapter: 1,
                    completed_missions: legacy_done.clone(),
                    chosen_branch: None,
                    completed_at_unix: None,
                    cooldown_until_unix: None,
                },
                EpicArcStateEntry {
                    epic_arc_id: arc_id,
                    agent_id: arc_ag.agent_id,
                    faction_id: 500_001,
                    chapter: 2,
                    completed_missions: canon_done.clone(),
                    chosen_branch: None,
                    completed_at_unix: None,
                    cooldown_until_unix: None,
                },
            ],
        );
        mission_fixture::insert(
            snap,
            make_timed_mission(
                14_616,
                char_id,
                arc_ag.agent_id,
                sys_id,
                "Accepted",
                None,
                now + 86_400,
                Some(now + 86_400),
            )
            .origin_station_id(Some(st_id)),
        );
    });
    let comp_rep = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[
            PyRep::Integer(6),
            PyRep::Integer(arc_ag.agent_id),
            PyRep::Integer(14_616),
        ],
        &kw,
    )
    .await
    .expect("dual-row Epic Arc final completion succeeds");
    assert_eq!(
        agent_action_info(&comp_rep).dict_get("state"),
        Some(&PyRep::String("Completed".into()))
    );
    ctx.db.with_snapshot(|snap| {
        let states = load_epic_arc_states(snap, char_id);
        assert_eq!(
            states.len(),
            1,
            "DoAction(6) must coalesce duplicate legacy+canonical rows into 1 entry"
        );
        assert_eq!(states[0].epic_arc_id, arc_id);
        assert_eq!(states[0].completed_missions.len(), req_count);
        assert!(states[0].completed_at_unix.is_some());
        assert!(states[0].cooldown_until_unix.is_some());
    });
    let has_epic_cd = handle_extended(
        &ctx,
        &mut sess,
        "epicArcStatus",
        "AgentHasEpicMissionsForCharacter",
        &[PyRep::Integer(arc_ag.agent_id)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(has_epic_cd, PyRep::Bool(false));
    let cd_offer_err = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(1), PyRep::Integer(arc_ag.agent_id)],
        &kw,
    )
    .await
    .expect_err("completed coalesced Epic Arc must enforce 90-day cooldown");
    assert_eq!(cd_offer_err.code, "EpicArcOnCooldown");

    // B. Post-cooldown restart clears BOTH legacy and canonical rows so stale cooldowns/missions
    //    cannot linger in unmerged sibling entries.
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        save_epic_arc_states(
            snap,
            char_id,
            &[
                EpicArcStateEntry {
                    epic_arc_id: 2,
                    agent_id: arc_ag.agent_id,
                    faction_id: 500_001,
                    chapter: 3,
                    completed_missions: vec![14_603],
                    chosen_branch: Some("LegacyBranch".into()),
                    completed_at_unix: Some(now - 8_000_000),
                    cooldown_until_unix: Some(now - 100),
                },
                EpicArcStateEntry {
                    epic_arc_id: arc_id,
                    agent_id: arc_ag.agent_id,
                    faction_id: 500_001,
                    chapter: 3,
                    completed_missions: vec![14_616],
                    chosen_branch: Some("CanonicalBranch".into()),
                    completed_at_unix: Some(now - 7_900_000),
                    cooldown_until_unix: Some(now - 50),
                },
            ],
        );
        mission_fixture::insert(
            snap,
            make_timed_mission(
                14_603,
                char_id,
                arc_ag.agent_id,
                sys_id,
                "Accepted",
                None,
                now + 86_400,
                Some(now + 86_400),
            )
            .origin_station_id(Some(st_id)),
        );
    });
    let has_epic_ready = handle_extended(
        &ctx,
        &mut sess,
        "epicArcStatus",
        "AgentHasEpicMissionsForCharacter",
        &[PyRep::Integer(arc_ag.agent_id)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(has_epic_ready, PyRep::Bool(true));
    let restart_comp = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[
            PyRep::Integer(6),
            PyRep::Integer(arc_ag.agent_id),
            PyRep::Integer(14_603),
        ],
        &kw,
    )
    .await
    .expect("post-cooldown restart mission 1 completes");
    assert_eq!(
        agent_action_info(&restart_comp).dict_get("state"),
        Some(&PyRep::String("Completed".into()))
    );
    ctx.db.with_snapshot(|snap| {
        let states = load_epic_arc_states(snap, char_id);
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].epic_arc_id, arc_id);
        assert_eq!(states[0].completed_missions, vec![14_603]);
        assert_eq!(states[0].completed_at_unix, None);
        assert_eq!(states[0].cooldown_until_unix, None);
        assert_eq!(states[0].chosen_branch, None);
        assert_eq!(states[0].chapter, 1);
    });
    let next_offer = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(1), PyRep::Integer(arc_ag.agent_id)],
        &kw,
    )
    .await
    .expect("restarted Epic Arc remains offerable after clearing stale sibling rows");
    assert_eq!(
        agent_action_info(&next_offer).dict_get("missionID"),
        Some(&PyRep::Integer(14_616))
    );

    // C. DoAction(18/19) branching merges dual entries into one canonical row without duplicates.
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        save_epic_arc_states(
            snap,
            char_id,
            &[
                EpicArcStateEntry {
                    epic_arc_id: 2,
                    agent_id: arc_ag.agent_id,
                    faction_id: 500_001,
                    chapter: 1,
                    completed_missions: vec![14_603],
                    chosen_branch: None,
                    completed_at_unix: None,
                    cooldown_until_unix: None,
                },
                EpicArcStateEntry {
                    epic_arc_id: arc_id,
                    agent_id: arc_ag.agent_id,
                    faction_id: 500_001,
                    chapter: 2,
                    completed_missions: vec![14_616],
                    chosen_branch: None,
                    completed_at_unix: None,
                    cooldown_until_unix: None,
                },
            ],
        );
    });
    let branch_rep = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[
            PyRep::Integer(18),
            PyRep::Integer(arc_ag.agent_id),
            PyRep::String("Caldari".into()),
        ],
        &kw,
    )
    .await
    .expect("Epic Arc Yes/No branching succeeds on dual entries");
    assert_eq!(
        branch_rep.dict_get("chosenBranch").and_then(PyRep::as_str),
        Some("Caldari")
    );
    ctx.db.with_snapshot(|snap| {
        let states = load_epic_arc_states(snap, char_id);
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].epic_arc_id, arc_id);
        assert_eq!(states[0].chosen_branch.as_deref(), Some("Caldari"));
        assert!(states[0].completed_missions.contains(&14_603));
        assert!(states[0].completed_missions.contains(&14_616));
    });

    // D. GetMyEpicArcStatus merges an empty legacy row + populated canonical row without emitting
    //    a synthetic mission_id=0 placeholder entry alongside real missions.
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        save_epic_arc_states(
            snap,
            char_id,
            &[
                EpicArcStateEntry {
                    epic_arc_id: 2,
                    agent_id: arc_ag.agent_id,
                    faction_id: 500_001,
                    chapter: 1,
                    completed_missions: Vec::new(),
                    chosen_branch: Some("LegacyBranchChoice".into()),
                    completed_at_unix: None,
                    cooldown_until_unix: None,
                },
                EpicArcStateEntry {
                    epic_arc_id: arc_id,
                    agent_id: arc_ag.agent_id,
                    faction_id: 500_001,
                    chapter: 2,
                    completed_missions: vec![14_603],
                    chosen_branch: None,
                    completed_at_unix: None,
                    cooldown_until_unix: None,
                },
            ],
        );
    });
    let status_rep = handle_extended(
        &ctx,
        &mut sess,
        "agentMgr",
        "GetMyEpicArcStatus",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    let PyRep::Dict(status_arcs) = status_rep else {
        panic!("expected Dict from GetMyEpicArcStatus");
    };
    assert_eq!(status_arcs.len(), 1);
    let (_, PyRep::Dict(status_missions)) = status_arcs
        .iter()
        .find(|(k, _)| k.as_i64() == Some(i64::from(arc_id)))
        .expect("coalesced canonical arc key in GetMyEpicArcStatus")
    else {
        panic!("expected mission Dict under canonical arc key");
    };
    assert_eq!(
        status_missions.len(),
        1,
        "must not emit synthetic mission_id=0 placeholder alongside completed 14_603: {status_missions:?}"
    );
    assert_eq!(status_missions[0].0.as_i64(), Some(14_603));
    assert_eq!(
        status_missions[0]
            .1
            .dict_get("chosenBranch")
            .and_then(PyRep::as_str),
        Some("LegacyBranchChoice")
    );
    assert_eq!(status_missions[0].1.dict_get("chapter"), Some(&PyRep::Integer(2)));

    // E. Active legacy row + expired completed canonical row drops the stale completed canonical
    //    row so offer filtering & status reflect the active legacy progress, and post-cooldown
    //    branching clears prior expired completion metadata before saving 1 canonical row.
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        save_epic_arc_states(
            snap,
            char_id,
            &[
                EpicArcStateEntry {
                    epic_arc_id: 2,
                    agent_id: arc_ag.agent_id,
                    faction_id: 500_001,
                    chapter: 1,
                    completed_missions: vec![14_603],
                    chosen_branch: None,
                    completed_at_unix: None,
                    cooldown_until_unix: None,
                },
                EpicArcStateEntry {
                    epic_arc_id: arc_id,
                    agent_id: arc_ag.agent_id,
                    faction_id: 500_001,
                    chapter: 3,
                    completed_missions: vec![14_603, 14_616],
                    chosen_branch: Some("OldBranch".into()),
                    completed_at_unix: Some(now - 8_000_000),
                    cooldown_until_unix: Some(now - 100),
                },
            ],
        );
    });
    let active_legacy_offer = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(1), PyRep::Integer(arc_ag.agent_id)],
        &kw,
    )
    .await
    .expect("active legacy row keeps 14_603 excluded and offers 14_616 despite expired canonical row");
    assert_eq!(
        agent_action_info(&active_legacy_offer).dict_get("missionID"),
        Some(&PyRep::Integer(14_616))
    );
    let active_legacy_status = handle_extended(
        &ctx,
        &mut sess,
        "agentMgr",
        "GetMyEpicArcStatus",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    let PyRep::Dict(al_arcs) = active_legacy_status else {
        panic!("expected Dict from GetMyEpicArcStatus");
    };
    let (_, PyRep::Dict(al_missions)) = al_arcs
        .iter()
        .find(|(k, _)| k.as_i64() == Some(i64::from(arc_id)))
        .expect("arc_id present in GetMyEpicArcStatus")
    else {
        panic!("expected mission Dict");
    };
    assert!(al_missions.iter().any(|(k, v)| {
        k.as_i64() == Some(14_603) && v.dict_get("state").and_then(PyRep::as_str) == Some("Active")
    }));

    // Post-cooldown branching clears stale expired completion state across dual entries, and
    // GetReplayTimestamp reads active cooldowns from coalesced Epic Arc entries.
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        save_epic_arc_states(
            snap,
            char_id,
            &[
                EpicArcStateEntry {
                    epic_arc_id: 2,
                    agent_id: arc_ag.agent_id,
                    faction_id: 500_001,
                    chapter: 3,
                    completed_missions: vec![14_603],
                    chosen_branch: None,
                    completed_at_unix: Some(now - 8_000_000),
                    cooldown_until_unix: Some(now - 100),
                },
                EpicArcStateEntry {
                    epic_arc_id: arc_id,
                    agent_id: arc_ag.agent_id,
                    faction_id: 500_001,
                    chapter: 3,
                    completed_missions: vec![14_616],
                    chosen_branch: None,
                    completed_at_unix: Some(now - 7_900_000),
                    cooldown_until_unix: Some(now - 50),
                },
            ],
        );
    });
    let _ = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[
            PyRep::Integer(19),
            PyRep::Integer(arc_ag.agent_id),
            PyRep::String("RestartedBranch".into()),
        ],
        &kw,
    )
    .await
    .expect("post-cooldown branching succeeds");
    ctx.db.with_snapshot(|snap| {
        let states = load_epic_arc_states(snap, char_id);
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].epic_arc_id, arc_id);
        assert_eq!(states[0].chapter, 2);
        assert_eq!(states[0].chosen_branch.as_deref(), Some("RestartedBranch"));
        assert!(states[0].completed_missions.is_empty());
        assert_eq!(states[0].completed_at_unix, None);
        assert_eq!(states[0].cooldown_until_unix, None);
    });

    // Coalesced GetReplayTimestamp returns active cooldown even across split agent IDs in same arc.
    let other_caldari_arc_ag = ctx
        .sde
        .agents
        .values()
        .filter(|a| {
            a.agent_type_id == AGENT_TYPE_EPIC_ARC
                && a.agent_id != arc_ag.agent_id
                && resolve_epic_arc_id_for_agent(&ctx, a.agent_id).0 == arc_id
        })
        .min_by_key(|a| a.agent_id)
        .map(|a| a.agent_id)
        .unwrap_or(arc_ag.agent_id);
    let cd_until = now + 5_000;
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        save_epic_arc_states(
            snap,
            char_id,
            &[
                EpicArcStateEntry {
                    epic_arc_id: 2,
                    agent_id: arc_ag.agent_id,
                    faction_id: 500_001,
                    chapter: 3,
                    completed_missions: vec![14_603],
                    chosen_branch: None,
                    completed_at_unix: Some(now - 10),
                    cooldown_until_unix: Some(cd_until),
                },
                EpicArcStateEntry {
                    epic_arc_id: arc_id,
                    agent_id: other_caldari_arc_ag,
                    faction_id: 500_001,
                    chapter: 3,
                    completed_missions: vec![14_616],
                    chosen_branch: None,
                    completed_at_unix: None,
                    cooldown_until_unix: None,
                },
            ],
        );
    });
    let bound_first = crate::router::BoundObjectEntry {
        bound_id: 901,
        session_id: sess.session_id,
        user_id: sess.user_id.unwrap_or(1),
        character_id: char_id,
        service: "agentMgr".into(),
        object_id: arc_ag.agent_id,
        oid_str: format!("N=1:{}", arc_ag.agent_id),
        ref_id: 901,
        is_simulated_stub: false,
    };
    let replay_ts = crate::services::agents_missions::agents_standings_arcs::handle_extended_with_bound(
        &ctx,
        &mut sess,
        Some(&bound_first),
        "agentMgr",
        "GetReplayTimestamp",
        &[PyRep::Integer(char_id)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    let expected_ft = (cd_until as i64) * 10_000_000 + 116_444_736_000_000_000;
    assert_eq!(replay_ts, PyRep::Integer(expected_ft));

    // F. Completing an accepted mission while an active 90-day cooldown is present across coalesced
    //    dual rows (or multi-agent pre-accepted missions) must preserve cooldown_until_unix,
    //    completed_at_unix, and chosen_branch, reject subsequent offers/branching with
    //    EpicArcOnCooldown, and prune any older expired completed sibling rows.
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        save_epic_arc_states(
            snap,
            char_id,
            &[
                EpicArcStateEntry {
                    epic_arc_id: 2,
                    agent_id: arc_ag.agent_id,
                    faction_id: 500_001,
                    chapter: 3,
                    completed_missions: vec![14_603],
                    chosen_branch: Some("ActiveCooldownBranch".into()),
                    completed_at_unix: Some(now - 10),
                    cooldown_until_unix: Some(cd_until),
                },
                EpicArcStateEntry {
                    epic_arc_id: arc_id,
                    agent_id: other_caldari_arc_ag,
                    faction_id: 500_001,
                    chapter: 3,
                    completed_missions: vec![14_616],
                    chosen_branch: Some("StaleExpiredBranch".into()),
                    completed_at_unix: Some(now - 8_000_000),
                    cooldown_until_unix: Some(now - 100),
                },
            ],
        );
        mission_fixture::insert(
            snap,
            make_timed_mission(
                14_616,
                char_id,
                other_caldari_arc_ag,
                sys_id,
                "Accepted",
                None,
                now + 86_400,
                Some(now + 86_400),
            )
            .origin_station_id(Some(st_id)),
        );
    });
    let mut sess_other = char_session(
        char_id,
        ctx.sde.agents[&other_caldari_arc_ag].solar_system_id,
        ctx.sde.agents[&other_caldari_arc_ag].station_id,
    );
    let cd_comp = call_agent_mgr(
        &ctx,
        &mut sess_other,
        "DoAction",
        &[
            PyRep::Integer(6),
            PyRep::Integer(other_caldari_arc_ag),
            PyRep::Integer(14_616),
        ],
        &kw,
    )
    .await
    .expect("completing already-accepted mission during active cooldown succeeds");
    assert_eq!(
        agent_action_info(&cd_comp).dict_get("state"),
        Some(&PyRep::String("Completed".into()))
    );
    ctx.db.with_snapshot(|snap| {
        let states = load_epic_arc_states(snap, char_id);
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].epic_arc_id, arc_id);
        assert_eq!(states[0].completed_at_unix, Some(now - 10));
        assert_eq!(states[0].cooldown_until_unix, Some(cd_until));
        assert_eq!(
            states[0].chosen_branch.as_deref(),
            Some("ActiveCooldownBranch")
        );
        assert_eq!(states[0].completed_missions, vec![14_603, 14_616]);
    });
    let branch_cd_err = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[
            PyRep::Integer(18),
            PyRep::Integer(arc_ag.agent_id),
            PyRep::String("ShouldNotOverwrite".into()),
        ],
        &kw,
    )
    .await
    .expect_err("branching during active cooldown must reject with EpicArcOnCooldown");
    assert_eq!(branch_cd_err.code, "EpicArcOnCooldown");
    for offer_action in [1_i64, 2_i64] {
        let reoffer_cd_err = call_agent_mgr(
            &ctx,
            &mut sess,
            "DoAction",
            &[PyRep::Integer(offer_action), PyRep::Integer(arc_ag.agent_id)],
            &kw,
        )
        .await
        .expect_err("DoAction(1/2) must still enforce preserved active cooldown");
        assert_eq!(reoffer_cd_err.code, "EpicArcOnCooldown");
    }

    // Multi-agent pre-accepted second mission must not wipe or reset the freshly set 90-day cooldown.
    let mut multi_legacy = vec![14_603_u32];
    for offset in 1..req_count.saturating_sub(1) {
        multi_legacy.push(90_300 + offset as u32);
    }
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        save_epic_arc_states(
            snap,
            char_id,
            &[EpicArcStateEntry {
                epic_arc_id: arc_id,
                agent_id: arc_ag.agent_id,
                faction_id: 500_001,
                chapter: 2,
                completed_missions: multi_legacy,
                chosen_branch: Some("MainBranch".into()),
                completed_at_unix: None,
                cooldown_until_unix: None,
            }],
        );
        mission_fixture::insert(
            snap,
            make_timed_mission(
                14_616,
                char_id,
                arc_ag.agent_id,
                sys_id,
                "Accepted",
                None,
                now + 86_400,
                Some(now + 86_400),
            )
            .origin_station_id(Some(st_id)),
        );
        mission_fixture::insert(
            snap,
            make_timed_mission(
                14_603,
                char_id,
                other_caldari_arc_ag,
                sys_id,
                "Accepted",
                None,
                now + 86_400,
                Some(now + 86_400),
            )
            .origin_station_id(Some(st_id)),
        );
    });
    call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[
            PyRep::Integer(6),
            PyRep::Integer(arc_ag.agent_id),
            PyRep::Integer(14_616),
        ],
        &kw,
    )
    .await
    .expect("first agent completes final mission and starts 90-day cooldown");
    call_agent_mgr(
        &ctx,
        &mut sess_other,
        "DoAction",
        &[
            PyRep::Integer(6),
            PyRep::Integer(other_caldari_arc_ag),
            PyRep::Integer(14_603),
        ],
        &kw,
    )
    .await
    .expect("second agent completes pre-accepted mission");
    ctx.db.with_snapshot(|snap| {
        let states = load_epic_arc_states(snap, char_id);
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].completed_at_unix, Some(now));
        assert_eq!(states[0].cooldown_until_unix, Some(now + 7_776_000));
        assert_eq!(states[0].chosen_branch.as_deref(), Some("MainBranch"));
    });
    let multi_reoffer_err = call_agent_mgr(
        &ctx,
        &mut sess,
        "DoAction",
        &[PyRep::Integer(1), PyRep::Integer(arc_ag.agent_id)],
        &kw,
    )
    .await
    .expect_err("multi-agent second completion must not wipe 90-day cooldown");
    assert_eq!(multi_reoffer_err.code, "EpicArcOnCooldown");
}
