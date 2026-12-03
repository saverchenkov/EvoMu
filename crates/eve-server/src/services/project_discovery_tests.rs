#[cfg(test)]
#[path = "project_discovery_ops_rewards_cov_tests.rs"]
mod project_discovery_ops_rewards_cov_tests;

use super::*;
use crate::services::account_services::account_services_tests::{auth_session, test_ctx};
use std::collections::HashMap;

#[test]
fn test_project_discovery_tasks_tutorials_classifications_and_slash() {
    let ctx = test_ctx();
    let mut sess = auth_session(1, 90_000_001, 98_000_001, 30_000_142);
    let mut gm = sess.clone();
    gm.role |= eve_machonet::service_roles::ROLE_GML | eve_machonet::service_roles::ROLE_GMH;
    let kw = HashMap::new();

    assert!(handle_project_discovery(&ctx, &mut sess, "Other", "is_enabled", &[], &kw).is_none());
    assert!(handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "Unknown", &[], &kw).is_none());

    // Config & enablement
    assert!(is_project_discovery_enabled(&ctx));
    ctx.global_config_values
        .write()
        .unwrap()
        .insert(PROJECT_DISCOVERY_ENABLED_CONFIG_KEY.into(), PyRep::Bool(false));
    assert!(!is_project_discovery_enabled(&ctx));
    ctx.global_config_values
        .write()
        .unwrap()
        .insert(PROJECT_DISCOVERY_ENABLED_CONFIG_KEY.into(), PyRep::String("true".into()));
    assert_eq!(
        handle(&ctx, &sess, "ProjectDiscovery", "is_enabled", &[], &kw).unwrap().unwrap(),
        PyRep::Bool(true)
    );

    // Slash commands
    assert!(crate::router::slash_registry::lookup_slash_entry("/other").is_none());
    assert!(execute_pd_slash(&ctx, "unknown").is_err());
    assert!(execute_pd_slash(&ctx, "config 100").is_err());
    let cfg_res = execute_pd_slash(&ctx, "config 500 250 150 25 20 12")
        .unwrap();
    assert_eq!(cfg_res.dict_get("configured"), Some(&PyRep::Bool(true)));
    let cons_res = execute_pd_slash(&ctx, "consensus 1 true")
        .unwrap();
    assert_eq!(cons_res.dict_get("is_accurate"), Some(&PyRep::Bool(true)));
    let _ = execute_pd_slash(&ctx, "consensus 2 false").unwrap();
    let bonus_res = execute_pd_slash(&ctx, "bonus 15")
        .unwrap();
    assert_eq!(bonus_res.dict_get("max_bonus_samples").and_then(|v| v.as_i64()), Some(15));

    // Tutorial progression
    assert_eq!(
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "initialize_tutorial_status", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Bool(false)
    );
    assert_eq!(
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "get_tutorial_level", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Integer(1)
    );
    for expected_lvl in 2..=5 {
        let st = handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "increase_tutorial_level", &[], &kw)
            .unwrap()
            .unwrap();
        assert_eq!(st.dict_get("tutorialLevel").and_then(|v| v.as_i64()), Some(expected_lvl));
    }
    assert_eq!(
        handle_project_discovery(
            &ctx,
            &mut sess,
            "ProjectDiscovery",
            "get_is_player_entitled_to_tutorial_reward",
            &[],
            &kw
        )
        .unwrap()
        .unwrap(),
        PyRep::Bool(true)
    );
    assert_eq!(
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "give_tutorial_rewards", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Bool(true)
    );
    assert_eq!(
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "give_tutorial_rewards", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Bool(false)
    );

    // Reset and skip tutorial
    let _ = handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "reset_tutorial", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "skip_tutorial", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Bool(true)
    );
    assert_eq!(
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "get_tutorial_completion_status", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Bool(true)
    );

    // Tasks, data from URL, classification, AK spending
    let train = handle_project_discovery(
        &ctx,
        &mut sess,
        "ProjectDiscovery",
        "new_training_task",
        &[PyRep::Integer(3)],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(train.dict_get("task_number").and_then(|v| v.as_i64()), Some(3));

    let t1 = handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "get_new_task", &[], &kw)
        .unwrap()
        .unwrap();
    let t1_url = t1.dict_get("url").and_then(|v| v.as_str()).unwrap().to_string();
    assert_eq!(t1.dict_get("task_number").and_then(|v| v.as_i64()), Some(1));

    let data_json = handle_project_discovery(
        &ctx,
        &mut sess,
        "ProjectDiscovery",
        "get_data_from_url",
        &[PyRep::String(t1_url)],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert!(data_json.as_str().unwrap().contains("\"fetch_count\":1"));
    assert!(handle_project_discovery(
        &ctx,
        &mut sess,
        "ProjectDiscovery",
        "get_data_from_url",
        &[PyRep::String("https://invalid.example.com/1".into())],
        &kw
    )
    .unwrap()
    .is_err());

    // Classification validation and accurate submission
    assert!(handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "post_classification", &[], &kw)
        .unwrap()
        .is_err());
    assert!(handle_project_discovery(
        &ctx,
        &mut sess,
        "ProjectDiscovery",
        "post_classification",
        &[PyRep::Integer(1), PyRep::None],
        &kw
    )
    .unwrap()
    .is_err());

    let sub1 = handle_project_discovery(
        &ctx,
        &mut sess,
        "ProjectDiscovery",
        "post_classification",
        &[
            PyRep::String("task_1".into()),
            PyRep::String(
                "{\"polygons\":[[[0.52,0.24],[0.76,0.24],[0.76,0.48],[0.52,0.48]]]}".into(),
            ),
        ],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(sub1.dict_get("AK_Reward").and_then(|v| v.as_i64()), Some(20));
    assert!(sub1.dict_get("ISK_Reward").and_then(|v| v.as_f64()).unwrap_or(0.0) > 0.0);
    let sub1_acc = sub1.dict_get("accuracy").and_then(|v| v.as_f64()).unwrap_or(0.0);
    assert!(
        (sub1_acc - 1.0).abs() < 1e-9,
        "explicit /pd consensus 1 true override must grade task_1 at 1.0, got {sub1_acc}"
    );

    // Duplicate submission rejected
    assert!(handle_project_discovery(
        &ctx,
        &mut sess,
        "ProjectDiscovery",
        "post_classification",
        &[
            PyRep::Integer(1),
            PyRep::String(
                "{\"polygons\":[[[0.52,0.24],[0.76,0.24],[0.76,0.48],[0.52,0.48]]]}".into(),
            ),
        ],
        &kw
    )
    .unwrap()
    .is_err());

    // Spend AK
    assert!(spend_analysis_kredits(&ctx, 90_000_001, 0).is_err());
    assert!(spend_analysis_kredits(&ctx, 90_000_001, 99999).is_err());
    let rem_ak = spend_analysis_kredits(&ctx, 90_000_001, 5).unwrap();
    assert_eq!(rem_ak, 15);
    assert_eq!(
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "get_player_analysis_kredits", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Integer(15)
    );

    // Queries & GM fix_task_id
    let _ = handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "get_player_state", &[], &kw)
        .unwrap()
        .unwrap();
    let _ = handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "get_player_statistics", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "get_total_needed_xp", &[PyRep::Integer(2)], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Real(1000.0)
    );
    assert_eq!(
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "get_project_id", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::String(ACTIVE_PROJECT_ID.into())
    );
    assert_eq!(
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "get_maximum_bonus_samples", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Integer(15)
    );
    assert_eq!(
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "get_remaining_bonus_samples", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Integer(14)
    );
    let fixed = handle_project_discovery(
        &ctx,
        &mut gm,
        "ProjectDiscovery",
        "fix_task_id",
        &[PyRep::String("task_10".into())],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(fixed.dict_get("current_task_index").and_then(|v| v.as_i64()), Some(10));
    assert_eq!(
        handle_project_discovery(&ctx, &mut gm, "ProjectDiscovery", "get_current_task_index", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Integer(10)
    );
    assert_eq!(
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "append", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::None
    );
    assert_eq!(
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "remove", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::None
    );
}

#[test]
fn project_discovery_organic_flow_starts_at_zero_and_emits_ak_change() {
    let ctx = test_ctx();
    ctx.set_clock(std::sync::Arc::new(
        eve_db::clock::VirtualServerClock::with_fixed_base(1_800_000_000),
    ));
    let uid = ctx.db.provision_player_account("pd_organic", "pw");
    let cid = ctx
        .db
        .create_character(uid, "Analyst Zero", 1, 1, 11, 17, &ctx.sde)
        .expect("create char")
        .character_id;
    let _ = ctx
        .db
        .acquire_online_lock(uid, 1, Some(cid), false, ctx.now_unix());
    let mut sess = auth_session(uid, cid, 98_000_001, 30_000_142);
    let kw = HashMap::new();

    // Fresh analyst starts at score 0.0 (INITIAL_PLAYER_SCORE) and accuracy 0.0 without fake boosts
    let stats = handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "get_player_statistics", &[], &kw)
        .unwrap()
        .expect("get_player_statistics");
    assert_eq!(stats.dict_get("score").and_then(|v| v.as_f64()), Some(0.0));
    assert_eq!(stats.dict_get("accuracy").and_then(|v| v.as_f64()), Some(0.0));

    // Skip tutorial, fetch a new task organically (NO /pd config or /pd consensus seeding)
    assert_eq!(
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "skip_tutorial", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Bool(true)
    );
    let task_rep = handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "get_new_task", &[], &kw)
        .unwrap()
        .expect("get_new_task");
    let task_id = task_rep
        .dict_get("task_id")
        .and_then(|v| v.as_str())
        .expect("task_id")
        .to_string();
    let url = task_rep
        .dict_get("url")
        .and_then(|v| v.as_str())
        .expect("url")
        .to_string();

    let payload_str = match handle_project_discovery(
        &ctx,
        &mut sess,
        "ProjectDiscovery",
        "get_data_from_url",
        &[PyRep::String(url)],
        &kw,
    )
    .unwrap()
    .expect("get_data_from_url")
    {
        PyRep::String(s) => s,
        other => panic!("expected String payload, got {other:?}"),
    };
    let payload: serde_json::Value = serde_json::from_str(&payload_str).expect("valid task JSON");
    assert_eq!(payload["dataset_source"], dataset::OFFLINE_DATASET_SOURCE);
    assert_eq!(payload["offline_mock_dataset"], true);
    let clusters = payload["clusters"].as_array().expect("clusters array");
    assert!(clusters.len() >= 2);
    for c in clusters {
        assert!(c.get("id").is_some());
        assert!(c.get("name").is_some());
        assert!(c.get("events").is_some());
        assert!(c.get("center_norm").is_none(), "must strip center_norm: {c}");
        assert!(c.get("center").is_none(), "must strip center: {c}");
        assert!(c.get("radius").is_none(), "must strip radius: {c}");
    }
    // Without leaked cluster geometry, a blind centered 0.20x0.20 guess fails strict IoU grading.
    let blind_center_box = PyRep::List(vec![
        PyRep::List(vec![PyRep::Real(0.40), PyRep::Real(0.40)]),
        PyRep::List(vec![PyRep::Real(0.60), PyRep::Real(0.40)]),
        PyRep::List(vec![PyRep::Real(0.60), PyRep::Real(0.60)]),
        PyRep::List(vec![PyRep::Real(0.40), PyRep::Real(0.60)]),
    ]);
    let bad_cls = PyRep::Dict(vec![(
        PyRep::String("polygons".into()),
        PyRep::List(vec![blind_center_box]),
    )]);
    let _ = ctx.drain_notifications_for_char(cid);
    let bad_res = handle_project_discovery(
        &ctx,
        &mut sess,
        "ProjectDiscovery",
        "post_classification",
        &[PyRep::String(task_id), bad_cls],
        &kw,
    )
    .unwrap()
    .expect("post_classification tiny box");
    assert_eq!(bad_res.dict_get("AK_Reward").and_then(|v| v.as_i64()), Some(0));
    assert_eq!(bad_res.dict_get("ISK_Reward").and_then(|v| v.as_f64()), Some(0.0));
    assert!(
        !ctx.drain_notifications_for_char(cid)
            .iter()
            .any(|n| n.event == "OnAnalysisKreditsChange")
    );

    // Accurate gate matching curated offline dataset task 2 earns AK, XP, ISK, and emits OnAnalysisKreditsChange
    ctx.advance_secs(MIN_SUBMISSION_INTERVAL_SECS);
    let task2_rep = handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "get_new_task", &[], &kw)
        .unwrap()
        .expect("get_new_task 2");
    let task2_id = task2_rep
        .dict_get("task_id")
        .and_then(|v| v.as_str())
        .expect("task_id 2")
        .to_string();
    let gt2_cls = PyRep::String(
        serde_json::json!({ "polygons": ops::dataset_reference_polygons(2) }).to_string(),
    );
    let res = handle_project_discovery(
        &ctx,
        &mut sess,
        "ProjectDiscovery",
        "post_classification",
        &[PyRep::String(task2_id), gt2_cls],
        &kw,
    )
    .unwrap()
    .expect("post_classification 2");
    assert_eq!(res.dict_get("AK_Reward").and_then(|v| v.as_i64()), Some(20));
    assert!(res.dict_get("XP_Reward").and_then(|v| v.as_f64()).unwrap_or(0.0) > 0.0);
    assert!(res.dict_get("ISK_Reward").and_then(|v| v.as_f64()).unwrap_or(0.0) > 0.0);
    assert_eq!(
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "get_player_analysis_kredits", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Integer(20)
    );
    let notifs = ctx.drain_notifications_for_char(cid);
    assert!(
        notifs.iter().any(|n| n.event == "OnAnalysisKreditsChange"),
        "accurate classification must emit OnAnalysisKreditsChange organically without test injection"
    );
}

#[test]
fn project_discovery_bonus_getters_and_unentitled_tutorial_complete_experience() {
    let ctx = test_ctx();
    let cid = 90_000_077_i64;
    let mut sess = auth_session(77, cid, 98_000_001, 30_000_142);
    let kw = HashMap::new();
    let tutorial_incomplete = "TutorialNotCompleted";

    let commits_before = ctx.db.tx_commit_count();
    assert_eq!(
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "get_maximum_bonus_samples", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Integer(10)
    );
    assert_eq!(
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "get_remaining_bonus_samples", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Integer(10)
    );
    assert_eq!(
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "give_tutorial_rewards", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Bool(false)
    );
    assert_eq!(
        handle_project_discovery(
            &ctx,
            &mut sess,
            "ProjectDiscovery",
            "give_tutorial_complete_experience",
            &[],
            &kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        tutorial_incomplete
    );
    assert_eq!(
        ctx.db.tx_commit_count(),
        commits_before,
        "bonus sample getters and rejected/unentitled tutorial claims must not mutate DB"
    );
    ctx.db.with_snapshot(|snap| {
        assert!(
            !snap
                .seasons_and_campaigns
                .project_discovery_players
                .contains_key(&cid)
        );
    });

    for _ in 0..4 {
        handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "increase_tutorial_level", &[], &kw)
            .unwrap()
            .unwrap();
    }
    assert_eq!(
        handle_project_discovery(
            &ctx,
            &mut sess,
            "ProjectDiscovery",
            "give_tutorial_complete_experience",
            &[],
            &kw,
        )
        .unwrap()
        .unwrap(),
        PyRep::Bool(true)
    );
    assert_eq!(
        handle_project_discovery(
            &ctx,
            &mut sess,
            "ProjectDiscovery",
            "give_tutorial_complete_experience",
            &[],
            &kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        tutorial_incomplete
    );
}

#[test]
fn get_data_from_url_strips_cluster_geometry_across_all_25_panels_and_resolves_offline_uris() {
    let ctx = test_ctx();
    let mut sess = auth_session(1, 90_000_001, 98_000_001, 30_000_142);
    let kw = HashMap::new();
    let err_invalid_task_url = "InvalidTaskUrl";

    // Spoofed authority matching the old prefix without trailing '/' must be rejected.
    let spoofed = format!(
        "{}.evil.com/tasks/1",
        dataset::OFFLINE_URI_PREFIX.trim_end_matches('/')
    );
    let spoof_err = handle_project_discovery(
        &ctx,
        &mut sess,
        "ProjectDiscovery",
        "get_data_from_url",
        &[PyRep::String(spoofed)],
        &kw,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(spoof_err.code, err_invalid_task_url);

    // Offline training URIs and training asset URIs resolve cleanly (even for task_num > 100)
    // without leaking live panel ground-truth polygons (PD-R2-01, PD-R3-03).
    let live_panel_gts: Vec<Vec<Vec<[f64; 2]>>> = (1..=25)
        .map(ops::dataset_reference_polygons)
        .collect();
    for slot in 1..=105 {
        let tr = handle_project_discovery(
            &ctx,
            &mut sess,
            "ProjectDiscovery",
            "new_training_task",
            &[PyRep::Integer(slot)],
            &kw,
        )
        .unwrap()
        .unwrap();
        let sol = tr.dict_get("solution").expect("training solution");
        let decoded = ops::extract_submission_polygons(sol)
            .expect("training solution must decode to valid polygons");
        let expected_wrapped: Vec<Vec<[f64; 2]>> = dataset::V24_TRAINING_SAMPLES
            [((slot - 1) as usize) % dataset::V24_TRAINING_SAMPLES.len()]
        .ground_truth_polygons
        .iter()
        .map(|p| p.to_vec())
        .collect();
        assert_eq!(
            decoded, expected_wrapped,
            "new_training_task({slot}) must decode to wrapped V24_TRAINING_SAMPLES"
        );
        for (panel_idx, gt_polys) in live_panel_gts.iter().enumerate() {
            assert_ne!(
                &decoded,
                gt_polys,
                "new_training_task({slot}) must never expose live panel {} ground truth",
                panel_idx + 1
            );
        }
        if slot <= 6 || slot == 101 || slot == 105 {
            let tr_url = tr.dict_get("url").and_then(|v| v.as_str()).unwrap().to_string();
            assert!(tr_url.starts_with(dataset::OFFLINE_URI_PREFIX));
            let tr_data = handle_project_discovery(
                &ctx,
                &mut sess,
                "ProjectDiscovery",
                "get_data_from_url",
                &[PyRep::String(tr_url)],
                &kw,
            )
            .unwrap()
            .unwrap();
            let tr_json: serde_json::Value =
                serde_json::from_str(tr_data.as_str().unwrap()).expect("training JSON");
            assert_eq!(tr_json["task_type"], "training");
            assert_eq!(tr_json["task_number"], slot);
            assert!(tr_json.get("solution").is_none());
            assert!(tr_json.get("ground_truth_polygons").is_none());

            // Training asset URIs (.png / _thumb.png) emitted in the training descriptor must also resolve.
            for asset_key in ["image_url", "thumbnail_url"] {
                let asset_uri = tr_json["assets"][asset_key]
                    .as_str()
                    .expect("training asset URI")
                    .to_string();
                let asset_data = handle_project_discovery(
                    &ctx,
                    &mut sess,
                    "ProjectDiscovery",
                    "get_data_from_url",
                    &[PyRep::String(asset_uri)],
                    &kw,
                )
                .unwrap()
                .unwrap();
                let asset_json: serde_json::Value =
                    serde_json::from_str(asset_data.as_str().unwrap()).expect("training asset JSON");
                assert_eq!(asset_json["task_type"], "training");
                assert_eq!(asset_json["task_number"], slot);
                assert!(asset_json.get("solution").is_none());
            }
        }
    }
    for bad_tr_uri in [
        format!(
            "{}{}/training/nonexistent-uuid",
            dataset::OFFLINE_URI_PREFIX,
            ACTIVE_PROJECT_ID
        ),
        format!(
            "{}{}/training/{}/extra",
            dataset::OFFLINE_URI_PREFIX,
            ACTIVE_PROJECT_ID,
            dataset::V24_TRAINING_SAMPLES[0].sample_uuid
        ),
        format!(
            "{}other-project/training/{}",
            dataset::OFFLINE_URI_PREFIX,
            dataset::V24_TRAINING_SAMPLES[0].sample_uuid
        ),
        format!(
            "{}assets/{}/nested/{}.png",
            dataset::OFFLINE_URI_PREFIX,
            ACTIVE_PROJECT_ID,
            dataset::V24_TRAINING_SAMPLES[0].sample_uuid
        ),
        format!(
            "{}assets/other-project/{}.png",
            dataset::OFFLINE_URI_PREFIX,
            dataset::V24_TRAINING_SAMPLES[0].sample_uuid
        ),
        // PD-R4-01: Multi-byte 36-byte UTF-8 UUID strings straddling byte boundaries 13 and 24 must
        // cleanly return InvalidTaskUrl without panicking on both /training/ and /assets/ paths.
        format!(
            "{}{}/training/7f000000-a\u{00e9}\u{00e9}0000000000000000000000",
            dataset::OFFLINE_URI_PREFIX,
            ACTIVE_PROJECT_ID
        ),
        format!(
            "{}{}/training/7f000000-0000-4000-8000\u{00e9}0000000000",
            dataset::OFFLINE_URI_PREFIX,
            ACTIVE_PROJECT_ID
        ),
        format!(
            "{}assets/{}/7f000000-a\u{00e9}\u{00e9}0000000000000000000000.png",
            dataset::OFFLINE_URI_PREFIX,
            ACTIVE_PROJECT_ID
        ),
        format!(
            "{}assets/{}/7f000000-0000-4000-8000\u{00e9}0000000000_thumb.png",
            dataset::OFFLINE_URI_PREFIX,
            ACTIVE_PROJECT_ID
        ),
    ] {
        let bad_tr_err = handle_project_discovery(
            &ctx,
            &mut sess,
            "ProjectDiscovery",
            "get_data_from_url",
            &[PyRep::String(bad_tr_uri)],
            &kw,
        )
        .unwrap()
        .unwrap_err();
        assert_eq!(bad_tr_err.code, err_invalid_task_url);
    }
    assert_eq!(
        dataset::decode_training_sample_uuid(&dataset::training_sample_uuid(0)),
        Some((1, dataset::V24_TRAINING_SAMPLES[0].sample_uuid.to_string()))
    );
    assert_eq!(
        dataset::decode_training_sample_uuid(&dataset::training_sample_uuid(-5)),
        Some((1, dataset::V24_TRAINING_SAMPLES[0].sample_uuid.to_string()))
    );

    // Live task at task_idx = 10_006 must resolve its offline asset URIs as live "standard",
    // never colliding with wrapped training slot 6.
    let mut gm_sess = auth_session(2, 90_000_002, 98_000_001, 30_000_142);
    gm_sess.role |= eve_machonet::service_roles::ROLE_GML;
    handle_project_discovery(
        &ctx,
        &mut gm_sess,
        "ProjectDiscovery",
        "fix_task_id",
        &[PyRep::Integer(10_006)],
        &kw,
    )
    .unwrap()
    .unwrap();
    let live_10006_raw = handle_project_discovery(
        &ctx,
        &mut gm_sess,
        "ProjectDiscovery",
        "get_data_from_url",
        &[PyRep::String(format!(
            "https://projectdiscovery.eveonline.com/{ACTIVE_PROJECT_ID}/tasks/10006"
        ))],
        &kw,
    )
    .unwrap()
    .unwrap();
    let live_10006: serde_json::Value =
        serde_json::from_str(live_10006_raw.as_str().unwrap()).unwrap();
    assert_eq!(live_10006["task_type"], "standard");
    assert_eq!(live_10006["task_number"], 10_006);
    for asset_key in ["image_url", "thumbnail_url"] {
        let asset_uri = live_10006["assets"][asset_key].as_str().unwrap().to_string();
        let resolved_raw = handle_project_discovery(
            &ctx,
            &mut gm_sess,
            "ProjectDiscovery",
            "get_data_from_url",
            &[PyRep::String(asset_uri)],
            &kw,
        )
        .unwrap()
        .unwrap();
        let resolved: serde_json::Value =
            serde_json::from_str(resolved_raw.as_str().unwrap()).unwrap();
        assert_eq!(resolved["task_type"], "standard");
        assert_eq!(resolved["task_number"], 10_006);
    }

    // Sweep all 25 curated panels: get_data_from_url must never leak clusters[*].{center_norm,center,radius}
    // or answer polygon fields, while resolving task URL and offline .png / _thumb.png asset URIs.
    for idx in 1..=25 {
        let t = handle_project_discovery(&ctx, &mut sess, "ProjectDiscovery", "get_new_task", &[], &kw)
            .unwrap()
            .unwrap();
        assert_eq!(t.dict_get("task_number").and_then(|v| v.as_i64()), Some(idx));
        let url = t.dict_get("url").and_then(|v| v.as_str()).unwrap().to_string();
        let raw = handle_project_discovery(
            &ctx,
            &mut sess,
            "ProjectDiscovery",
            "get_data_from_url",
            &[PyRep::String(url)],
            &kw,
        )
        .unwrap()
        .unwrap();
        let val: serde_json::Value = serde_json::from_str(raw.as_str().unwrap()).expect("panel JSON");
        assert!(val.get("control_solution").is_none(), "panel {idx} leaked control_solution");
        assert!(val.get("crowd_consensus_polygons").is_none());
        assert!(val.get("reference_polygons").is_none());
        assert!(val.get("ground_truth_polygons").is_none());
        let clusters = val["clusters"].as_array().expect("clusters array");
        assert!(clusters.len() >= 2, "panel {idx} clusters len < 2");
        for c in clusters {
            assert!(c.get("id").is_some(), "panel {idx} missing cluster id");
            assert!(c.get("name").is_some(), "panel {idx} missing cluster name");
            assert!(c.get("events").is_some(), "panel {idx} missing cluster events");
            assert!(c.get("center_norm").is_none(), "panel {idx} leaked center_norm");
            assert!(c.get("center").is_none(), "panel {idx} leaked center");
            assert!(c.get("radius").is_none(), "panel {idx} leaked radius");
        }
        let img_url = val["assets"]["image_url"].as_str().unwrap().to_string();
        let thumb_url = val["assets"]["thumbnail_url"].as_str().unwrap().to_string();
        for asset_url in [img_url, thumb_url] {
            let asset_raw = handle_project_discovery(
                &ctx,
                &mut sess,
                "ProjectDiscovery",
                "get_data_from_url",
                &[PyRep::String(asset_url)],
                &kw,
            )
            .unwrap()
            .unwrap();
            let asset_val: serde_json::Value =
                serde_json::from_str(asset_raw.as_str().unwrap()).expect("asset JSON");
            assert_eq!(asset_val["task_number"], idx);
            for c in asset_val["clusters"].as_array().unwrap() {
                assert!(c.get("center_norm").is_none());
                assert!(c.get("center").is_none());
                assert!(c.get("radius").is_none());
            }
        }
    }
}

#[test]
fn project_discovery_crowd_consensus_enforces_account_quorum_via_rpc() {
    let ctx = test_ctx();
    ctx.set_clock(std::sync::Arc::new(
        eve_db::clock::VirtualServerClock::with_fixed_base(1_800_000_000),
    ));
    let kw = HashMap::new();

    // Account 1 owns two distinct characters (char_a, char_b); Account 2 owns char_c.
    let uid1 = ctx.db.provision_player_account("pd_multi_char_acc1", "pw");
    let uid2 = ctx.db.provision_player_account("pd_multi_char_acc2", "pw");
    let char_a = ctx
        .db
        .create_character(uid1, "Analyst Alpha", 1, 1, 11, 17, &ctx.sde)
        .expect("char_a")
        .character_id;
    let char_b = ctx
        .db
        .create_character(uid1, "Analyst Beta", 1, 1, 11, 17, &ctx.sde)
        .expect("char_b")
        .character_id;
    let char_c = ctx
        .db
        .create_character(uid2, "Analyst Gamma", 1, 1, 11, 17, &ctx.sde)
        .expect("char_c")
        .character_id;

    let mut sess_a = auth_session(uid1, char_a, 98_000_001, 30_000_142);
    // Even if a synthetic caller supplied a different session user_id for char_b, DB ownership (uid1) wins.
    let mut sess_b_spoofed_uid = auth_session(uid2 + 999, char_b, 98_000_001, 30_000_142);
    let mut sess_c = auth_session(uid2, char_c, 98_000_001, 30_000_142);

    let gt1 = PyRep::String(serde_json::json!({ "polygons": ops::dataset_reference_polygons(1) }).to_string());
    for s in [&mut sess_a, &mut sess_b_spoofed_uid, &mut sess_c] {
        handle_project_discovery(&ctx, s, "ProjectDiscovery", "get_new_task", &[], &kw)
            .unwrap()
            .unwrap();
    }

    // char_a and char_b (same account uid1) submit exact GT on task 1 -> neither locks crowd consensus.
    let res_a = handle_project_discovery(
        &ctx,
        &mut sess_a,
        "ProjectDiscovery",
        "post_classification",
        &[PyRep::Integer(1), gt1.clone()],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(res_a.dict_get("AK_Reward").and_then(|v| v.as_i64()), Some(20));

    let res_b = handle_project_discovery(
        &ctx,
        &mut sess_b_spoofed_uid,
        "ProjectDiscovery",
        "post_classification",
        &[PyRep::Integer(1), gt1.clone()],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(res_b.dict_get("AK_Reward").and_then(|v| v.as_i64()), Some(20));

    ctx.db.with_snapshot(|snap| {
        let store = load_discovery_store(snap);
        assert!(
            !store.task_consensus_by_index.contains_key(&1),
            "2 characters on the same account must NOT lock crowd consensus"
        );
        assert!(ops::load_crowd_consensus_polygons(&store, 1).is_none());
        assert_eq!(
            ops::snapshot_grading_reference(snap, 1),
            ops::GradingReference::StandardWithGroundTruth(None)
        );
    });

    // Synthetic sessions without snap.characters entries sharing SessionState.user_id = 555 also count as 1 account on task 2.
    ctx.advance_secs(MIN_SUBMISSION_INTERVAL_SECS);
    let gt2 = PyRep::String(serde_json::json!({ "polygons": ops::dataset_reference_polygons(2) }).to_string());
    let mut syn_1 = auth_session(555, 95_000_001, 98_000_001, 30_000_142);
    let mut syn_2 = auth_session(555, 95_000_002, 98_000_001, 30_000_142);
    for s in [&mut syn_1, &mut syn_2] {
        handle_project_discovery(&ctx, s, "ProjectDiscovery", "get_new_task", &[], &kw)
            .unwrap()
            .unwrap();
        handle_project_discovery(&ctx, s, "ProjectDiscovery", "get_new_task", &[], &kw)
            .unwrap()
            .unwrap();
        handle_project_discovery(
            &ctx,
            s,
            "ProjectDiscovery",
            "post_classification",
            &[PyRep::Integer(2), gt2.clone()],
            &kw,
        )
        .unwrap()
        .unwrap();
    }
    ctx.db.with_snapshot(|snap| {
        let store = load_discovery_store(snap);
        assert!(
            !store.task_consensus_by_index.contains_key(&2),
            "2 synthetic chars sharing SessionState.user_id must NOT lock crowd consensus"
        );
    });

    // Second distinct account (uid2 / char_c) agrees -> consensus locks immediately!
    let res_c = handle_project_discovery(
        &ctx,
        &mut sess_c,
        "ProjectDiscovery",
        "post_classification",
        &[PyRep::Integer(1), gt1],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(res_c.dict_get("AK_Reward").and_then(|v| v.as_i64()), Some(20));
    ctx.db.with_snapshot(|snap| {
        let store = load_discovery_store(snap);
        assert_eq!(store.task_consensus_by_index.get(&1), Some(&true));
        assert_eq!(
            ops::load_crowd_consensus_polygons(&store, 1),
            Some(ops::dataset_reference_polygons(1))
        );
    });

    // PD-R3-01 RPC path: pre-upgrade disjoint crowd_consensus_polygons on task 3 is stripped
    // when Account 2 (char_c) submits exact GT, without falsely locking on 1 valid vote.
    ctx.advance_secs(MIN_SUBMISSION_INTERVAL_SECS);
    ctx.db.with_mut_snapshot(|snap| {
        let mut store = load_discovery_store(snap);
        let mut legacy_task = ops::build_sample_task(3, ACTIVE_PROJECT_ID, 10);
        let mut val: serde_json::Value =
            serde_json::from_str(legacy_task.payload_json.as_deref().unwrap()).unwrap();
        val["crowd_consensus_polygons"] =
            serde_json::json!([[[0.02, 0.02], [0.09, 0.02], [0.09, 0.09], [0.02, 0.09]]]);
        legacy_task.payload_json = Some(val.to_string());
        store.tasks.insert(3, legacy_task);
        save_discovery_store(snap, &store);
        snap.seasons_and_campaigns.project_discovery_votes.insert(
            3,
            ops::TaskVoteBucket {
                submissions: vec![(char_a, [0.055, 0.055], true)],
                consensus_centroid: Some([0.055, 0.055]),
                ..Default::default()
            },
        );
    });
    for s in [&mut sess_c, &mut sess_a] {
        for _ in 0..2 {
            let t = handle_project_discovery(&ctx, s, "ProjectDiscovery", "get_new_task", &[], &kw)
                .unwrap()
                .unwrap();
            if t.dict_get("task_number").and_then(|v| v.as_i64()) == Some(3) {
                break;
            }
        }
    }
    let gt3 = ops::dataset_reference_polygons(3);
    let gt3_rep = PyRep::String(serde_json::json!({ "polygons": gt3 }).to_string());
    let rpc_c3 = handle_project_discovery(
        &ctx,
        &mut sess_c,
        "ProjectDiscovery",
        "post_classification",
        &[PyRep::Integer(3), gt3_rep.clone()],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(rpc_c3.dict_get("AK_Reward").and_then(|v| v.as_i64()), Some(20));
    ctx.db.with_snapshot(|snap| {
        let store = load_discovery_store(snap);
        assert!(!store.task_consensus_by_index.contains_key(&3));
        assert!(ops::load_crowd_consensus_polygons(&store, 3).is_none());
    });
    let rpc_a3 = handle_project_discovery(
        &ctx,
        &mut sess_a,
        "ProjectDiscovery",
        "post_classification",
        &[PyRep::Integer(3), gt3_rep],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(rpc_a3.dict_get("AK_Reward").and_then(|v| v.as_i64()), Some(20));
    ctx.db.with_snapshot(|snap| {
        let store = load_discovery_store(snap);
        assert_eq!(store.task_consensus_by_index.get(&3), Some(&true));
        assert_eq!(ops::load_crowd_consensus_polygons(&store, 3), Some(gt3));
    });
}
