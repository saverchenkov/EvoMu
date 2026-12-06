//! Comprehensive integration tests for Project Discovery (`ProjectDiscovery`)
//! and Season Manager (`seasonManager`) services.

use crate::common;
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use eve_server::services::season_fsd::SeasonalChallengeDefExt;
use std::collections::HashMap;

const P1: i64 = 90_000_001;
const P2: i64 = 90_000_002;

async fn select(ctx: &ServerContext, sid: u64, user: &str, pass: &str, char_id: i64) -> SessionState {
    let mut s = SessionState::new(sid);
    common::login_pilot(ctx, &mut s, user, pass).await;
    ctx.dispatch_rpc(&mut s, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(char_id)], &HashMap::new(), None)
        .await
        .expect("SelectCharacterID");
    ctx.advance_secs(12);
    s
}

async fn rpc(ctx: &ServerContext, sess: &mut SessionState, service: &str, method: &str, args: &[PyRep]) -> Result<PyRep, eve_proto::BridgeRpcError> {
    ctx.dispatch_rpc(sess, service, None, method, args, &HashMap::new(), None).await
}

#[tokio::test]
async fn test_project_discovery_state_and_tasks() {
    // Exercises Project Discovery state, task indexing, and McGill polyseg project ID.
    // parity: rpc:ProjectDiscovery.fix_task_id, rpc:ProjectDiscovery.get_current_task_index
    // parity: rpc:ProjectDiscovery.get_player_state
    // parity: rpc:ProjectDiscovery.get_project_id
    eve_testkit::attest(&[
        "rpc:ProjectDiscovery.fix_task_id",
        "rpc:ProjectDiscovery.get_current_task_index",
        "rpc:ProjectDiscovery.get_player_state",
        "rpc:ProjectDiscovery.get_project_id",
    ]);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let mut p1 = select(&ctx, 61_001, "demo", "demo-secret", P1).await;

    // 1. get_project_id (`projectdiscovery/common/const.pyj`: `ACTIVE_PROJECT_ID = "mcgill-polyseg"`)
    let proj = rpc(&ctx, &mut p1, "ProjectDiscovery", "get_project_id", &[]).await.expect("get_project_id");
    assert_eq!(proj, PyRep::String("mcgill-polyseg".into()));

    // 2. get_player_state (`projectdiscovery/common/const.pyj`: `INITIAL_PLAYER_SCORE = 0.0`)
    let state = rpc(&ctx, &mut p1, "ProjectDiscovery", "get_player_state", &[]).await.expect("get_player_state");
    let PyRep::KeyVal(skv) = state else { panic!("expected KeyVal from get_player_state") };
    assert_eq!(skv.get("rank").and_then(|v| v.as_i64()), Some(1));
    assert_eq!(skv.get("score").and_then(|v| v.as_f64()), Some(0.0));
    assert_eq!(skv.get("accuracy").and_then(|v| v.as_f64()), Some(0.0));
    assert_eq!(skv.get("analysisKredits").and_then(|v| v.as_i64()), Some(0));
    assert_eq!(skv.get("finishedTutorial").and_then(|v| v.as_bool()), Some(false));
    assert_eq!(skv.get("totalXP").and_then(|v| v.as_f64()), Some(0.0));

    // 3. get_player_statistics (`INITIAL_PLAYER_SCORE = 0.0`)
    let stats = rpc(&ctx, &mut p1, "ProjectDiscovery", "get_player_statistics", &[]).await.expect("get_player_statistics");
    let PyRep::KeyVal(tkv) = stats else { panic!("expected KeyVal from get_player_statistics") };
    assert_eq!(tkv.get("tasks_submitted").and_then(|v| v.as_i64()), Some(0));
    assert_eq!(tkv.get("score").and_then(|v| v.as_f64()), Some(0.0));
    assert_eq!(tkv.get("accuracy").and_then(|v| v.as_f64()), Some(0.0));
    assert_eq!(tkv.get("project").and_then(|p| p.dict_get("score")).and_then(|v| v.as_f64()), Some(0.0));
    assert!(matches!(tkv.get("projects"), Some(PyRep::Dict(d)) if !d.is_empty()));
    assert!(matches!(tkv.get("project_list"), Some(PyRep::List(l)) if !l.is_empty()));

    // 4. get_total_needed_xp: unconfigured store returns default rank 1 threshold (500.0); persisted MMOS config in ProjectDiscoveryStore drives thresholds
    let needed_unseeded = rpc(&ctx, &mut p1, "ProjectDiscovery", "get_total_needed_xp", &[PyRep::Integer(1)]).await.expect("get_total_needed_xp unseeded");
    assert_eq!(needed_unseeded, PyRep::Real(500.0));
    ctx.db.with_mut_snapshot(|snap| {
        eve_server::services::project_discovery::configure_project_discovery_mmos(
            snap, 2_000.0, 250.0, 150.0, 75.0, 50,
        );
        eve_server::services::project_discovery::set_project_discovery_task_consensus(snap, 1, true);
    });
    let needed = rpc(&ctx, &mut p1, "ProjectDiscovery", "get_total_needed_xp", &[PyRep::Integer(1)]).await.expect("get_total_needed_xp");
    assert_eq!(needed, PyRep::Real(2000.0));
    let needed_r2 = rpc(&ctx, &mut p1, "ProjectDiscovery", "get_total_needed_xp", &[PyRep::Integer(2)]).await.expect("get_total_needed_xp r2");
    assert_eq!(needed_r2, PyRep::Real(4000.0));

    // 5. get_new_task
    let task = rpc(&ctx, &mut p1, "ProjectDiscovery", "get_new_task", &[]).await.expect("get_new_task");
    let PyRep::KeyVal(nkv) = task else { panic!("expected KeyVal from get_new_task") };
    assert_eq!(nkv.get("task_id").and_then(|v| v.as_str()), Some("task_1"));
    assert_eq!(nkv.get("taskId").and_then(|v| v.as_str()), Some("task_1"));
    assert_eq!(nkv.get("taskID").and_then(|v| v.as_str()), Some("task_1"));
    assert_eq!(nkv.get("task_number").and_then(|v| v.as_i64()), Some(1));

    // 6. get_current_task_index
    let idx = rpc(&ctx, &mut p1, "ProjectDiscovery", "get_current_task_index", &[]).await.expect("get_current_task_index");
    assert_eq!(idx, PyRep::Integer(1));

    // 7. get_data_from_url (rejects empty or unissued task URLs; persists fetch_count in ProjectDiscoveryStore)
    assert!(rpc(&ctx, &mut p1, "ProjectDiscovery", "get_data_from_url", &[PyRep::String("".into())]).await.is_err());
    assert!(rpc(&ctx, &mut p1, "ProjectDiscovery", "get_data_from_url", &[PyRep::String("https://projectdiscovery.eveonline.com/tasks/9999".into())]).await.is_err());
    let data = rpc(&ctx, &mut p1, "ProjectDiscovery", "get_data_from_url", &[PyRep::String("https://projectdiscovery.eveonline.com/tasks/1".into())]).await.expect("get_data_from_url");
    let PyRep::String(ref data_json) = data else { panic!("expected String from get_data_from_url") };
    let parsed_json: serde_json::Value = serde_json::from_str(data_json).expect("valid json");
    assert_eq!(parsed_json["task_id"], "task_1");
    assert_eq!(parsed_json["project_id"], "mcgill-polyseg");
    assert_eq!(parsed_json["samples"], 20);
    assert_eq!(parsed_json["fetch_count"], 1);
    let data2 = rpc(&ctx, &mut p1, "ProjectDiscovery", "get_data_from_url", &[PyRep::String("https://projectdiscovery.eveonline.com/tasks/1".into())]).await.expect("get_data_from_url 2");
    let parsed_json2: serde_json::Value = serde_json::from_str(data2.as_str().unwrap()).expect("valid json 2");
    assert_eq!(parsed_json2["fetch_count"], 2);

    // 8. fix_task_id (should fail without GM role)
    let non_gm_res = rpc(&ctx, &mut p1, "ProjectDiscovery", "fix_task_id", &[PyRep::String("custom_99".into())]).await;
    assert!(non_gm_res.is_err());

    // Grant GM role to session
    p1.role |= eve_machonet::service_roles::ROLE_GM_DEFAULT;

    let fixed = rpc(&ctx, &mut p1, "ProjectDiscovery", "fix_task_id", &[PyRep::String("custom_99".into())]).await.expect("fix_task_id");
    assert_eq!(fixed.dict_get("fixed").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(fixed.dict_get("task_id").and_then(|v| v.as_str()), Some("custom_99"));
    assert_eq!(rpc(&ctx, &mut p1, "ProjectDiscovery", "get_current_task_index", &[]).await.unwrap(), PyRep::Integer(99));

    // Reject non-positive or unparseable task ID
    let err_fix = rpc(&ctx, &mut p1, "ProjectDiscovery", "fix_task_id", &[PyRep::String("invalid".into())]).await;
    assert_eq!(err_fix.unwrap_err().code.to_ascii_lowercase(), "invalidtaskid");

    // Reset task index back to 1 for subsequent task_1 tests
    let fb = rpc(&ctx, &mut p1, "ProjectDiscovery", "fix_task_id", &[PyRep::String("task_1".into())]).await.expect("fix_task_id back");
    let PyRep::KeyVal(fb_kv) = fb else { panic!("expected KeyVal") };
    assert_eq!(fb_kv.get("current_task_index").and_then(|v| v.as_i64()), Some(1));
    assert_eq!(rpc(&ctx, &mut p1, "ProjectDiscovery", "get_current_task_index", &[]).await.expect("get_current_task_index back"), PyRep::Integer(1));

    // 9. new_training_task & 10. get_remaining_bonus_samples
    let train = rpc(&ctx, &mut p1, "ProjectDiscovery", "new_training_task", &[PyRep::Integer(3)]).await.expect("new_training_task");
    let PyRep::KeyVal(tr_kv) = train else { panic!("expected KeyVal from new_training_task") };
    assert_eq!(tr_kv.get("task_id").and_then(|v| v.as_str()), Some("eb4c6403-e878-43cf-a009-9c8c566ae90f"));
    assert_eq!(tr_kv.get("taskId").and_then(|v| v.as_str()), Some("eb4c6403-e878-43cf-a009-9c8c566ae90f"));
    assert!(tr_kv.get("solution").is_some());
    assert_eq!(rpc(&ctx, &mut p1, "ProjectDiscovery", "get_remaining_bonus_samples", &[]).await.expect("get_remaining_bonus_samples"), PyRep::Integer(20));

    // 11. post_classification negative checks (empty/whitespace string and empty list)
    assert_eq!(rpc(&ctx, &mut p1, "ProjectDiscovery", "post_classification", &[PyRep::String("task_1".into()), PyRep::String("   ".into())]).await.unwrap_err().code.to_ascii_lowercase(), "invalidclassification");
    assert_eq!(rpc(&ctx, &mut p1, "ProjectDiscovery", "post_classification", &[PyRep::String("task_1".into()), PyRep::List(vec![])]).await.unwrap_err().code.to_ascii_lowercase(), "invalidclassification");

    let state_pre = rpc(&ctx, &mut p1, "ProjectDiscovery", "get_player_state", &[]).await.expect("get_player_state pre");
    assert_eq!(state_pre.dict_get("experience").and_then(|v| v.as_f64()), Some(0.0));
    assert_eq!(rpc(&ctx, &mut p1, "ProjectDiscovery", "get_player_analysis_kredits", &[]).await.expect("get_player_analysis_kredits pre"), PyRep::Integer(0));

    // Valid post_classification (also verify ISK_Reward from const.pyj ISK_MULTIPLIERS = [500, 800, 1000] doubled by bonus sample)
    let box1 = PyRep::List(vec![PyRep::List(vec![
        PyRep::Tuple(vec![PyRep::Real(0.52), PyRep::Real(0.24)]),
        PyRep::Tuple(vec![PyRep::Real(0.76), PyRep::Real(0.24)]),
        PyRep::Tuple(vec![PyRep::Real(0.76), PyRep::Real(0.48)]),
        PyRep::Tuple(vec![PyRep::Real(0.52), PyRep::Real(0.48)]),
    ])]);
    let post = rpc(&ctx, &mut p1, "ProjectDiscovery", "post_classification", &[PyRep::String("task_1".into()), box1]).await.expect("post_classification");
    assert_eq!(post.dict_get("experience_reward").and_then(|v| v.as_f64()), Some(300.0));
    assert_eq!(post.dict_get("kredits_reward").and_then(|v| v.as_i64()), Some(50));
    assert_eq!(post.dict_get("ISK_Reward").and_then(|v| v.as_f64()), Some(2_000.0));
    let xp_notifs: Vec<_> = ctx.drain_notifications_for_char(P1).into_iter().filter(|n| n.event == "OnProjectDiscoveryExperience").collect();
    assert!(!xp_notifs.is_empty());
    assert_eq!(xp_notifs[0].args.len(), 1, "OnProjectDiscoveryExperience must emit 1 arg (total_xp)");

    assert_eq!(rpc(&ctx, &mut p1, "ProjectDiscovery", "get_player_analysis_kredits", &[]).await.expect("get_player_analysis_kredits post"), PyRep::Integer(50));
    assert!(eve_server::services::project_discovery::spend_analysis_kredits(&ctx, P1, 100).is_err());
    assert_eq!(eve_server::services::project_discovery::spend_analysis_kredits(&ctx, P1, 20).expect("spend AK"), 30);
    assert_eq!(rpc(&ctx, &mut p1, "ProjectDiscovery", "get_remaining_bonus_samples", &[]).await.expect("get_remaining_bonus_samples post"), PyRep::Integer(19));

    let stats_after = rpc(&ctx, &mut p1, "ProjectDiscovery", "get_player_statistics", &[]).await.expect("get_player_statistics after");
    let PyRep::KeyVal(after_kv) = stats_after else { panic!("expected KeyVal") };
    assert_eq!(after_kv.get("tasks_submitted").and_then(|v| v.as_i64()), Some(1));
    assert_eq!(after_kv.get("score").and_then(|v| v.as_f64()), Some(100.0));
    assert_eq!(after_kv.get("accuracy").and_then(|v| v.as_f64()), Some(1.0));
}

#[tokio::test]
async fn test_project_discovery_tutorial_and_rewards() {
    // parity: rpc:ProjectDiscovery.get_is_player_entitled_to_tutorial_reward
    // parity: rpc:ProjectDiscovery.get_player_analysis_kredits
    // parity: rpc:ProjectDiscovery.get_tutorial_completion_status
    // parity: rpc:ProjectDiscovery.get_tutorial_level
    // parity: rpc:ProjectDiscovery.increase_tutorial_level
    // parity: rpc:ProjectDiscovery.reset_tutorial
    // parity: rpc:ProjectDiscovery.skip_tutorial
    eve_testkit::attest(&[
        "rpc:ProjectDiscovery.get_is_player_entitled_to_tutorial_reward",
        "rpc:ProjectDiscovery.get_player_analysis_kredits",
        "rpc:ProjectDiscovery.get_tutorial_completion_status",
        "rpc:ProjectDiscovery.get_tutorial_level",
        "rpc:ProjectDiscovery.increase_tutorial_level",
        "rpc:ProjectDiscovery.reset_tutorial",
        "rpc:ProjectDiscovery.skip_tutorial",
    ]);

    let db_path = std::env::temp_dir().join(format!("evomu_pd_tut_{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&db_path);
    let ctx = ServerContext::with_repository(std::sync::Arc::new(eve_db::WorldRepository::open_sqlite(&db_path).expect("open_sqlite"))).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    ctx.db.with_mut_snapshot(|snap| *snap = eve_db::WorldRepository::with_demo_seed().with_snapshot(Clone::clone));

    // Fresh character skip test before any reward claim (R-BF3-01 / R-BF4-02)
    let mut p1 = select(&ctx, 61_001, "demo", "demo-secret", P1).await;
    assert_eq!(rpc(&ctx, &mut p1, "ProjectDiscovery", "get_is_player_entitled_to_tutorial_reward", &[]).await.expect("ent initial"), PyRep::Bool(false));
    assert_eq!(rpc(&ctx, &mut p1, "ProjectDiscovery", "give_tutorial_rewards", &[]).await.expect("rew initial"), PyRep::Bool(false));
    let _ = rpc(&ctx, &mut p1, "ProjectDiscovery", "skip_tutorial", &[]).await.expect("skip");
    let inc = rpc(&ctx, &mut p1, "ProjectDiscovery", "increase_tutorial_level", &[]).await.expect("inc");
    assert_eq!(inc.dict_get("tutorialLevel"), Some(&PyRep::Integer(6)));
    assert_eq!(rpc(&ctx, &mut p1, "ProjectDiscovery", "get_is_player_entitled_to_tutorial_reward", &[]).await.expect("ent"), PyRep::Bool(false));
    assert_eq!(rpc(&ctx, &mut p1, "ProjectDiscovery", "give_tutorial_rewards", &[]).await.expect("rew"), PyRep::Bool(false));
    let _ = rpc(&ctx, &mut p1, "ProjectDiscovery", "reset_tutorial", &[]).await.expect("reset");
    // Right after skip -> reset (at level 1), player is NOT entitled and cannot claim rewards!
    assert_eq!(rpc(&ctx, &mut p1, "ProjectDiscovery", "get_is_player_entitled_to_tutorial_reward", &[]).await.expect("ent rst"), PyRep::Bool(false));
    assert_eq!(rpc(&ctx, &mut p1, "ProjectDiscovery", "give_tutorial_rewards", &[]).await.expect("rew rst"), PyRep::Bool(false));

    let mut p2 = select(&ctx, 61_002, "other", "other-secret", P2).await;

    // 1. get_maximum_bonus_samples & 2. get_player_analysis_kredits
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "get_maximum_bonus_samples", &[]).await.expect("get_maximum_bonus_samples"), PyRep::Integer(10));
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "get_player_analysis_kredits", &[]).await.expect("get_player_analysis_kredits"), PyRep::Integer(0));

    // 3. get_tutorial_completion_status & 4. get_is_player_entitled_to_tutorial_reward (false at level 1)
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "get_tutorial_completion_status", &[]).await.expect("get_tutorial_completion_status"), PyRep::Bool(false));
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "get_is_player_entitled_to_tutorial_reward", &[]).await.expect("ent lvl 1"), PyRep::Bool(false));
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "get_tutorial_level", &[]).await.expect("get_tutorial_level"), PyRep::Integer(1));

    // 6. increase_tutorial_level to level 2 — still incomplete and not entitled to tutorial reward
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "increase_tutorial_level", &[]).await.expect("inc lvl 2").dict_get("tutorialLevel"), Some(&PyRep::Integer(2)));
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "get_tutorial_completion_status", &[]).await.expect("comp lvl 2"), PyRep::Bool(false));
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "get_is_player_entitled_to_tutorial_reward", &[]).await.expect("ent lvl 2"), PyRep::Bool(false));
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "give_tutorial_rewards", &[]).await.expect("rew lvl 2"), PyRep::Bool(false));

    // 7. get_tutorial_xp_reward (DEFAULT_TUTORIAL_XP_REWARD = 500.0 until MMOS config overrides it)
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "get_tutorial_xp_reward", &[PyRep::Integer(2)]).await.expect("get_tutorial_xp_reward unseeded"), PyRep::Real(500.0));
    ctx.db.with_mut_snapshot(|snap| {
        eve_server::services::project_discovery::configure_project_discovery_mmos(
            snap, 2_000.0, 250.0, 150.0, 75.0, 50,
        );
    });
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "get_tutorial_xp_reward", &[PyRep::Integer(2)]).await.expect("get_tutorial_xp_reward"), PyRep::Real(250.0));

    // Complete levels 3, 4, 5 to finish tutorial without skipping
    for expected_lvl in 3..=5 {
        assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "increase_tutorial_level", &[]).await.expect("inc to 5").dict_get("tutorialLevel"), Some(&PyRep::Integer(expected_lvl)));
    }
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "get_tutorial_completion_status", &[]).await.expect("comp lvl 5"), PyRep::Bool(true));
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "get_is_player_entitled_to_tutorial_reward", &[]).await.expect("ent lvl 5"), PyRep::Bool(true));

    // 8. give_tutorial_rewards (claimed after completing level 5; grants get_tutorial_xp_reward() XP and 0 AK per tutorial.pyj:601)
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "give_tutorial_rewards", &[]).await.expect("give_tutorial_rewards"), PyRep::Bool(true));
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "give_tutorial_rewards", &[]).await.expect("give_tutorial_rewards repeat"), PyRep::Bool(false));
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "get_is_player_entitled_to_tutorial_reward", &[]).await.expect("ent after"), PyRep::Bool(false));
    let st_after_tut = rpc(&ctx, &mut p2, "ProjectDiscovery", "get_player_state", &[]).await.expect("state after tutorial");
    assert_eq!(st_after_tut.dict_get("experience").and_then(|v| v.as_f64()), Some(250.0));
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "get_player_analysis_kredits", &[]).await.expect("ak after"), PyRep::Integer(0));

    // Verify tutorial_level (5) and experience (250.0) persist across SQLite reload
    drop(ctx);
    let ctx = ServerContext::with_repository(std::sync::Arc::new(eve_db::WorldRepository::open_sqlite(&db_path).expect("reopen_sqlite"))).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let mut p2 = select(&ctx, 61_012, "other", "other-secret", P2).await;
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "get_tutorial_level", &[]).await.expect("lvl reloaded"), PyRep::Integer(5));
    let st_reloaded = rpc(&ctx, &mut p2, "ProjectDiscovery", "get_player_state", &[]).await.expect("state reloaded");
    assert_eq!(st_reloaded.dict_get("experience").and_then(|v| v.as_f64()), Some(250.0));

    // 9. reset_tutorial & 10. skip_tutorial
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "reset_tutorial", &[]).await.expect("reset_tutorial").dict_get("tutorialLevel"), Some(&PyRep::Integer(1)));
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "get_tutorial_level", &[]).await.expect("lvl after reset"), PyRep::Integer(1));
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "skip_tutorial", &[]).await.expect("skip_tutorial"), PyRep::Bool(true));
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "get_tutorial_completion_status", &[]).await.expect("comp_after_skip"), PyRep::Bool(true));
    assert_eq!(rpc(&ctx, &mut p2, "ProjectDiscovery", "give_tutorial_rewards", &[]).await.expect("rew after skip"), PyRep::Bool(false));
    let _ = std::fs::remove_file(&db_path);
}

// parity: rpc:seasonManager.get_loot_table_by_typeID
#[tokio::test]
async fn test_season_manager_rpc_suite() {
    eve_testkit::attest(&[
        "rpc:seasonManager.get_loot_table_by_typeID",
    ]);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);
    let mut p1 = select(&ctx, 61_003, "demo", "demo-secret", P1).await;

    // Negative tests: non-client RPCs are not exposed
    let err_claim = rpc(&ctx, &mut p1, "seasonManager", "claim_reward", &[PyRep::Integer(1)]).await;
    assert!(err_claim.is_err());
    let err_comp = rpc(&ctx, &mut p1, "seasonManager", "complete_challenge_for_character_id", &[PyRep::Integer(1003)]).await;
    assert!(err_comp.is_err());

    // 1. get_max_active_challenges (default cap 4, overridable via season_configuration; negative clamped to 1)
    let max_ch = rpc(&ctx, &mut p1, "seasonManager", "get_max_active_challenges", &[]).await.expect("get_max_active_challenges");
    assert_eq!(max_ch, PyRep::Integer(4));
    ctx.db.with_mut_snapshot(|s| {
        s.seasons_and_campaigns.season_configuration = Some(eve_db::SeasonConfig {
            season_id: 2,
            max_active_challenges: -5,
            max_season_points: 1000,
            start_time_ft: 0,
            end_time_ft: 0,
            ..Default::default()
        });
    });
    assert_eq!(rpc(&ctx, &mut p1, "seasonManager", "get_max_active_challenges", &[]).await.unwrap(), PyRep::Integer(1));
    ctx.db.with_mut_snapshot(|s| {
        s.seasons_and_campaigns.season_configuration = Some(eve_db::SeasonConfig {
            season_id: 2,
            max_active_challenges: 6,
            max_season_points: 1000,
            start_time_ft: 0,
            end_time_ft: 0,
            ..Default::default()
        });
    });
    assert_eq!(rpc(&ctx, &mut p1, "seasonManager", "get_max_active_challenges", &[]).await.unwrap(), PyRep::Integer(6));

    // 2. get_season_end_time (persisted fixed end_time_ft that does not slide forward on clock advance)
    let end_time = rpc(&ctx, &mut p1, "seasonManager", "get_season_end_time", &[]).await.expect("get_season_end_time");
    let PyRep::Integer(end_ft) = end_time else { panic!("expected Integer filetime ticks") };
    assert!(end_ft > 0);
    ctx.advance_secs(3_600);
    assert_eq!(rpc(&ctx, &mut p1, "seasonManager", "get_season_end_time", &[]).await.unwrap(), PyRep::Integer(end_ft));

    // 2b. Before select_season is called (selected_season_id == 0), get_season_data_for_character returns multi-season list
    let unsel_data = rpc(&ctx, &mut p1, "seasonManager", "get_season_data_for_character", &[]).await.expect("get_season_data unselected");
    let PyRep::List(ref list) = unsel_data else { panic!("expected List when no season selected, got {unsel_data:?}") };
    assert!(list.len() >= 2, "catalog must return at least 2 active seasons");
    for card in list {
        assert!(card.dict_get("season_id").and_then(|v| v.as_i64()).is_some());
        assert!(card.dict_get("navigation_card_picture_path").and_then(|v| v.as_str()).is_some());
        assert!(card.dict_get("agency_card_title").and_then(|v| v.as_i64()).is_some());
        assert!(card.dict_get("agency_card_hint").and_then(|v| v.as_i64()).is_some());
        assert_eq!(card.dict_get("agency_card_description"), Some(&PyRep::None));
        assert_eq!(card.dict_get("is_auto_claim_enabled"), Some(&PyRep::Bool(false)));
        assert_eq!(card.dict_get("feature_tag_id"), Some(&PyRep::None));
    }

    // 3. select_season (validates against FSD seasonalcampaignsloginrewards / community_track_templates & rejects unknown ID)
    assert!(rpc(&ctx, &mut p1, "seasonManager", "select_season", &[PyRep::Integer(999)]).await.is_err());
    assert_eq!(rpc(&ctx, &mut p1, "seasonManager", "select_season", &[PyRep::Integer(2212)]).await.expect("select_season 2212"), PyRep::Bool(true));
    let _ = ctx.drain_notifications_for_char(P1);
    let sel = rpc(&ctx, &mut p1, "seasonManager", "select_season", &[PyRep::Integer(2)]).await.expect("select_season");
    assert_eq!(sel, PyRep::Bool(true));

    // Verify OnSeasonSelected 3-tuple notification emitted on selection
    let p1_notifs = ctx.drain_notifications_for_char(P1);
    let sel_notif = p1_notifs.iter().find(|n| n.event == "OnSeasonSelected").expect("OnSeasonSelected notification");
    assert_eq!(sel_notif.args.len(), 3, "OnSeasonSelected must be a 3-tuple payload");
    assert_eq!(sel_notif.args[0], PyRep::Integer(P1));
    assert_eq!(sel_notif.args[1].dict_get("season_id").and_then(|v| v.as_i64()), Some(2));
    assert!(sel_notif.args[1].dict_get("agency_card_title").and_then(|v| v.as_i64()).is_some());
    assert_eq!(sel_notif.args[1].dict_get("agency_card_description"), Some(&PyRep::None));
    assert_eq!(sel_notif.args[1].dict_get("is_auto_claim_enabled"), Some(&PyRep::Bool(false)));
    assert_eq!(sel_notif.args[1].dict_get("feature_tag_id"), Some(&PyRep::None));
    assert_eq!(sel_notif.args[2].dict_get("season_id").and_then(|v| v.as_i64()), Some(2));

    // 4. get_season_data_for_character: returns FSD-backed season KeyVal from seasonselection.fsdbinary
    let season_data = rpc(&ctx, &mut p1, "seasonManager", "get_season_data_for_character", &[]).await.expect("get_season_data_for_character");
    assert_eq!(season_data.dict_get("season_id").and_then(|v| v.as_i64()), Some(2));
    assert_eq!(season_data.dict_get("agencyLargeSeasonSelectionTitleID").and_then(|v| v.as_i64()), Some(583_380));
    assert_eq!(season_data.dict_get("end_time").and_then(|v| v.as_i64()), Some(end_ft));
    assert!(season_data.dict_get("agency_card_title").and_then(|v| v.as_i64()).is_some());
    assert_eq!(season_data.dict_get("agency_card_hint").and_then(|v| v.as_i64()), Some(583_335));
    assert_eq!(season_data.dict_get("agency_card_description"), Some(&PyRep::None));
    assert_eq!(season_data.dict_get("is_auto_claim_enabled"), Some(&PyRep::Bool(false)));
    assert_eq!(season_data.dict_get("feature_tag_id"), Some(&PyRep::None));

    // 5. fill_up_and_return_challenges_for_character (returns Dict keyed by challenge_id from challenges.fsdbinary)
    let filled = rpc(&ctx, &mut p1, "seasonManager", "fill_up_and_return_challenges_for_character", &[]).await.expect("fill_up_and_return_challenges");
    let PyRep::Dict(ch_dict) = filled else { panic!("expected Dict of challenges keyed by challenge_id, got {filled:?}") };
    assert_eq!(ch_dict.len(), 6);
    assert!(ch_dict.iter().all(|(k, v)| k.as_i64() == v.dict_get("challengeID").and_then(|c| c.as_i64())));

    // 6. get_challenge (rejects missing/unknown challenge ID; returns real V24 challenge 297 destroyHostileNPC)
    assert!(rpc(&ctx, &mut p1, "seasonManager", "get_challenge", &[]).await.is_err());
    assert!(rpc(&ctx, &mut p1, "seasonManager", "get_challenge", &[PyRep::Integer(999_999)]).await.is_err());
    let ch = rpc(&ctx, &mut p1, "seasonManager", "get_challenge", &[PyRep::Integer(297)]).await.expect("get_challenge");
    assert_eq!(ch.dict_get("challengeID").and_then(|v| v.as_i64()), Some(297));
    assert_eq!(ch.dict_get("maxProgress").and_then(|v| v.as_i64()), Some(15));
    assert_eq!(ch.dict_get("points").and_then(|v| v.as_i64()), Some(10));
    assert_eq!(ch.dict_get("completed").and_then(|v| v.as_bool()), Some(false));

    // 7. challenge_is_dormant (active starter 297 is false; chained follow-up 2743 is true)
    assert_eq!(rpc(&ctx, &mut p1, "seasonManager", "challenge_is_dormant", &[PyRep::Integer(297)]).await.expect("challenge_is_dormant 297"), PyRep::Bool(false));
    assert_eq!(rpc(&ctx, &mut p1, "seasonManager", "challenge_is_dormant", &[PyRep::Integer(2743)]).await.expect("challenge_is_dormant 2743"), PyRep::Bool(true));

    // 8. get_challenge_expiration_date
    let exp_date = rpc(&ctx, &mut p1, "seasonManager", "get_challenge_expiration_date", &[PyRep::Integer(297)]).await.expect("get_challenge_expiration_date");
    let PyRep::Integer(exp_ft) = exp_date else { panic!("expected Integer expiration date") };
    assert!(exp_ft > 0);

    // 9. claim_challenge_rewards (uncompleted challenge fails)
    assert!(rpc(&ctx, &mut p1, "seasonManager", "claim_challenge_rewards", &[PyRep::Integer(297)]).await.is_err());

    // BF-SEASON-TRUST-01: Server-observable challenge 297 (destroyHostileNPC) rejects client event progress
    let err_client_297 = rpc(&ctx, &mut p1, "seasonManager", "process_client_event", &[PyRep::Integer(297), PyRep::Integer(5)]).await;
    assert_eq!(err_client_297.unwrap_err().code, "InvalidChallengeEvent"); // rpc-lint: allow error code assertion

    // Progress server-driven combat challenge 297 (max_progress=15) via NPC killmails
    ctx.db.with_mut_snapshot(|s| {
        for i in 1..=15 {
            s.killmails.insert(900_000 + i, eve_db::KillmailRecord { kill_id: 900_000 + i, victim_character_id: 500_000_100, attacker_character_id: P1, ..Default::default() });
        }
    });

    let claim = rpc(&ctx, &mut p1, "seasonManager", "claim_challenge_rewards", &[PyRep::Integer(297)]).await.expect("claim_challenge_rewards");
    assert_eq!(claim.dict_get("challengeID").and_then(|v| v.as_i64()), Some(297));
    assert_eq!(claim.dict_get("claimed").and_then(|v| v.as_bool()), Some(true));
    assert!(claim.dict_get("seasonPoints").and_then(|v| v.as_i64()).unwrap_or(0) >= 10);
    assert_eq!(claim.dict_get("deliveredItemID"), Some(&PyRep::None));

    // Repeat claim fails
    assert!(rpc(&ctx, &mut p1, "seasonManager", "claim_challenge_rewards", &[PyRep::Integer(297)]).await.is_err());

    // Real V24 item-reward & chained challenge 2724 (reward type_id 92391 x 15, next_challenge 2743)
    // Locked chain step 2743 must fail to claim before predecessor 2724 is claimed.
    assert!(rpc(&ctx, &mut p1, "seasonManager", "claim_challenge_rewards", &[PyRep::Integer(2743)]).await.is_err());
    // Unit-level shortcut: seed completed chain predecessor 2724 and existing dormant 2743 in state to exercise item-reward OnItemChange and baseline_progress snapshot on chain unlock 2724 -> 2743.
    ctx.db.with_mut_snapshot(|s| {
        s.mining_ledger.push(eve_db::MiningLedgerRecord { character_id: P1, solar_system_id: 30000142, type_id: 1230, quantity: 500, date: "2026-01-01".into(), timestamp_unix: 1_704_067_200 });
        s.seasons_and_campaigns.hacking_wins.insert(P1, 3);
        let mut st = eve_server::services::season_manager::load_season_state_from_blobs(s, P1);
        let defs = eve_server::services::season_manager::fsd_challenge_definitions(&ctx.sde);
        let def2724 = defs.iter().find(|d| d.challenge_id == 2724).unwrap().clone();
        let def2743 = defs.iter().find(|d| d.challenge_id == 2743).unwrap().clone();
        let mut ch2724 = def2724.to_character_challenge(st.selected_season_id, ctx.now_blueos_filetime_ticks());
        ch2724.is_dormant = false;
        ch2724.progress = 1;
        ch2724.completed = true;
        st.challenges.insert(2724, ch2724);
        let mut ch2743 = def2743.to_character_challenge(st.selected_season_id, ctx.now_blueos_filetime_ticks());
        ch2743.is_dormant = true;
        ch2743.baseline_progress = 0;
        st.challenges.insert(2743, ch2743);
        eve_server::services::season_manager::save_season_state_to_blobs(s, P1, &st);
    });
    let _ = ctx.drain_notifications_for_char(P1);
    let claim_2724 = rpc(&ctx, &mut p1, "seasonManager", "claim_challenge_rewards", &[PyRep::Integer(2724)]).await.expect("claim ch 2724");
    let reward_item_id = claim_2724.dict_get("deliveredItemID").and_then(|v| v.as_i64()).expect("deliveredItemID");
    assert!(ctx.db.with_snapshot(|s| s.items.get(&reward_item_id).is_some_and(|it| it.type_id == 92391 && it.quantity == 15)));
    assert!(ctx.drain_notifications_for_char(P1).iter().any(|n| n.event == "OnItemChange" && n.args.first().and_then(|a| a.dict_get("itemID")).and_then(|v| v.as_i64()) == Some(reward_item_id)));
    assert_eq!(rpc(&ctx, &mut p1, "seasonManager", "challenge_is_dormant", &[PyRep::Integer(2743)]).await.expect("unlocked 2743"), PyRep::Bool(false));
    let ch2743_after = rpc(&ctx, &mut p1, "seasonManager", "get_challenge", &[PyRep::Integer(2743)]).await.expect("get_challenge 2743");
    assert_eq!(ch2743_after.dict_get("progress").and_then(|v| v.as_i64()), Some(0), "unlocking existing dormant 2743 must snapshot baseline_progress");
    let prog_rep = rpc(&ctx, &mut p1, "seasonManager", "get_character_progress_by_character_id", &[]).await.expect("get_character_progress_by_character_id");
    assert_eq!(prog_rep.dict_get("current_reward_index").and_then(|v| v.as_i64()), Some(2));

    // BF-SEASON-TRUST-01: Exploration challenge 239 (hackingMiniGameWon) rejects client event progress; progress via server state
    let err_client_239 = rpc(&ctx, &mut p1, "seasonManager", "process_client_event", &[PyRep::Integer(239), PyRep::Integer(1)]).await;
    assert_eq!(err_client_239.unwrap_err().code, "InvalidChallengeEvent"); // rpc-lint: allow error code assertion
    ctx.db.with_mut_snapshot(|s| {
        s.seasons_and_campaigns.hacking_wins.insert(P1, 1);
    });

    // 10. get_loot_table_by_typeID (backed by res:/staticdata/crates.fsdbinary fixedLootItems)
    let bad_neg = rpc(&ctx, &mut p1, "seasonManager", "get_loot_table_by_typeID", &[PyRep::Integer(-1)]).await.unwrap_err();
    assert_eq!(bad_neg.code, "InvalidTypeId"); // rpc-lint: allow error code assertion
    let bad_missing = rpc(&ctx, &mut p1, "seasonManager", "get_loot_table_by_typeID", &[PyRep::Integer(999_999_999)]).await.unwrap_err();
    assert_eq!(bad_missing.code, "InvalidTypeId"); // rpc-lint: allow error code assertion
    let non_crate = rpc(&ctx, &mut p1, "seasonManager", "get_loot_table_by_typeID", &[PyRep::Integer(34)]).await.expect("non-crate type returns empty list");
    assert_eq!(non_crate, PyRep::List(vec![]));
    let loot = rpc(&ctx, &mut p1, "seasonManager", "get_loot_table_by_typeID", &[PyRep::Integer(50_036)]).await.expect("get_loot_table_by_typeID");
    let PyRep::List(loot_items) = loot else { panic!("expected List of loot items") };
    assert!(!loot_items.is_empty());
    assert_eq!(loot_items[0].dict_get("typeID").and_then(|v| v.as_i64()), Some(50_051));
    assert!(loot_items[0].dict_get("quantity").and_then(|v| v.as_i64()).unwrap_or(0) >= 1);
    let prob = loot_items[0].dict_get("probability").and_then(|v| v.as_f64()).expect("probability Real");
    assert!(prob > 0.0 && prob <= 1.0);

    // 11. reload_fsd_data (requires GM role; reloads real V24 challenges from challenges.fsdbinary)
    assert!(rpc(&ctx, &mut p1, "seasonManager", "reload_fsd_data", &[]).await.is_err());
    p1.role |= eve_machonet::service_roles::ROLE_GM_DEFAULT;
    let reload = rpc(&ctx, &mut p1, "seasonManager", "reload_fsd_data", &[]).await.expect("reload_fsd_data");
    assert_eq!(reload, PyRep::Bool(true));
    assert!(!ctx.db.with_snapshot(|s| s.seasons_and_campaigns.challenge_definitions.is_empty()));

    // 12. process_client_event on real V24 client_lookAtObject challenge 274 (max_progress=4, points=40)
    assert_eq!(rpc(&ctx, &mut p1, "seasonManager", "process_client_event", &[]).await.unwrap_err().code, "ChallengeNotFound"); // rpc-lint: allow error code assertion
    assert_eq!(rpc(&ctx, &mut p1, "seasonManager", "process_client_event", &[PyRep::String("untrackedClientEvent".into())]).await.expect("benign untracked event_name"), PyRep::None);
    assert_eq!(rpc(&ctx, &mut p1, "seasonManager", "process_client_event", &[PyRep::Integer(274), PyRep::Integer(1)]).await.expect("omitted extra_data rejected"), PyRep::None);
    assert_eq!(rpc(&ctx, &mut p1, "seasonManager", "get_challenge", &[PyRep::Integer(274)]).await.unwrap().dict_get("progress").and_then(|v| v.as_i64()), Some(0));
    let def274 = eve_server::services::season_manager::fsd_challenge_definitions(&ctx.sde).iter().find(|d| d.challenge_id == 274).cloned().unwrap();
    let valid_ed: Vec<(PyRep, PyRep)> = def274.event_conditions.iter().filter_map(|(k, vals)| vals.first().map(|&v| (PyRep::String(k.clone()), PyRep::Integer(v)))).collect();
    let pce_kw = HashMap::from([("amount".into(), PyRep::Integer(1)), ("extra_data".into(), PyRep::Dict(valid_ed))]);
    ctx.dispatch_rpc(&mut p1, "seasonManager", None, "process_client_event", &[PyRep::Integer(274), PyRep::Integer(1)], &pce_kw, None).await.expect("id + valid extra_data");
    ctx.dispatch_rpc(&mut p1, "seasonManager", None, "process_client_event", &[PyRep::String(def274.event_type.clone())], &pce_kw, None).await.expect("canonical event_name + kwargs pce");
    let ch274 = rpc(&ctx, &mut p1, "seasonManager", "get_challenge", &[PyRep::Integer(274)]).await.expect("get_challenge 274");
    assert_eq!(ch274.dict_get("progress").and_then(|v| v.as_i64()), Some(2));

    // 13. Character-specific challenge tracking & SQLite persistence across restart
    ctx.db.with_mut_snapshot(|s| {
        s.industry_jobs.insert(88001, eve_db::IndustryJobRecord {
            job_id: 88001, installer_id: P2, facility_id: 60003760, blueprint_item_id: 7001, blueprint_type_id: 681,
            activity_id: 1, runs: 1, product_type_id: 587, status: "Delivered".into(), duration_seconds: 3600, start_unix: ctx.now_unix(), ..Default::default() });
    });
    let mut p2 = select(&ctx, 61_004, "other", "other-secret", P2).await;
    let p2_ch = rpc(&ctx, &mut p2, "seasonManager", "get_challenge", &[PyRep::Integer(297)]).await.expect("p2 get_challenge");
    assert_eq!(p2_ch.dict_get("progress").and_then(|v| v.as_i64()), Some(0), "P2 progress must start at 0 independent of P1");
    assert_eq!(p2_ch.dict_get("completed").and_then(|v| v.as_bool()), Some(false));
    assert!(rpc(&ctx, &mut p2, "seasonManager", "get_challenge", &[PyRep::Integer(999_999)]).await.is_err());
    assert!(rpc(&ctx, &mut p2, "seasonManager", "challenge_is_dormant", &[PyRep::Integer(999_999)]).await.is_err());
    assert!(rpc(&ctx, &mut p2, "seasonManager", "get_challenge_expiration_date", &[PyRep::Integer(999_999)]).await.is_err());
    assert!(rpc(&ctx, &mut p2, "seasonManager", "process_client_event", &[PyRep::Integer(999_999), PyRep::Integer(1)]).await.is_err());
    assert!(!ctx.db.with_snapshot(|s| s.seasons_and_campaigns.season_states.contains_key(&90000002)));

    let tmp_db = std::env::temp_dir().join(format!("evomu_seasons_roundtrip_{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&tmp_db);
    ctx.db.save_to_sqlite(&tmp_db).expect("save_to_sqlite");
    let ctx_reloaded = ServerContext::from_sqlite(&tmp_db).expect("from_sqlite").with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx_reloaded);
    let _ = std::fs::remove_file(&tmp_db);

    let mut p1_reloaded = select(&ctx_reloaded, 61_091, "demo", "demo-secret", P1).await;
    let ch274_reloaded = rpc(&ctx_reloaded, &mut p1_reloaded, "seasonManager", "get_challenge", &[PyRep::Integer(274)]).await.expect("p1 get_challenge 274");
    assert_eq!(ch274_reloaded.dict_get("progress").and_then(|v| v.as_i64()), Some(2), "P1 challenge 274 progress must survive SQLite reload");

    let ch297_reloaded = rpc(&ctx_reloaded, &mut p1_reloaded, "seasonManager", "get_challenge", &[PyRep::Integer(297)]).await.expect("p1 get_challenge 297");
    assert_eq!(ch297_reloaded.dict_get("claimed").and_then(|v| v.as_bool()), Some(true), "P1 challenge 297 claimed state must survive SQLite reload");
}

#[tokio::test]
async fn test_pvp_filament_mgr_queue_and_stats() {
    // parity: rpc:pvpFilamentMgr.GetActiveEvents, rpc:pvpFilamentMgr.GetAllEvents
    // parity: rpc:pvpFilamentMgr.GetCharacterStatistics, rpc:pvpFilamentMgr.GetLeaderboard
    // parity: rpc:pvpFilamentMgr.GetMostRecentEvent, rpc:pvpFilamentMgr.GetNextEventDate
    // parity: rpc:pvpFilamentMgr.JoinPVPQueue, rpc:pvpFilamentMgr.LeavePVPQueue
    eve_testkit::attest(&[
        "rpc:pvpFilamentMgr.GetActiveEvents",
        "rpc:pvpFilamentMgr.GetAllEvents",
        "rpc:pvpFilamentMgr.GetCharacterStatistics",
        "rpc:pvpFilamentMgr.GetLeaderboard",
        "rpc:pvpFilamentMgr.GetMostRecentEvent",
        "rpc:pvpFilamentMgr.GetNextEventDate",
        "rpc:pvpFilamentMgr.JoinPVPQueue",
        "rpc:pvpFilamentMgr.LeavePVPQueue",
    ]);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    ctx.set_clock(std::sync::Arc::new(eve_db::VirtualServerClock::with_fixed_base(1_673_092_800))); // 2023-01-07T12:00:00Z (SDE event 170)
    let mut p1 = select(&ctx, 61_004, "demo", "demo-secret", P1).await;
    let mut p2 = select(&ctx, 61_006, "other", "other-secret", P2).await;

    let f1 = 99_001_001;
    let f2 = 99_001_002;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(f1, eve_db::InventoryItemRecord {
            item_id: f1, type_id: 72984, owner_id: P1, location_id: 60_003_760,
            flag: eve_db::InventoryFlag::Hangar, quantity: 2, singleton: false, ..Default::default()
        });
        snap.items.insert(f2, eve_db::InventoryItemRecord {
            item_id: f2, type_id: 72984, owner_id: P2, location_id: 60_003_760,
            flag: eve_db::InventoryFlag::Hangar, quantity: 1, singleton: false, ..Default::default()
        });
    });

    // Negative test: activating filament while docked fails
    let err_docked = rpc(&ctx, &mut p1, "pvpFilamentMgr", "JoinPVPQueue", &[PyRep::Integer(f1), PyRep::Integer(72984)]).await;
    assert!(matches!(err_docked, Err(ref e) if e.code == "MustBeInSpace"));

    // Undock pilots and move filaments into active ship cargo
    let (p3_id, p4_id) = (90_000_003_i64, 90_000_004_i64);
    let (ship1, ship2, ship3, ship4) = (99_001_101, 99_001_102, 99_001_103, 99_001_104);
    let (f3, f4) = (99_001_003, 99_001_004);
    p1.station_id = None; p1.structure_id = None; p1.ship_id = Some(ship1);
    p2.station_id = None; p2.structure_id = None; p2.ship_id = Some(ship2);
    ctx.db.with_mut_snapshot(|snap| {
        let tmpl = snap.characters.get(&P1).unwrap().clone();
        for (cid, sid) in [(P1, ship1), (P2, ship2), (p3_id, ship3), (p4_id, ship4)] {
            let c = snap.characters.entry(cid).or_insert_with(|| { let mut r = tmpl.clone(); r.character_id = cid; r });
            c.station_id = None; c.structure_id = None; c.active_ship_id = sid; c.solar_system_id = 30000142;
            snap.items.insert(sid, eve_db::InventoryItemRecord { item_id: sid, type_id: 638, owner_id: cid, location_id: 30000142, flag: eve_db::InventoryFlag::None, quantity: 1, singleton: true, ..Default::default() });
        }
        snap.items.get_mut(&ship1).unwrap().type_id = 606; // Start P1 in non-battleship for negative hull test
        if let Some(it) = snap.items.get_mut(&f1) { it.location_id = ship1; it.flag = eve_db::InventoryFlag::Cargo; }
        if let Some(it) = snap.items.get_mut(&f2) { it.location_id = ship2; it.flag = eve_db::InventoryFlag::Cargo; }
        for (fid, cid, sid) in [(f3, p3_id, ship3), (f4, p4_id, ship4)] {
            snap.items.insert(fid, eve_db::InventoryItemRecord { item_id: fid, type_id: 72984, owner_id: cid, location_id: sid, flag: eve_db::InventoryFlag::Cargo, quantity: 1, singleton: false, ..Default::default() });
        }
        snap.items.insert(99_001_009, eve_db::InventoryItemRecord { item_id: 99_001_009, type_id: 47765, owner_id: P1, location_id: ship1, flag: eve_db::InventoryFlag::Cargo, quantity: 1, singleton: false, ..Default::default() });
        snap.fleets.insert(77_011, eve_db::FleetRecord { fleet_id: 77_011, boss_id: P1, members: vec![P1, P2], ..Default::default() });
        snap.fleets.insert(77_012, eve_db::FleetRecord { fleet_id: 77_012, boss_id: p3_id, members: vec![p3_id, p4_id], ..Default::default() });
    });
    let sys_h = ctx.systems.get_or_spawn(30000142);
    for (cid, sid, tid) in [(P1, ship1, 606u32), (P2, ship2, 638u32), (p3_id, ship3, 638u32), (p4_id, ship4, 638u32)] {
        let b = eve_destiny::Ball {
            id: sid, type_id: tid, position: glam::DVec3::ZERO,
            velocity: glam::DVec3::ZERO, max_velocity: 250.0, inertia: 0.5, mass: 1_000_000.0,
            radius: 50.0, speed_fraction: 0.0, mode: eve_destiny::MovementMode::Stop,
        };
        let cs = ctx.build_ship_combat_state(cid, sid, tid);
        let _ = sys_h.spawn_ball_with_combat(b, cs).await;
    }

    // Reject Abyssal PvE filament (group 1979) and disallowed hull class (606 Corvette for 72984 2v2 Battleships)
    assert_eq!(rpc(&ctx, &mut p1, "pvpFilamentMgr", "JoinPVPQueue", &[PyRep::Integer(99_001_009), PyRep::Integer(47765)]).await.unwrap_err().code, "InvalidFilamentType");
    assert_eq!(rpc(&ctx, &mut p1, "pvpFilamentMgr", "JoinPVPQueue", &[PyRep::Integer(f1), PyRep::Integer(72984)]).await.unwrap_err().code, "InvalidShipForFilament");
    ctx.db.with_mut_snapshot(|snap| snap.items.get_mut(&ship1).unwrap().type_id = 638);
    assert_eq!(rpc(&ctx, &mut p1, "pvpFilamentMgr", "JoinPVPQueue", &[PyRep::Integer(f1), PyRep::Integer(72984)]).await.expect("JoinPVPQueue"), PyRep::Integer(30));

    // BF-1 check: resolution fails if opponent is not queued; duplicate join and wrong LeavePVPQueue item fail
    assert_eq!(eve_server::services::pvp_filament_mgr::record_proving_grounds_combat_result(&ctx, P1, p3_id, 1500.0).unwrap_err().code, "NotInPvpQueue");
    assert!(matches!(rpc(&ctx, &mut p1, "pvpFilamentMgr", "JoinPVPQueue", &[PyRep::Integer(f1), PyRep::Integer(72984)]).await, Err(ref e) if e.code == "AlreadyInPvpQueue"));
    assert!(rpc(&ctx, &mut p1, "pvpFilamentMgr", "LeavePVPQueue", &[PyRep::Integer(999_999)]).await.is_err());

    // LeavePVPQueue with valid filament stack ID leaves queue and returns PyRep::None, then re-join
    assert_eq!(rpc(&ctx, &mut p1, "pvpFilamentMgr", "LeavePVPQueue", &[PyRep::Integer(f1)]).await.expect("LeavePVPQueue"), PyRep::None);
    assert!(!ctx.db.with_snapshot(|s| eve_server::services::pvp_filament_mgr::load_pvp_store(s).queue.contains_key(&P1)));
    assert_eq!(rpc(&ctx, &mut p1, "pvpFilamentMgr", "JoinPVPQueue", &[PyRep::Integer(f1), PyRep::Integer(72984)]).await.expect("Re-join"), PyRep::Integer(30));

    // Event queries inspecting SDE-backed pvpfilamenteventdates / pvpfilamentmatchtypes records
    let active = rpc(&ctx, &mut p1, "pvpFilamentMgr", "GetActiveEvents", &[]).await.expect("GetActiveEvents");
    let PyRep::Dict(act_dict) = active else { panic!("expected Dict") };
    assert_eq!(act_dict.len(), 1);
    assert_eq!(act_dict[0].1.dict_get("scheduleID").and_then(|v| v.as_i64()), Some(170));
    assert_eq!(act_dict[0].1.dict_get("matchTypeID").and_then(|v| v.as_i64()), Some(128));
    assert_eq!(act_dict[0].1.dict_get("name").and_then(|v| v.as_str()), Some("2v2 Battleships Proving Filament"));
    assert_eq!(act_dict[0].1.dict_get("typeIDs"), Some(&PyRep::List(vec![PyRep::Integer(72984)])));
    assert_eq!(act_dict[0].1.dict_get("startDate").and_then(|v| v.as_i64()), Some(133_175_232_000_000_000));
    assert_eq!(act_dict[0].1.dict_get("endDate").and_then(|v| v.as_i64()), Some(133_176_959_990_000_000));

    let all = rpc(&ctx, &mut p1, "pvpFilamentMgr", "GetAllEvents", &[]).await.expect("GetAllEvents");
    let PyRep::Dict(all_dict) = all else { panic!("expected Dict") };
    assert_eq!(all_dict.len(), 83);
    assert!(all_dict[0].1.dict_get("startDate").and_then(|v| v.as_i64()).unwrap() > 100_000_000_000_000_000);

    let recent = rpc(&ctx, &mut p1, "pvpFilamentMgr", "GetMostRecentEvent", &[]).await.expect("GetMostRecentEvent");
    assert_eq!(recent.dict_get("scheduleID").and_then(|v| v.as_i64()), Some(170));

    let next_d = rpc(&ctx, &mut p1, "pvpFilamentMgr", "GetNextEventDate", &[]).await.expect("GetNextEventDate");
    assert_eq!(next_d, PyRep::Integer(133_181_280_000_000_000));

    // Gate activation fails outside arena (p1 is still in origin system 30000142)
    assert_eq!(rpc(&ctx, &mut p1, "pvpFilamentMgr", "AbyssalPVPEndGateActivation", &[PyRep::Integer(70001)]).await.unwrap_err().code, "NotInArena");

    // Second 2-pilot fleet (p3 boss + p4) joins and forms a 2v2 match instance (dynamic wait time 5s)
    let mut p3 = p1.clone(); p3.session_id = 61_007; p3.user_id = Some(1003); p3.character_id = Some(p3_id); p3.solar_system_id = Some(30000142); p3.ship_id = Some(ship3);
    let res_p3 = rpc(&ctx, &mut p3, "pvpFilamentMgr", "JoinPVPQueue", &[PyRep::Integer(f3), PyRep::Integer(72984)]).await.expect("P3 Fleet Join");
    assert_eq!(res_p3, PyRep::Integer(5));
    ctx.sync_session(&mut p2);
    assert_eq!(p2.solar_system_id, Some(32000001));
    ctx.sync_session(&mut p1);
    assert_eq!(p1.solar_system_id, Some(32000001));
    let has_match = ctx.db.with_snapshot(|s| eve_server::services::pvp_filament_mgr::load_pvp_store(s).active_matches.values().any(|m| m.active && m.team_a.len() == 2 && m.team_b.len() == 2 && m.team_a.contains(&P1) && m.team_a.contains(&P2) && m.team_b.contains(&p3_id) && m.team_b.contains(&p4_id) && m.arena_solar_system_id == 32000001));
    assert!(has_match);

    // In arena, gate activation fails before match conclusion
    assert_eq!(rpc(&ctx, &mut p1, "pvpFilamentMgr", "AbyssalPVPEndGateActivation", &[PyRep::Integer(70001)]).await.unwrap_err().code, "MatchNotConcluded");

    // Resolve via the destruction-pipeline hook: first kill leaves p4_id alive, second kill eliminates team_b
    eve_server::services::pvp_filament_mgr::record_proving_grounds_combat_result_if_queued(&ctx, P1, p3_id, 32000001, 1500.0);
    assert_eq!(rpc(&ctx, &mut p1, "pvpFilamentMgr", "AbyssalPVPEndGateActivation", &[PyRep::Integer(70001)]).await.unwrap_err().code, "MatchNotConcluded");
    eve_server::services::pvp_filament_mgr::record_proving_grounds_combat_result_if_queued(&ctx, P2, p4_id, 32000001, 500.0);

    // After conclusion, gate activation fails when target gate is invalid or beyond 50km
    assert_eq!(rpc(&ctx, &mut p1, "pvpFilamentMgr", "AbyssalPVPEndGateActivation", &[PyRep::Integer(99999)]).await.unwrap_err().code, "TooFarFromGate");

    // Both pilots exit through AbyssalPVPEndGateActivation to origin systems
    let gate_res = rpc(&ctx, &mut p1, "pvpFilamentMgr", "AbyssalPVPEndGateActivation", &[PyRep::Integer(70001)]).await.expect("gate p1");
    assert_eq!(gate_res.dict_get("activated").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(p1.solar_system_id, Some(30000142));

    let gate_res_p2 = rpc(&ctx, &mut p2, "pvpFilamentMgr", "AbyssalPVPEndGateActivation", &[PyRep::Integer(70001)]).await.expect("gate p2");
    assert_eq!(gate_res_p2.dict_get("activated").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(p2.solar_system_id, Some(30000142));

    // Second resolution fails as pilots were dequeued
    let err_again = eve_server::services::pvp_filament_mgr::record_proving_grounds_combat_result(&ctx, P1, P2, 1500.0);
    assert_eq!(err_again.unwrap_err().code, "NotInPvpQueue");

    // Both players are dequeued and match is completed
    let (q1, q2, match_active) = ctx.db.with_snapshot(|s| {
        let store = eve_server::services::pvp_filament_mgr::load_pvp_store(s);
        (store.queue.contains_key(&P1), store.queue.contains_key(&P2), store.active_matches.values().any(|m| m.active))
    });
    assert!(!q1 && !q2 && !match_active);

    // Leaderboard reflects all 4 2v2 participants sorted descending by score
    let lb = rpc(&ctx, &mut p1, "pvpFilamentMgr", "GetLeaderboard", &[PyRep::Integer(170), PyRep::Integer(0)]).await.expect("GetLeaderboard");
    let PyRep::List(lb_rows) = lb else { panic!("expected List") };
    assert_eq!(lb_rows.len(), 4);
    assert_eq!((lb_rows[0].dict_get("characterID").and_then(|v| v.as_i64()), lb_rows[0].dict_get("rank").and_then(|v| v.as_i64()), lb_rows[0].dict_get("score").and_then(|v| v.as_i64())), (Some(P1), Some(1), Some(100)));
    assert_eq!((lb_rows[2].dict_get("characterID").and_then(|v| v.as_i64()), lb_rows[2].dict_get("rank").and_then(|v| v.as_i64()), lb_rows[2].dict_get("score").and_then(|v| v.as_i64())), (Some(p3_id), Some(3), Some(25)));

    // Stats reflect match outcome and rank (scoped by eventID and characterID)
    let s1 = rpc(&ctx, &mut p1, "pvpFilamentMgr", "GetCharacterStatistics", &[PyRep::Integer(170), PyRep::Integer(P1)]).await.expect("P1 stats");
    let PyRep::KeyVal(kv1) = s1 else { panic!("expected KeyVal") };
    assert_eq!((kv1.get("rank").and_then(|v| v.as_i64()), kv1.get("wins").and_then(|v| v.as_i64()), kv1.get("score").and_then(|v| v.as_i64()), kv1.get("damageDealt").and_then(|v| v.as_f64())), (Some(1), Some(1), Some(100), Some(1500.0)));

    let s2 = rpc(&ctx, &mut p2, "pvpFilamentMgr", "GetCharacterStatistics", &[PyRep::Integer(170), PyRep::Integer(p3_id)]).await.expect("P3 stats");
    let PyRep::KeyVal(kv2) = s2 else { panic!("expected KeyVal") };
    assert_eq!((kv2.get("rank").and_then(|v| v.as_i64()), kv2.get("losses").and_then(|v| v.as_i64()), kv2.get("score").and_then(|v| v.as_i64())), (Some(3), Some(1), Some(25)));

    // After the final SDE schedule window (event 171 ends 2023-01-16), GetMostRecentEvent is 171 and GetNextEventDate is None
    ctx.advance_time_seconds(86400 * 30);
    assert_eq!(rpc(&ctx, &mut p1, "pvpFilamentMgr", "GetMostRecentEvent", &[]).await.expect("recent after schedule").dict_get("eventID").and_then(|v| v.as_i64()), Some(171));
    assert_eq!(rpc(&ctx, &mut p1, "pvpFilamentMgr", "GetNextEventDate", &[]).await.expect("GetNextEventDate after schedule"), PyRep::None);
}

#[tokio::test]
async fn test_employment_history_and_transfers() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let mut p1 = select(&ctx, 61_005, "demo", "demo-secret", P1).await;

    ctx.db.with_mut_snapshot(|snap| {
        let skills = snap.skills.entry(P1).or_default();
        skills.insert(3363, eve_db::TrainedSkillRecord { type_id: 3363, level: 1, skill_points: 250.0 });
        if let Some(c) = snap.characters.get_mut(&P1) {
            c.balance = eve_db::IskCents::from_isk(5_000_000);
        }
    });

    let corp_res = rpc(&ctx, &mut p1, "corpRegistry", "AddCorporation", &[PyRep::String("Frontier Vanguard Corp".into()), PyRep::String("FVC".into()), PyRep::Real(0.05)]).await.expect("AddCorporation");
    let new_corp_id = corp_res.dict_get("corporationID").and_then(|v| v.as_i64()).or_else(|| corp_res.as_i64()).expect("expected Integer corp ID");
    assert!(new_corp_id > 0);

    let emp_transfers = rpc(&ctx, &mut p1, "corporationSvc", "GetEmployementRecordAndCharacterTransfers", &[PyRep::Integer(P1)]).await.expect("GetEmployementRecordAndCharacterTransfers");
    let PyRep::Tuple(emp_parts) = emp_transfers else { panic!("expected 2-tuple") };
    assert_eq!(emp_parts.len(), 2);
    assert_eq!(emp_parts[1], PyRep::List(Vec::new()));
    let PyRep::Rowset { rows, .. } = &emp_parts[0] else { panic!("expected Rowset in emp[0]") };
    assert_eq!((rows.len(), &rows[0][1], &rows[1][1]), (2, &PyRep::Integer(new_corp_id), &PyRep::Integer(1_000_170)));

    let emp_record = rpc(&ctx, &mut p1, "corporationSvc", "GetEmploymentRecord", &[PyRep::Integer(P1)]).await.expect("GetEmploymentRecord");
    let PyRep::Rowset { rows: rec_rows, .. } = emp_record else { panic!("expected Rowset") };
    assert_eq!((rec_rows.len(), &rec_rows[0][0], &rec_rows[1][0]), (2, &PyRep::Integer(1_000_170), &PyRep::Integer(new_corp_id)));
}
