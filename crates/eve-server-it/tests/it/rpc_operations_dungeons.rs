//! Comprehensive integration tests for Operations Manager (`operationsManager`)
//! and Dungeon Instance Cache (`dungeonInstanceCacheMgr`).

use crate::common;
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use eve_server::services::{fw_services, insurgency_services};
use std::collections::HashMap;

const P1: i64 = 90_000_001;

async fn select(
    ctx: &ServerContext,
    sid: u64,
    user: &str,
    pass: &str,
    char_id: i64,
) -> SessionState {
    let mut s = SessionState::new(sid);
    common::login_pilot(ctx, &mut s, user, pass).await;
    ctx.dispatch_rpc(
        &mut s,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(char_id)],
        &HashMap::new(),
        None,
    )
    .await
    .expect("SelectCharacterID");
    s
}

async fn rpc(
    ctx: &ServerContext,
    sess: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
) -> Result<PyRep, eve_proto::BridgeRpcError> {
    ctx.dispatch_rpc(sess, service, None, method, args, &HashMap::new(), None)
        .await
}

#[tokio::test]
async fn test_operations_tutorial_and_career_progression() {
    // parity: rpc:operationsManager.complete_category_for_character, rpc:operationsManager.get_active_category_id
    // parity: rpc:operationsManager.get_category_state, rpc:operationsManager.get_character_progress
    // parity: rpc:operationsManager.get_tutorial_state, rpc:operationsManager.has_skipped_tutorial
    // parity: rpc:operationsManager.is_category_complete, rpc:operationsManager.is_main_tutorial_finished
    eve_testkit::attest(&[
        "rpc:operationsManager.complete_category_for_character",
        "rpc:operationsManager.get_active_category_id",
        "rpc:operationsManager.get_category_state",
        "rpc:operationsManager.get_character_progress",
        "rpc:operationsManager.get_tutorial_state",
        "rpc:operationsManager.has_skipped_tutorial",
        "rpc:operationsManager.is_category_complete",
        "rpc:operationsManager.is_main_tutorial_finished",
    ]);
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let mut p1 = select(&ctx, 70_001, "demo", "demo-secret", P1).await;

    // 1. Tutorial state queries
    let tut_state = rpc(&ctx, &mut p1, "operationsManager", "get_tutorial_state", &[])
        .await
        .expect("get_tutorial_state");
    let PyRep::Dict(tut_dict) = tut_state else {
        panic!("expected Dict from get_tutorial_state");
    };
    let is_tut_active = tut_dict
        .iter()
        .find(|(k, _)| k.as_str() == Some("is_tutorial_active"))
        .map(|(_, v)| v);
    assert_eq!(is_tut_active, Some(&PyRep::Bool(false)));

    let has_skipped = rpc(&ctx, &mut p1, "operationsManager", "has_skipped_tutorial", &[])
        .await
        .expect("has_skipped_tutorial");
    assert_eq!(has_skipped, PyRep::Bool(false));

    let main_tut_finished = rpc(&ctx, &mut p1, "operationsManager", "is_main_tutorial_finished", &[])
        .await
        .expect("is_main_tutorial_finished");
    assert_eq!(main_tut_finished, PyRep::Bool(true));

    // 2. Category state checks
    let active_cat = rpc(&ctx, &mut p1, "operationsManager", "get_active_category_id", &[])
        .await
        .expect("get_active_category_id");
    assert_eq!(active_cat, PyRep::None);

    let cat_id = 31;
    let is_comp_initial = rpc(
        &ctx,
        &mut p1,
        "operationsManager",
        "is_category_complete",
        &[PyRep::Integer(cat_id)],
    )
    .await
    .expect("is_category_complete initial");
    assert_eq!(is_comp_initial, PyRep::Bool(false));

    let state_avail = rpc(
        &ctx,
        &mut p1,
        "operationsManager",
        "get_category_state",
        &[PyRep::Integer(cat_id)],
    )
    .await
    .expect("get_category_state initial");
    assert_eq!(state_avail, PyRep::Integer(1)); // AVAILABLE = 1

    // 3. Complete category requires completing SDE operation 157 in category 31 first
    let inc_err = rpc(&ctx, &mut p1, "operationsManager", "complete_category_for_character", &[PyRep::Integer(P1), PyRep::Integer(cat_id)]).await.unwrap_err();
    assert_eq!(inc_err.code, "OperationCategoryIncomplete"); // rpc-lint: allow error code assertion
    rpc(&ctx, &mut p1, "operationsManager", "activate_operation_in_solar_system", &[PyRep::Integer(157), PyRep::Integer(30_000_142), PyRep::Integer(cat_id)]).await.unwrap();
    eve_server::services::operations_manager_helpers::record_server_operation_event(&ctx, P1, "dockInStation", &[], 1);
    eve_server::services::operations_manager_helpers::record_server_operation_event(&ctx, P1, "shipBoarded", &[], 1);
    let mut ed_346 = HashMap::new();
    ed_346.insert("extra_data".into(), PyRep::Dict(vec![(PyRep::String("contentPieceType".into()), PyRep::Integer(18))]));
    ctx.dispatch_rpc(&mut p1, "operationsManager", None, "process_client_event", &[PyRep::String("client_agencyContentExpanded".into())], &ed_346, None).await.unwrap();

    let comp_res = rpc(
        &ctx,
        &mut p1,
        "operationsManager",
        "complete_category_for_character",
        &[PyRep::Integer(P1), PyRep::Integer(cat_id)],
    )
    .await
    .expect("complete_category_for_character");
    assert_eq!(comp_res, PyRep::Bool(true));

    let notifs = ctx.drain_notifications_for_char(P1);
    assert!(notifs.iter().any(|n| n.event == "OnOperationCategoryCompleted"));

    // 4. Verify category completed and progress updated
    let is_comp_after = rpc(
        &ctx,
        &mut p1,
        "operationsManager",
        "is_category_complete",
        &[PyRep::Integer(cat_id)],
    )
    .await
    .expect("is_category_complete after");
    assert_eq!(is_comp_after, PyRep::Bool(true));

    let state_comp = rpc(
        &ctx,
        &mut p1,
        "operationsManager",
        "get_category_state",
        &[PyRep::Integer(cat_id)],
    )
    .await
    .expect("get_category_state after");
    assert_eq!(state_comp, PyRep::Integer(3)); // COMPLETE = 3

    let progress = rpc(&ctx, &mut p1, "operationsManager", "get_character_progress", &[])
        .await
        .expect("get_character_progress");
    let PyRep::Dict(prog_dict) = progress else {
        panic!("expected Dict from get_character_progress");
    };
    let cat_prog = prog_dict
        .iter()
        .find(|(k, _)| k.as_i64() == Some(cat_id))
        .map(|(_, v)| v);
    assert_eq!(cat_prog, Some(&PyRep::Integer(100)));
}

#[tokio::test]
async fn test_operations_tasks_operations_and_telemetry() {
    // parity: rpc:operationsManager.activate_operation_in_solar_system, rpc:operationsManager.block_task
    // parity: rpc:operationsManager.get_mission_avoidance_systems, rpc:operationsManager.get_operations_completed_at_least_once
    // parity: rpc:operationsManager.process_client_event, rpc:operationsManager.skip_task
    // parity: rpc:operationsManager.start_site, rpc:operationsManager.unblock_task
    // parity: rpc:survey.ClaimSurveyRewards, rpc:survey.GetActiveSurveyID, rpc:survey.PerformSurveyChecks
    eve_testkit::attest(&[
        "rpc:operationsManager.activate_operation_in_solar_system",
        "rpc:operationsManager.block_task",
        "rpc:operationsManager.get_mission_avoidance_systems",
        "rpc:operationsManager.get_operations_completed_at_least_once",
        "rpc:operationsManager.process_client_event",
        "rpc:operationsManager.skip_task",
        "rpc:operationsManager.start_site",
        "rpc:operationsManager.unblock_task",
        "rpc:survey.ClaimSurveyRewards",
        "rpc:survey.GetActiveSurveyID",
        "rpc:survey.PerformSurveyChecks",
    ]);
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let mut p1 = select(&ctx, 70_002, "demo", "demo-secret", P1).await;

    // 1. Initial avoidance systems and completed operations
    let avoid = rpc(&ctx, &mut p1, "operationsManager", "get_mission_avoidance_systems", &[])
        .await
        .expect("get_mission_avoidance_systems");
    assert!(matches!(avoid, PyRep::List(_)));

    let completed_ops = rpc(
        &ctx,
        &mut p1,
        "operationsManager",
        "get_operations_completed_at_least_once",
        &[],
    )
    .await
    .expect("get_operations_completed_at_least_once");
    assert!(matches!(completed_ops, PyRep::List(_)));

    // 2. Activate SDE operation 157 (category 31, tasks [344, 345, 346])
    let op_id = 157;
    let act_op = rpc(
        &ctx,
        &mut p1,
        "operationsManager",
        "activate_operation_in_solar_system",
        &[PyRep::Integer(op_id)],
    )
    .await
    .expect("activate_operation_in_solar_system");
    assert_eq!(act_op, PyRep::Bool(true));

    let notifs = ctx.drain_notifications_for_char(P1);
    let cat_ev = notifs.iter().find(|n| n.event == "OnOperationCategoryChanged").expect("OnOperationCategoryChanged");
    assert_eq!(cat_ev.args.len(), 2, "OnOperationCategoryChanged must have 2 arguments");
    assert_eq!(cat_ev.args[1], PyRep::Integer(op_id));
    let cat_id = cat_ev.args[0].as_i64().unwrap_or(31);

    // 3. Block and unblock task 344 with 3 positional arguments (category_id, operation_id, task_id)
    let task_to_skip = 344;
    let blk = rpc(&ctx, &mut p1, "operationsManager", "block_task", &[PyRep::Integer(cat_id), PyRep::Integer(op_id), PyRep::Integer(task_to_skip)]).await.expect("block_task");
    assert_eq!(blk, PyRep::Bool(true));
    let unblk = rpc(&ctx, &mut p1, "operationsManager", "unblock_task", &[PyRep::Integer(cat_id), PyRep::Integer(op_id), PyRep::Integer(task_to_skip)]).await.expect("unblock_task");
    assert_eq!(unblk, PyRep::Bool(true));

    // 4. Skip skippable SDE task 344 with 3 positional arguments (category_id, operation_id, task_id)
    let skip = rpc(&ctx, &mut p1, "operationsManager", "skip_task", &[PyRep::Integer(cat_id), PyRep::Integer(op_id), PyRep::Integer(task_to_skip)]).await.expect("skip_task");
    assert_eq!(skip, PyRep::Bool(true));

    let notifs_skip = ctx.drain_notifications_for_char(P1);
    let skip_ev = notifs_skip.iter().find(|n| n.event == "OnOperationTaskCompleted").expect("OnOperationTaskCompleted");
    assert_eq!(skip_ev.args, vec![PyRep::Integer(cat_id), PyRep::Integer(op_id), PyRep::Integer(task_to_skip)]);

    // Progress computed from actual operation task count (1 of 3 tasks in SDE op 157 finished = 33%)
    let mid_prog = rpc(&ctx, &mut p1, "operationsManager", "get_character_progress", &[]).await.expect("get_character_progress mid");
    let PyRep::Dict(mid_entries) = mid_prog else { panic!("expected Dict") };
    let op_prog = mid_entries.iter().find(|(k, _)| k.as_i64() == Some(op_id)).map(|(_, v)| v);
    assert_eq!(op_prog, Some(&PyRep::Integer(33)), "Active operation progress must be computed from actual task counts (1 of 3 tasks = 33%)");

    // Verify task-to-operation resolution from SDE task definition when op_id is omitted (not task_id / 10 which would be 34)
    let p2_char: i64 = 90_000_002;
    let mut p2 = select(&ctx, 70_004, "other", "other-secret", p2_char).await;
    rpc(&ctx, &mut p2, "operationsManager", "activate_operation_in_solar_system", &[PyRep::Integer(op_id)]).await.expect("activate 157 on p2");
    rpc(&ctx, &mut p2, "operationsManager", "skip_task", &[PyRep::Integer(task_to_skip)]).await.expect("skip_task single arg");
    let p2_notifs = ctx.drain_notifications_for_char(p2_char);
    let p2_skip_ev = p2_notifs.iter().find(|n| n.event == "OnOperationTaskCompleted").expect("OnOperationTaskCompleted");
    assert_eq!(p2_skip_ev.args[1], PyRep::Integer(op_id), "op_id must resolve to 157 via SDE task mapping, not 34 via task_id / 10");

    // 5. Start site (must be a valid SDE dungeon or operation site ID)
    p1.station_id = None;
    p1.structure_id = None;
    ctx.db.with_mut_snapshot(|s| {
        if let Some(c) = s.characters.get_mut(&P1) {
            c.station_id = None;
            c.structure_id = None;
        }
    });
    assert!(rpc(&ctx, &mut p1, "operationsManager", "start_site", &[PyRep::Integer(999_999_999)]).await.is_err(), "start_site must reject non-existent dungeon IDs");
    let start = rpc(&ctx, &mut p1, "operationsManager", "start_site", &[PyRep::Integer(4087)]).await.expect("start_site");
    assert_eq!(start, PyRep::Bool(true));

    // 6. Process server/client event: blocked task does not transition; unblocked task transitions and updates progress
    let task_id = 345;
    let blocked_tid = 346;
    let _ = ctx.drain_notifications_for_char(P1);
    rpc(&ctx, &mut p1, "operationsManager", "block_task", &[PyRep::Integer(cat_id), PyRep::Integer(op_id), PyRep::Integer(task_id)]).await.expect("block 345");
    eve_server::services::operations_manager_helpers::record_server_operation_event(&ctx, P1, "shipBoarded", &[], 1);
    assert!(
        ctx.drain_notifications_for_char(P1).iter().all(|n| n.event != "OnOperationTaskCompleted"),
        "blocked task must not complete on server event"
    );
    rpc(&ctx, &mut p1, "operationsManager", "unblock_task", &[PyRep::Integer(cat_id), PyRep::Integer(op_id), PyRep::Integer(task_id)]).await.expect("unblock 345");
    eve_server::services::operations_manager_helpers::record_server_operation_event(&ctx, P1, "shipBoarded", &[], 1);
    let notifs_done = ctx.drain_notifications_for_char(P1);
    let done_ev = notifs_done.iter().find(|n| n.event == "OnOperationTaskCompleted").expect("OnOperationTaskCompleted");
    assert_eq!(done_ev.args, vec![PyRep::Integer(cat_id), PyRep::Integer(op_id), PyRep::Integer(task_id)]);
    rpc(&ctx, &mut p1, "operationsManager", "block_task", &[PyRep::Integer(cat_id), PyRep::Integer(op_id), PyRep::Integer(blocked_tid)]).await.expect("block 346");
    let prog = rpc(&ctx, &mut p1, "operationsManager", "get_character_progress", &[]).await.expect("get_character_progress");
    let PyRep::Dict(prog_entries) = prog else { panic!("expected Dict") };
    assert!(prog_entries.contains(&(PyRep::Integer(task_id), PyRep::Integer(100))));
    assert!(prog_entries.contains(&(PyRep::Integer(task_to_skip), PyRep::Integer(100))));
    assert!(prog_entries.contains(&(PyRep::Integer(blocked_tid), PyRep::Integer(0))));
    assert!(prog_entries.contains(&(PyRep::Integer(op_id), PyRep::Integer(66))));

    // Re-dock P1 at home station before survey reward delivery
    let home_st = ctx.db.with_mut_snapshot(|s| {
        let ch = s.characters.get_mut(&P1).unwrap();
        ch.station_id = Some(ch.home_station_id);
        ch.home_station_id
    });
    p1.station_id = Some(home_st);

    // 7. Survey catalog & rewards: backed by SDE surveys.fsdbinary + GM/QA /survey schedule & completion
    let sde_surveys = ctx.sde.surveys().expect("sde surveys");
    assert!(sde_surveys.contains_key("28"), "SDE surveys.fsdbinary contains survey 28");
    assert_eq!(sde_surveys["28"]["name"], "12traits 2021");

    // SDE survey 28 (2021-04-08..2021-04-25 + 30d grace) is expired at current clock -> no active survey
    let checks_empty = rpc(&ctx, &mut p1, "survey", "PerformSurveyChecks", &[]).await.expect("PerformSurveyChecks empty");
    assert_eq!(checks_empty, PyRep::List(Vec::new()));
    assert_eq!(rpc(&ctx, &mut p1, "survey", "GetActiveSurveyID", &[]).await.expect("GetActiveSurveyID none"), PyRep::None);
    let expired_err = rpc(&ctx, &mut p1, "survey", "ClaimSurveyRewards", &[PyRep::Integer(28)]).await.expect_err("claiming expired SDE survey 28 must fail");
    assert_eq!(expired_err.code, "SurveyExpired");

    // Schedule an active survey with item_rewards and vgs_rewards via reachable GM/QA /survey slash command
    let saved_role = p1.role;
    p1.role |= eve_machonet::service_roles::ROLE_GMH | eve_machonet::service_roles::ROLE_QA;
    let sched_rep = rpc(
        &ctx,
        &mut p1,
        "publicQaToolsServer",
        "SlashCmd",
        &[PyRep::String("/survey schedule 2801 86400 34:1000,35:500 5003".into())],
    )
    .await
    .expect("schedule survey 2801 via /survey");
    assert_eq!(sched_rep.dict_get("surveyID"), Some(&PyRep::Integer(2801)));
    assert_eq!(sched_rep.dict_get("scheduled"), Some(&PyRep::Bool(true)));
    p1.role = saved_role;

    let checks = rpc(&ctx, &mut p1, "survey", "PerformSurveyChecks", &[]).await.expect("PerformSurveyChecks active");
    assert_eq!(checks, PyRep::List(vec![PyRep::Integer(2801)]));
    assert_eq!(rpc(&ctx, &mut p1, "survey", "GetActiveSurveyID", &[]).await.expect("GetActiveSurveyID 2801"), PyRep::Integer(2801));

    let (sp0, bal0, home_station_id, init_items) = ctx.db.with_snapshot(|s| {
        let ch = &s.characters[&P1];
        (ch.free_skill_points, ch.balance, ch.home_station_id, s.items.len())
    });

    // Claiming rewards before the survey is completed must be rejected with SurveyNotCompleted
    let uncompleted_err = rpc(&ctx, &mut p1, "survey", "ClaimSurveyRewards", &[])
        .await
        .expect_err("claiming uncompleted survey must fail");
    assert_eq!(uncompleted_err.code, "SurveyNotCompleted");
    assert!(
        ctx.drain_notifications_for_char(P1).iter().all(|n| n.event != "OnSurveyRewardsAvailable"),
        "OnSurveyRewardsAvailable must not fire before survey completion"
    );
    assert_eq!(ctx.db.with_snapshot(|s| s.items.len()), init_items, "uncompleted claim must not mint items");

    // Completing the survey via server/QA trigger marks completion and emits OnSurveyRewardsAvailable
    p1.role |= eve_machonet::service_roles::ROLE_GMH | eve_machonet::service_roles::ROLE_QA;
    let comp_rep = rpc(
        &ctx,
        &mut p1,
        "publicQaToolsServer",
        "SlashCmd",
        &[PyRep::String("/survey complete 2801".into())],
    )
    .await
    .expect("complete survey 2801 via /survey");
    assert_eq!(comp_rep.dict_get("completed"), Some(&PyRep::Bool(true)));
    p1.role = saved_role;

    let s1_notifs = ctx.drain_notifications_for_char(P1);
    let s1_ev = s1_notifs.iter().find(|n| n.event == "OnSurveyRewardsAvailable").expect("OnSurveyRewardsAvailable on completion");
    assert_eq!(s1_ev.args, vec![PyRep::Integer(2801)], "OnSurveyRewardsAvailable must have 1 argument [survey_id]");

    // ClaimSurveyRewards with 0 positional arguments delivers item_rewards into home station hangar
    let claimed = rpc(&ctx, &mut p1, "survey", "ClaimSurveyRewards", &[]).await.expect("Claim survey 2801 (0 args)");
    assert_eq!(claimed, PyRep::Bool(true));
    let dup_err = rpc(&ctx, &mut p1, "survey", "ClaimSurveyRewards", &[PyRep::Integer(2801)])
        .await
        .expect_err("duplicate claim must fail");
    assert_eq!(dup_err.code, "SurveyAlreadyClaimed");
    assert_eq!(rpc(&ctx, &mut p1, "survey", "GetActiveSurveyID", &[]).await.expect("GetActiveSurveyID after"), PyRep::None);

    ctx.db.with_snapshot(|s| {
        assert_eq!(s.characters[&P1].free_skill_points, sp0, "survey claim must not invent SP");
        assert_eq!(s.characters[&P1].balance, bal0, "survey claim must not invent ISK");
        assert!(
            !s.wallet_journal.iter().any(|j| j.character_id == P1 && j.entry_type == "MarketEscrow"),
            "survey claim must not write MarketEscrow wallet journal entries"
        );
        assert_eq!(s.items.len(), init_items + 2);
        assert!(s.items.values().any(|it| {
            it.owner_id == P1
                && it.location_id == home_station_id
                && it.flag == eve_db::InventoryFlag::Hangar
                && it.type_id == 34
                && it.quantity == 1_000
        }));
        assert!(s.items.values().any(|it| {
            it.owner_id == P1
                && it.location_id == home_station_id
                && it.flag == eve_db::InventoryFlag::Hangar
                && it.type_id == 35
                && it.quantity == 500
        }));
    });
}

#[tokio::test]
async fn test_dungeon_instance_cache_queries_and_counts() {
    // parity: rpc:dungeonInstanceCacheMgr.GetBulwarkMiningSiteCounts, rpc:dungeonInstanceCacheMgr.GetCombatAnomaliesCount
    // parity: rpc:dungeonInstanceCacheMgr.GetCombatAnomalyInstances, rpc:dungeonInstanceCacheMgr.GetFactionWarfareBattlefieldInstances
    // parity: rpc:dungeonInstanceCacheMgr.GetFactionWarfareInstances, rpc:dungeonInstanceCacheMgr.GetIceBeltInstances
    // parity: rpc:dungeonInstanceCacheMgr.GetIceBeltsCount, rpc:dungeonInstanceCacheMgr.GetOreAnomaliesCount
    // parity: rpc:dungeonInstanceCacheMgr.GetOreAnomaliesCountInRange, rpc:dungeonInstanceCacheMgr.GetPirateInsurgencyIceHeistInstances
    // parity: rpc:dungeonInstanceCacheMgr.GetPirateInsurgencyInstances, rpc:dungeonInstanceCacheMgr.GetSignatureInstances
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let mut p1 = select(&ctx, 70_003, "demo", "demo-secret", P1).await;
    let sys_id: u32 = 30_000_142; // Jita solar system
    p1.solar_system_id = Some(sys_id);

    // 1. Seed live FW battlefield instance & Pirate Insurgency sites
    let bf_id = fw_services::spawn_battlefield_site(&ctx, sys_id, 500001, "Caldari-Gallente Frontline Battlefield");
    assert!(bf_id > 0);

    let heist_id = insurgency_services::spawn_ice_heist(&ctx, sys_id);
    assert!(heist_id > 0);

    insurgency_services::with_insurgency_runtime(&ctx, |rt| {
        rt.insurgency_instances.push(insurgency_services::InsurgencySiteRecord {
            instance_id: 888_001,
            solar_system_id: sys_id,
            site_type: "MiningRaid".into(),
            name: "Guristas Mining Ambush".into(),
            corruption_reward: 15.0,
            completed: false,
        });
    });

    // 2. Query FW and Insurgency instances
    let fw_bf = rpc(&ctx, &mut p1, "dungeonInstanceCacheMgr", "GetFactionWarfareBattlefieldInstances", &[])
        .await
        .expect("GetFactionWarfareBattlefieldInstances");
    let PyRep::Dict(bf_by_sys) = fw_bf else {
        panic!("expected Dict from GetFactionWarfareBattlefieldInstances");
    };
    let Some((_, PyRep::List(bf_list))) = bf_by_sys.iter().find(|(k, _)| k.as_i64() == Some(sys_id as i64)) else {
        panic!("expected sys_id entry in GetFactionWarfareBattlefieldInstances");
    };
    assert!(bf_list.iter().any(|item| {
        item.dict_get("instanceID").and_then(|v| v.as_i64()) == Some(bf_id)
            && item.dict_get("dungeonID").is_some()
            && item.dict_get("dungeonNameID") == Some(&PyRep::Integer(0))
    }));

    let f_inst = rpc(&ctx, &mut p1, "dungeonInstanceCacheMgr", "GetFactionWarfareInstances", &[])
        .await
        .expect("GetFactionWarfareInstances");
    let PyRep::Dict(fw_outer) = f_inst else {
        panic!("expected Dict from GetFactionWarfareInstances");
    };
    let Some((_, PyRep::List(fw_items))) = fw_outer.iter().find(|(k, _)| k.as_i64() == Some(sys_id as i64)) else {
        panic!("expected sys_id entry in GetFactionWarfareInstances");
    };
    assert!(
        fw_items.iter().any(|item| {
            let Some(d_u32) = item
                .dict_get("dungeonID")
                .and_then(PyRep::as_i64)
                .and_then(|v| u32::try_from(v).ok())
            else {
                return false;
            };
            ctx.sde.dungeons.contains_key(&d_u32)
                && item.dict_get("instanceID").and_then(PyRep::as_i64) == Some(bf_id)
        }),
        "GetFactionWarfareInstances must include spawned battlefield instance {bf_id} under an SDE FW dungeon ID"
    );

    let p_ins = rpc(&ctx, &mut p1, "dungeonInstanceCacheMgr", "GetPirateInsurgencyInstances", &[])
        .await
        .expect("GetPirateInsurgencyInstances");
    let PyRep::Dict(ins_by_sys) = p_ins else {
        panic!("expected Dict from GetPirateInsurgencyInstances");
    };
    assert!(ins_by_sys.iter().any(|(_, v)| matches!(v, PyRep::List(list) if list.iter().any(|item| item.dict_get("instanceID").and_then(|v| v.as_i64()) == Some(888_001)))));

    let p_heist = rpc(&ctx, &mut p1, "dungeonInstanceCacheMgr", "GetPirateInsurgencyIceHeistInstances", &[])
        .await
        .expect("GetPirateInsurgencyIceHeistInstances");
    let PyRep::Dict(heist_by_sys) = p_heist else {
        panic!("expected Dict from GetPirateInsurgencyIceHeistInstances");
    };
    assert!(heist_by_sys.iter().any(|(_, v)| matches!(v, PyRep::List(list) if list.iter().any(|item| item.dict_get("instanceID").and_then(|v| v.as_i64()) == Some(heist_id)))));

    // 3. Combat anomalies: instances and count
    let combat_inst = rpc(&ctx, &mut p1, "dungeonInstanceCacheMgr", "GetCombatAnomalyInstances", &[])
        .await
        .expect("GetCombatAnomalyInstances");
    assert!(matches!(combat_inst, PyRep::Dict(_)));

    let combat_cnt = rpc(&ctx, &mut p1, "dungeonInstanceCacheMgr", "GetCombatAnomaliesCount", &[])
        .await
        .expect("GetCombatAnomaliesCount");
    let PyRep::Dict(c_map) = combat_cnt else {
        panic!("expected Dict from GetCombatAnomaliesCount");
    };
    let c_count = c_map
        .iter()
        .find(|(k, _)| k.as_i64() == Some(sys_id as i64))
        .and_then(|(_, v)| v.as_i64())
        .expect("sys_id in GetCombatAnomaliesCount");
    assert!(c_count >= 0);

    // 4. Ore anomalies: count and range (multi-system stargate BFS)
    let ore_cnt = rpc(&ctx, &mut p1, "dungeonInstanceCacheMgr", "GetOreAnomaliesCount", &[])
        .await
        .expect("GetOreAnomaliesCount");
    let PyRep::Dict(o_map) = ore_cnt else {
        panic!("expected Dict from GetOreAnomaliesCount");
    };
    let o_count = o_map
        .iter()
        .find(|(k, _)| k.as_i64() == Some(sys_id as i64))
        .and_then(|(_, v)| v.as_i64())
        .expect("sys_id in GetOreAnomaliesCount");
    assert!(o_count >= 0);

    let ore_range = rpc(
        &ctx,
        &mut p1,
        "dungeonInstanceCacheMgr",
        "GetOreAnomaliesCountInRange",
        &[PyRep::Integer(2)],
    )
    .await
    .expect("GetOreAnomaliesCountInRange");
    let PyRep::Dict(ore_map) = ore_range else {
        panic!("expected Dict from GetOreAnomaliesCountInRange");
    };
    assert!(
        ore_map.len() > 1,
        "GetOreAnomaliesCountInRange(2) from Jita must include neighbor solar systems"
    );
    assert!(ore_map.iter().any(|(k, v)| k.as_i64() == Some(sys_id as i64) && v.as_i64() == Some(o_count)));
    assert!(
        ore_map.iter().any(|(k, _)| k.as_i64() == Some(30_000_144)),
        "Perimeter (30000144, 1 jump from Jita) must be in GetOreAnomaliesCountInRange(2)"
    );
    assert!(
        ore_map.iter().any(|(k, v)| k.as_i64() != Some(sys_id as i64) && v.as_i64().unwrap_or(0) > 0),
        "R-DNG-RNG-01: unvisited 0.5-0.8 neighbors within 2 jumps of Jita must have SDE mining sites seeded by GetOreAnomaliesCountInRange(2)"
    );

    // 5. Ice belts: instances and count
    let ice_inst = rpc(&ctx, &mut p1, "dungeonInstanceCacheMgr", "GetIceBeltInstances", &[])
        .await
        .expect("GetIceBeltInstances");
    assert!(matches!(ice_inst, PyRep::Dict(_)));

    let ice_cnt = rpc(&ctx, &mut p1, "dungeonInstanceCacheMgr", "GetIceBeltsCount", &[])
        .await
        .expect("GetIceBeltsCount");
    let PyRep::Dict(i_map) = ice_cnt else {
        panic!("expected Dict from GetIceBeltsCount");
    };
    let i_count = i_map
        .iter()
        .find(|(k, _)| k.as_i64() == Some(sys_id as i64))
        .and_then(|(_, v)| v.as_i64())
        .expect("sys_id in GetIceBeltsCount");
    assert!(i_count >= 0);

    // 6. Signatures and Bulwark mining counts (archetype 81 / BulwarkMiningSite)
    let sigs = rpc(&ctx, &mut p1, "dungeonInstanceCacheMgr", "GetSignatureInstances", &[])
        .await
        .expect("GetSignatureInstances");
    assert!(matches!(sigs, PyRep::Dict(_)));

    let now_unix = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        snap.cosmic_anomalies
            .entry(sys_id)
            .or_default()
            .push(eve_db::CosmicAnomalyRecord {
                anomaly_id: "DNG-13469-1".into(),
                solar_system_id: sys_id,
                name: "Phased Field Deposit".into(),
                anomaly_type: "BulwarkMiningSite".into(),
                position: [0.0, 0.0, 0.0],
                signal_strength: 1.0,
                ore_types: Vec::new(),
                remaining_volume: 10_000.0,
                created_unix: now_unix,
                lifetime_seconds: 0,
                cleared: false,
            });
    });

    let bulwark = rpc(&ctx, &mut p1, "dungeonInstanceCacheMgr", "GetBulwarkMiningSiteCounts", &[])
        .await
        .expect("GetBulwarkMiningSiteCounts");
    let PyRep::Dict(bulwark_map) = bulwark else {
        panic!("expected Dict from GetBulwarkMiningSiteCounts");
    };
    assert!(
        bulwark_map.iter().any(|(k, v)| k.as_i64() == Some(sys_id as i64) && v.as_i64() == Some(1)),
        "GetBulwarkMiningSiteCounts must count active BulwarkMiningSite (archetype 81) in sys_id"
    );
}
