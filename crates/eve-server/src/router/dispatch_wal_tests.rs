#[tokio::test]
async fn test_failed_wal_write_restores_before_image_without_poisoning_subsequent_txs() {
    let sqlite_path = std::env::temp_dir().join(format!(
        "evomu_cow_sqlite_recover_{}.sqlite",
        std::process::id()
    ));
    let sqlite_wal = std::path::PathBuf::from(format!("{}-wal", sqlite_path.display()));
    let sqlite_shm = std::path::PathBuf::from(format!("{}-shm", sqlite_path.display()));
    let _ = std::fs::remove_file(&sqlite_path);
    let _ = std::fs::remove_file(&sqlite_wal);
    let _ = std::fs::remove_file(&sqlite_shm);

    let repo = eve_db::WorldRepository::open_sqlite(&sqlite_path).expect("open_sqlite");
    // Inject a SQLite commit failure on the next non-empty transaction.
    repo.set_fault_plan_for_test(eve_db::TxFaultPlan::FailAtCommit);

    let first_err: Result<(), String> = repo.try_with_mut_snapshot(|snap| {
        snap.service_state_blobs
            .insert("first_tx".into(), "should_rollback".into());
        Ok(())
    });
    assert!(first_err.is_err(), "failed SQLite commit must fail the transaction");
    repo.with_snapshot(|snap| {
        assert!(
            !snap.service_state_blobs.contains_key("first_tx"),
            "failed SQLite tx must restore pre-tx snapshot"
        );
    });

    // TxFaultPlan is single-use; subsequent transactions commit cleanly without poison.
    repo.with_mut_snapshot(|snap| {
        snap.service_state_blobs
            .insert("second_tx".into(), "committed_ok".into());
    });
    repo.with_snapshot(|snap| {
        assert_eq!(
            snap.service_state_blobs.get("second_tx").map(String::as_str),
            Some("committed_ok")
        );
    });

    drop(repo);
    let _ = std::fs::remove_file(&sqlite_path);
    let _ = std::fs::remove_file(&sqlite_wal);
    let _ = std::fs::remove_file(&sqlite_shm);
}

fn issue_874_make_session(session_id: u64, user_id: u64, char_id: i64, corp_id: i64) -> eve_machonet::SessionState {
    let mut sess = eve_machonet::SessionState::new(session_id);
    sess.user_id = Some(user_id);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(corp_id);
    sess.solar_system_id = Some(30_000_142);
    sess
}

#[tokio::test]
async fn test_issue_874_ignored_try_with_mut_snapshot_failure_poisons_rpc_without_poisoning_next_rpc() {
    let db_path = std::env::temp_dir().join(format!(
        "evomu_874_multiwrite_poison_{}.sqlite",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&db_path);

    let seed_ctx = crate::router::ServerContext::with_repository(std::sync::Arc::new(
        eve_db::WorldRepository::with_demo_seed(),
    ));
    let char_id = 90_000_001i64;
    let mut ch = seed_ctx.db.get_character(char_id).expect("demo char");
    let uid = ch.user_id;
    let corp_id = 98_000_874i64;
    ch.corporation_id = corp_id;
    ch.balance = eve_db::IskCents::from_isk(5_000_000);
    let mut corp = seed_ctx
        .db
        .with_snapshot(|s| s.corporations.get(&corp_id).cloned())
        .unwrap_or_else(|| {
            let mut c = eve_db::CorporationRecord::default();
            c.corporation_id = corp_id;
            c.name = "Issue874 Corp".into();
            c.ticker = "I874".into();
            c
        });
    corp.ceo_id = char_id;
    corp.members.insert(char_id);
    corp.member_roles.insert(char_id, u64::MAX);
    corp.credit_division(1, eve_db::IskCents::from_isk(5_000_000));
    seed_ctx.db.with_mut_snapshot(|s| {
        s.characters.insert(char_id, ch);
        s.corporations.insert(corp_id, corp);
    });
    seed_ctx.db.save_to_sqlite(&db_path).expect("save_to_sqlite");

    let ctx = crate::router::ServerContext::from_sqlite(&db_path).expect("from_sqlite");
    ctx.db
        .acquire_online_lock(uid, 95_874, Some(char_id), true, ctx.now_unix())
        .expect("online lock");
    let mut sess = issue_874_make_session(95_874, uid, char_id, corp_id);

    // Abort the corp ISK debit + ad commit inside `corpRecProxy.CreateRecruitmentAd` via SQLite
    // `domain_rows` triggers, ensuring both rollback cleanly and poison any ignored subsequent writes.
    let ads_before = ctx
        .db
        .with_snapshot(|s| s.fleet_and_social_ops.corp_recruitment_ads.len());
    let gov_ads_before = ctx.db.with_snapshot(|s| {
        s.corp_governance
            .get(&corp_id)
            .map_or(0, |g| g.recruitment_ads.len())
    });
    ctx.db.with_sqlite_conn(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER abort_874_corp_ad_ins BEFORE INSERT ON domain_rows WHEN NEW.domain = 'service_domains.fleet_and_social_ops' BEGIN SELECT RAISE(ABORT, 'abort_874_corp_ad_fee'); END;\
             CREATE TRIGGER abort_874_corp_ad_upd BEFORE UPDATE ON domain_rows WHEN NEW.domain = 'service_domains.fleet_and_social_ops' BEGIN SELECT RAISE(ABORT, 'abort_874_corp_ad_fee'); END;",
        )
        .unwrap();
    });

    let err = ctx
        .dispatch_rpc(
            &mut sess,
            "corpRecProxy",
            None,
            "CreateRecruitmentAd",
            &[
                eve_proto::PyRep::Integer(7),
                eve_proto::PyRep::Integer(1),
                eve_proto::PyRep::Integer(1),
                eve_proto::PyRep::String("Must roll back".into()),
                eve_proto::PyRep::List(vec![]),
                eve_proto::PyRep::String("PoisTest Ad".into()),
                eve_proto::PyRep::Integer(0),
                eve_proto::PyRep::Integer(0),
                eve_proto::PyRep::Integer(0),
            ],
            &std::collections::HashMap::new(),
            None,
        )
        .await
        .expect_err("SQLite trigger abort in CreateRecruitmentAd must roll back and fail dispatch");
    assert_eq!(err.code, "PersistenceFailure");
    assert!(err.message.contains("abort_874_corp_ad_fee"));
    assert_eq!(
        ctx.db.get_character(char_id).unwrap().balance,
        eve_db::IskCents::from_isk(5_000_000),
        "character personal balance must never be touched"
    );
    assert_eq!(
        ctx.db
            .with_snapshot(|s| s.corporations[&corp_id].division_balance(1)),
        eve_db::IskCents::from_isk(5_000_000),
        "corp division 1 balance must be rolled back"
    );
    assert_eq!(
        ctx.db
            .with_snapshot(|s| s.fleet_and_social_ops.corp_recruitment_ads.len()),
        ads_before,
        "failed CreateRecruitmentAd must not commit a free recruitment ad"
    );
    assert_eq!(
        ctx.db.with_snapshot(|s| {
            s.corp_governance
                .get(&corp_id)
                .map_or(0, |g| g.recruitment_ads.len())
        }),
        gov_ads_before,
        "corp_governance must not record an ad after aborted CreateRecruitmentAd"
    );

    // Also verify ignored `try_with_mut_snapshot` errors inside a dispatch scope poison subsequent writes.
    let scope_874 = std::sync::Arc::new(crate::router::cache_notifications::DispatchScope::new(
        Some(char_id),
        &*ctx.pending_notifications,
        &ctx.notify_tx,
    ));
    let scoped_ctx = ctx.with_dispatch_scope(std::sync::Arc::clone(&scope_874));
    let poison_res: Result<eve_proto::PyRep, eve_proto::BridgeRpcError> = {
        let _ = scoped_ctx
            .db
            .try_with_mut_snapshot(|s| -> Result<(), eve_proto::BridgeRpcError> {
                s.fleet_and_social_ops
                    .corp_recruitment_ads
                    .push(eve_db::CorpRecruitmentAd {
                        ad_id: 99_874,
                        corp_id,
                        title: "trigger_poison".into(),
                        description: "trigger_poison".into(),
                        type_mask: 1,
                        recruiter_id: char_id,
                        recruiters: vec![char_id],
                        created_unix: 0,
                        expiry_unix: 100,
                        days: 1,
                        lang_mask: 0,
                    });
                Ok(())
            });
        let second_res = scoped_ctx.db.try_with_mut_snapshot(
            |s| -> Result<(), eve_proto::BridgeRpcError> {
                s.service_state_blobs
                    .insert("poison_874_second_write".into(), "should_skip".into());
                Ok(())
            },
        );
        assert!(
            second_res.is_err(),
            "second write after ignored tx failure must be aborted by poison"
        );
        if let Some(msg) = eve_db::DispatchTxScope::check_tx_poisoned(scope_874.as_ref()) {
            Err(eve_proto::BridgeRpcError {
                code: "PersistenceFailure".into(),
                message: msg,
                client_error: None,
            })
        } else {
            Ok(eve_proto::PyRep::None)
        }
    };
    let poison_err = poison_res.expect_err("ignored try_with_mut_snapshot failure must poison RPC scope");
    assert_eq!(poison_err.code, "PersistenceFailure");
    assert!(poison_err.message.contains("abort_874_corp_ad_fee"));
    assert!(
        ctx.db
            .with_snapshot(|s| !s.service_state_blobs.contains_key("poison_874_second_write")),
        "poisoned second write must not commit"
    );

    // Clear the fault and verify subsequent independent RPCs on the same context/session succeed.
    ctx.db.with_sqlite_conn(|conn| {
        conn.execute_batch("DROP TRIGGER abort_874_corp_ad_ins; DROP TRIGGER abort_874_corp_ad_upd;")
            .unwrap();
    });
    let ok_res = ctx
        .dispatch_rpc(
            &mut sess,
            "corpRecProxy",
            None,
            "CreateRecruitmentAd",
            &[
                eve_proto::PyRep::Integer(7),
                eve_proto::PyRep::Integer(1),
                eve_proto::PyRep::Integer(1),
                eve_proto::PyRep::String("Should succeed".into()),
                eve_proto::PyRep::List(vec![]),
                eve_proto::PyRep::String("Clean Ad".into()),
                eve_proto::PyRep::Integer(0),
                eve_proto::PyRep::Integer(0),
                eve_proto::PyRep::Integer(0),
            ],
            &std::collections::HashMap::new(),
            None,
        )
        .await;
    assert!(ok_res.is_ok(), "next independent RPC must not remain poisoned: {ok_res:?}");
    let ok_rep = ok_res.unwrap();
    assert_eq!(ok_rep.dict_get("title").and_then(|v| v.as_str()), Some("Clean Ad"));
    assert_eq!(
        ctx.db
            .with_snapshot(|s| s.corporations[&corp_id].division_balance(1)),
        eve_db::IskCents::from_isk(4_750_000),
    );

    drop(ctx);
    let _ = std::fs::remove_file(&db_path);
}

#[tokio::test]
async fn test_issue_874_staged_notifications_discarded_for_caller_and_bystander_on_failure() {
    let sqlite_path = std::env::temp_dir().join(format!(
        "evomu_874_notify_stage_{}.sqlite",
        std::process::id()
    ));
    let sqlite_wal = std::path::PathBuf::from(format!("{}-wal", sqlite_path.display()));
    let sqlite_shm = std::path::PathBuf::from(format!("{}-shm", sqlite_path.display()));
    let _ = std::fs::remove_file(&sqlite_path);
    let _ = std::fs::remove_file(&sqlite_wal);
    let _ = std::fs::remove_file(&sqlite_shm);

    let seed = eve_db::WorldRepository::with_demo_seed();
    let char_a = 90_000_001i64;
    let char_b = 90_000_874i64;
    let ch_a = seed.get_character(char_a).expect("demo char");
    let uid_a = ch_a.user_id;
    let uid_b = uid_a + 10_874;
    let mut ch_b = ch_a.clone();
    ch_b.character_id = char_b;
    ch_b.user_id = uid_b;
    ch_b.name = "Bystander874".into();
    let acct_a = seed
        .with_snapshot(|s| s.accounts.values().find(|a| a.user_id == uid_a).cloned())
        .expect("acct_a");
    let mut acct_b = acct_a.clone();
    acct_b.user_id = uid_b;
    acct_b.username = "bystander874".into();

    let repo = eve_db::WorldRepository::open_sqlite(&sqlite_path).expect("sqlite repo");
    let ctx = crate::router::ServerContext::with_repository(std::sync::Arc::new(repo));
    ctx.db.with_mut_snapshot(|s| {
        s.accounts.insert(acct_a.username.clone(), acct_a);
        s.accounts.insert(acct_b.username.clone(), acct_b);
        s.characters.insert(char_a, ch_a);
        s.characters.insert(char_b, ch_b);
    });
    ctx.db
        .acquire_online_lock(uid_a, 96_001, Some(char_a), true, ctx.now_unix())
        .expect("lock a");
    ctx.db
        .acquire_online_lock(uid_b, 96_002, Some(char_b), true, ctx.now_unix())
        .expect("lock b");

    // Pre-existing notifications before the failed dispatch scope must be preserved.
    ctx.notify(
        crate::router::NotificationTarget::Character(char_b),
        "PreExistingBystander",
        "charid",
        vec![],
    );
    let mut notify_rx = ctx.notify_tx.subscribe();

    // Inject a SQLite commit failure so `try_with_mut_snapshot` fails while caller & non-caller notifications are emitted.
    ctx.db
        .set_fault_plan_for_test(eve_db::TxFaultPlan::FailAtCommit);

    let scope_fail = std::sync::Arc::new(crate::router::cache_notifications::DispatchScope::new(
        Some(char_a),
        &*ctx.pending_notifications,
        &ctx.notify_tx,
    ));
    let scoped_fail = ctx.with_dispatch_scope(std::sync::Arc::clone(&scope_fail));
    let fail_outcome: Result<(), eve_proto::BridgeRpcError> = {
        scoped_fail.notify(
            crate::router::NotificationTarget::Character(char_a),
            "ShouldDropCaller",
            "charid",
            vec![],
        );
        scoped_fail.notify(
            crate::router::NotificationTarget::Character(char_b),
            "ShouldDropBystander",
            "charid",
            vec![],
        );
        crate::router::notify_registry::emit_typed_char_with_db(
            &scoped_fail.db,
            Some(&*scoped_fail.pending_notifications),
            Some(&scoped_fail.notify_tx),
            char_b,
            crate::router::notify_registry::OnContactLoggedOn { char_id: char_a },
        );
        let _ = scoped_fail.db.try_with_mut_snapshot(|s| -> Result<(), String> {
            s.char_notes.insert((char_a, 874), "rolled back".into());
            Ok(())
        });
        if let Some((code, msg)) = scope_fail.take_tx_error() {
            scope_fail.discard_staged_notifications();
            Err(eve_proto::BridgeRpcError {
                code,
                message: msg,
                client_error: None,
            })
        } else {
            Ok(())
        }
    };
    assert_eq!(fail_outcome.unwrap_err().code, "PersistenceFailure");
    assert!(
        notify_rx.try_recv().is_err(),
        "failed RPC must not broadcast staged notifications on notify_tx"
    );
    {
        let queues = ctx.pending_notifications.read().unwrap();
        assert!(!queues.contains_key(&char_a));
        let b_events: Vec<&str> = queues[&char_b].iter().map(|n| n.event.as_str()).collect();
        assert_eq!(b_events, vec!["PreExistingBystander"]);
    }

    // Fault plan is single-use and was consumed by the failed commit; confirm a succeeding dispatch scope flushes caller + bystander notifications.
    let scope_ok = std::sync::Arc::new(crate::router::cache_notifications::DispatchScope::new(
        Some(char_a),
        &*ctx.pending_notifications,
        &ctx.notify_tx,
    ));
    let scoped_ok = ctx.with_dispatch_scope(std::sync::Arc::clone(&scope_ok));
    let ok_outcome: Result<(), eve_proto::BridgeRpcError> = {
        scoped_ok.notify(
            crate::router::NotificationTarget::Character(char_b),
            "CommittedBystander",
            "charid",
            vec![],
        );
        scoped_ok.db.with_mut_snapshot(|s| {
            s.char_notes.insert((char_a, 875), "committed".into());
        });
        if eve_db::DispatchTxScope::check_tx_poisoned(scope_ok.as_ref()).is_none() {
            crate::router::cache_notifications::flush_staged_dispatch_notifications(
                Some(scope_ok.as_ref()),
                &*scoped_ok.pending_notifications,
                &scoped_ok.notify_tx,
            );
        }
        Ok(())
    };
    assert!(ok_outcome.is_ok());
    let (rx_cid, rx_notif) = notify_rx.try_recv().expect("live notify_tx on commit");
    assert_eq!(rx_cid, char_b);
    assert_eq!(rx_notif.event, "CommittedBystander");
    let b_events: Vec<String> = ctx.pending_notifications.read().unwrap()[&char_b]
        .iter()
        .map(|n| n.event.clone())
        .collect();
    assert_eq!(b_events, vec!["PreExistingBystander", "CommittedBystander"]);

    drop(ctx);
    let _ = std::fs::remove_file(&sqlite_path);
    let _ = std::fs::remove_file(&sqlite_wal);
    let _ = std::fs::remove_file(&sqlite_shm);
}

#[test]
fn test_issue_874_rehydrate_preserves_live_runtime_maps_on_checkpoint_sql_error() {
    let db_path = std::env::temp_dir().join(format!(
        "evomu_874_rehydrate_err_{}.sqlite",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&db_path);

    let seed_ctx = crate::router::ServerContext::with_repository(std::sync::Arc::new(
        eve_db::WorldRepository::with_demo_seed(),
    ));
    seed_ctx.db.save_to_sqlite(&db_path).expect("save_to_sqlite");
    let ctx = crate::router::ServerContext::from_sqlite(&db_path).expect("from_sqlite");

    // Seed live runtime state across checkpointed and crash-lost maps.
    ctx.active_moon_probes
        .write()
        .unwrap()
        .push(crate::router::ActiveMoonSurveyProbe {
            probe_id: 874,
            probe_type_id: 22_778,
            owner_char_id: 90_000_001,
            solar_system_id: 30_000_142,
            hit_moon_id: None,
            arrival_unix_secs: 1_800_000_060,
        });
    assert!(ctx.mark_signature_scanned(90_000_001, 30_000_142, 874));
    ctx.systems.set_persisted_system_sim_time_s(30_000_142, 123.5);
    crate::router::session_transition::seed_session_change_timer(
        &ctx,
        98_874,
        crate::router::session_transition::SessionChangeTimerState {
            expires_unix: 1_800_000_060,
            system_id: 30_000_142,
            started_tick: 1,
            reason: "stargate_jump".into(),
        },
    );

    // Replace `system_checkpoint` with an incompatible view so `load_checkpoints_into_ctx` errors.
    ctx.db.with_sqlite_conn(|conn| {
        conn.execute_batch(
            "DROP TABLE IF EXISTS system_checkpoint; CREATE VIEW system_checkpoint AS SELECT 1 AS broken_col;",
        )
        .unwrap();
    });

    ctx.rehydrate_runtime_from_db();

    assert!(
        ctx.active_moon_probes
            .read()
            .unwrap()
            .iter()
            .any(|p| p.probe_id == 874 && p.solar_system_id == 30_000_142),
        "checkpoint read error must not wipe active_moon_probes (#874)"
    );
    assert!(
        ctx.has_scanned_signature(90_000_001, 30_000_142, 874),
        "checkpoint read error must not wipe DB-owned scanned_signatures (#874)"
    );
    assert_eq!(
        ctx.systems.persisted_system_sim_time_s(30_000_142),
        123.5,
        "checkpoint read error must not reset persisted_system_sim_times_s (#874)"
    );
    assert!(
        crate::router::session_transition::get_session_change_timer(&ctx, 98_874).is_some(),
        "checkpoint read error must not clear live session_change_timers via fallback default apply (#874)"
    );

    drop(ctx);
    let _ = std::fs::remove_file(&db_path);
}

#[tokio::test]
async fn test_issue_1583_concurrent_dispatch_scopes_isolate_tx_poison_and_staging() {
    let sqlite_path = std::env::temp_dir().join(format!(
        "evomu_1583_concurrent_scopes_{}.sqlite",
        std::process::id()
    ));
    let sqlite_wal = std::path::PathBuf::from(format!("{}-wal", sqlite_path.display()));
    let sqlite_shm = std::path::PathBuf::from(format!("{}-shm", sqlite_path.display()));
    let _ = std::fs::remove_file(&sqlite_path);
    let _ = std::fs::remove_file(&sqlite_wal);
    let _ = std::fs::remove_file(&sqlite_shm);

    let seed = eve_db::WorldRepository::with_demo_seed();
    let char_a = 90_000_001i64;
    let char_b = 90_001_583i64;
    let ch_a = seed.get_character(char_a).expect("demo char");
    let uid_a = ch_a.user_id;
    let uid_b = uid_a + 11_583;
    let corp_id = ch_a.corporation_id;
    let mut ch_b = ch_a.clone();
    ch_b.character_id = char_b;
    ch_b.user_id = uid_b;
    ch_b.name = "Concurrent1583".into();
    let acct_a = seed
        .with_snapshot(|s| s.accounts.values().find(|a| a.user_id == uid_a).cloned())
        .expect("acct_a");
    let mut acct_b = acct_a.clone();
    acct_b.user_id = uid_b;
    acct_b.username = "concurrent1583".into();

    let repo = eve_db::WorldRepository::open_sqlite(&sqlite_path).expect("sqlite repo");
    let ctx = crate::router::ServerContext::with_repository(std::sync::Arc::new(repo));
    ctx.db.with_mut_snapshot(|s| {
        s.accounts.insert(acct_a.username.clone(), acct_a);
        s.accounts.insert(acct_b.username.clone(), acct_b);
        s.characters.insert(char_a, ch_a);
        s.characters.insert(char_b, ch_b);
    });
    ctx.db
        .acquire_online_lock(uid_a, 98_001, Some(char_a), true, ctx.now_unix())
        .expect("lock a");
    ctx.db
        .acquire_online_lock(uid_b, 98_002, Some(char_b), true, ctx.now_unix())
        .expect("lock b");
    let _ = ctx.drain_notifications_for_char(char_a);
    let _ = ctx.drain_notifications_for_char(char_b);

    let mut notify_rx = ctx.notify_tx.subscribe();
    let scope_a = std::sync::Arc::new(crate::router::cache_notifications::DispatchScope::new(
        Some(char_a),
        &*ctx.pending_notifications,
        &ctx.notify_tx,
    ));
    let scoped_a = ctx.with_dispatch_scope(std::sync::Arc::clone(&scope_a));
    let scope_b = std::sync::Arc::new(crate::router::cache_notifications::DispatchScope::new(
        Some(char_b),
        &*ctx.pending_notifications,
        &ctx.notify_tx,
    ));
    let scoped_b = ctx.with_dispatch_scope(std::sync::Arc::clone(&scope_b));

    let (a_poisoned_tx, a_poisoned_rx) = tokio::sync::oneshot::channel::<()>();
    let (b_committed_tx, b_committed_rx) = tokio::sync::oneshot::channel::<()>();

    let task_a = async {
        scoped_a.notify(
            crate::router::NotificationTarget::Character(char_a),
            "TaskAStaged",
            "charid",
            vec![],
        );
        scoped_a
            .db
            .set_fault_plan_for_test(eve_db::TxFaultPlan::FailAtCommit);
        let res_a = scoped_a.db.try_with_mut_snapshot(|s| -> Result<(), String> {
            s.char_notes.insert((char_a, 1583), "a_rolled_back".into());
            Ok(())
        });
        assert!(res_a.is_err());
        assert!(eve_db::DispatchTxScope::check_tx_poisoned(scope_a.as_ref()).is_some());
        let _ = a_poisoned_tx.send(());
        let _ = b_committed_rx.await;
        scope_a.discard_staged_notifications();
        let _ = scope_a.take_tx_error();
    };

    let task_b = async {
        let _ = a_poisoned_rx.await;
        assert!(eve_db::DispatchTxScope::check_tx_poisoned(scope_b.as_ref()).is_none());
        assert!(ctx.dispatch_scope().is_none());
        for i in 0..140_i64 {
            scoped_b.notify(
                crate::router::NotificationTarget::Character(char_b),
                "TaskBStaged",
                "charid",
                vec![eve_proto::PyRep::Integer(i)],
            );
        }
        scoped_b
            .db
            .try_with_mut_snapshot(|s| -> Result<(), String> {
                s.char_notes.insert((char_b, 1583), "b_committed".into());
                Ok(())
            })
            .expect("sibling DispatchScope must commit cleanly while peer scope is poisoned");
        crate::router::cache_notifications::flush_staged_dispatch_notifications(
            Some(scope_b.as_ref()),
            &*scoped_b.pending_notifications,
            &scoped_b.notify_tx,
        );
        let _ = b_committed_tx.send(());
    };

    tokio::join!(task_a, task_b);

    ctx.db.with_snapshot(|s| {
        assert!(!s.char_notes.contains_key(&(char_a, 1583)));
        assert_eq!(
            s.char_notes.get(&(char_b, 1583)).map(String::as_str),
            Some("b_committed")
        );
    });
    assert!(ctx.drain_notifications_for_char(char_a).is_empty());
    let b_notifs = ctx.drain_notifications_for_char(char_b);
    assert_eq!(
        b_notifs.len(),
        140,
        "sibling active DispatchScope must retain 140 notifications above default 128 cap"
    );
    let mut rx_a = 0usize;
    let mut rx_b = 0usize;
    while let Ok((cid, notif)) = notify_rx.try_recv() {
        if cid == char_a && notif.event == "TaskAStaged" {
            rx_a += 1;
        }
        if cid == char_b && notif.event == "TaskBStaged" {
            rx_b += 1;
        }
    }
    assert_eq!(rx_a, 0);
    assert_eq!(rx_b, 140);

    // Concurrent real `dispatch_rpc` calls on shared `ServerContext` complete cleanly and leave `ctx` unscoped.
    let mut sess_a = issue_874_make_session(98_001, uid_a, char_a, corp_id);
    sess_a.role = eve_machonet::service_roles::ROLE_PLAYER;
    ctx.sync_session(&mut sess_a);
    let mut sess_b = issue_874_make_session(98_002, uid_b, char_b, corp_id);
    sess_b.role = eve_machonet::service_roles::ROLE_PLAYER;
    ctx.sync_session(&mut sess_b);
    let kw = std::collections::HashMap::new();
    let (rpc_a, rpc_b) = tokio::join!(
        ctx.dispatch_rpc(&mut sess_a, "petitioner", None, "MayPetition", &[], &kw, None),
        ctx.dispatch_rpc(&mut sess_b, "petitioner", None, "MayPetition", &[], &kw, None),
    );
    assert!(rpc_a.is_ok(), "concurrent dispatch_rpc A ok: {rpc_a:?}");
    assert!(rpc_b.is_ok(), "concurrent dispatch_rpc B ok: {rpc_b:?}");
    assert!(ctx.dispatch_scope().is_none());

    drop(ctx);
    let _ = std::fs::remove_file(&sqlite_path);
    let _ = std::fs::remove_file(&sqlite_wal);
    let _ = std::fs::remove_file(&sqlite_shm);
}

#[tokio::test]
async fn test_issue_1583_nested_dispatch_rpc_reuses_outer_scope_without_early_flush() {
    let ctx = crate::router::ServerContext::new();
    let char_id = 90_000_001_i64;
    let ch = ctx.db.get_character(char_id).expect("demo char");
    ctx.db
        .acquire_online_lock(ch.user_id, 98_101, Some(char_id), true, ctx.now_unix())
        .expect("online lock");
    let _ = ctx.drain_notifications_for_char(char_id);

    let mut sess = issue_874_make_session(98_101, ch.user_id, char_id, ch.corporation_id);
    sess.role = eve_machonet::service_roles::ROLE_PLAYER;
    ctx.sync_session(&mut sess);
    let kw = std::collections::HashMap::new();

    // 1. Nested `dispatch_rpc` inside an outer `DispatchScope` reuses outer scope (`is_outer_scope == false`)
    //    and defers notification flush until the outer scope completes.
    let scope_outer = std::sync::Arc::new(crate::router::cache_notifications::DispatchScope::new(
        Some(char_id),
        &*ctx.pending_notifications,
        &ctx.notify_tx,
    ));
    let scoped_ctx = ctx.with_dispatch_scope(std::sync::Arc::clone(&scope_outer));
    scoped_ctx.notify(
        crate::router::NotificationTarget::Character(char_id),
        "OuterStagedBeforeNested",
        "charid",
        vec![],
    );
    scoped_ctx
        .dispatch_rpc(&mut sess, "petitioner", None, "MayPetition", &[], &kw, None)
        .await
        .expect("nested MayPetition succeeds inside outer DispatchScope");
    assert_eq!(
        scoped_ctx
            .dispatch_scope()
            .map(crate::router::cache_notifications::DispatchScope::scope_id),
        Some(scope_outer.scope_id())
    );
    assert!(
        ctx.drain_notifications_for_char(char_id).is_empty(),
        "nested dispatch_rpc must NOT flush outer staged notifications prematurely"
    );
    crate::router::cache_notifications::flush_staged_dispatch_notifications(
        Some(scope_outer.as_ref()),
        &*scoped_ctx.pending_notifications,
        &scoped_ctx.notify_tx,
    );
    let flushed: Vec<String> = ctx
        .drain_notifications_for_char(char_id)
        .into_iter()
        .map(|n| n.event)
        .collect();
    assert_eq!(flushed, vec!["OuterStagedBeforeNested".to_string()]);

    // 2. When outer `DispatchScope` is already tx-poisoned, nested `dispatch_rpc` preserves the
    //    poison error for the outer frame and does not flush or clear it early.
    let scope_poison = std::sync::Arc::new(crate::router::cache_notifications::DispatchScope::new(
        Some(char_id),
        &*ctx.pending_notifications,
        &ctx.notify_tx,
    ));
    let scoped_poison = ctx.with_dispatch_scope(std::sync::Arc::clone(&scope_poison));
    scoped_poison.notify(
        crate::router::NotificationTarget::Character(char_id),
        "PoisonedStagedShouldDiscard",
        "charid",
        vec![],
    );
    scoped_poison
        .db
        .set_fault_plan_for_test(eve_db::TxFaultPlan::FailAtCommit);
    let _ = scoped_poison
        .db
        .try_with_mut_snapshot(|s| -> Result<(), String> {
            s.char_notes.insert((char_id, 15830), "poison_nested".into());
            Ok(())
        });
    let inner_err = scoped_poison
        .dispatch_rpc(&mut sess, "petitioner", None, "MayPetition", &[], &kw, None)
        .await
        .expect_err("nested dispatch_rpc reusing poisoned outer scope must abort writes");
    assert!(
        inner_err
            .message
            .contains("dispatch transaction aborted due to earlier persistence failure"),
        "expected outer tx poison error, got: {inner_err:?}"
    );
    assert!(
        eve_db::DispatchTxScope::check_tx_poisoned(scope_poison.as_ref()).is_some(),
        "nested dispatch_rpc must preserve outer tx poison for outer frame handling"
    );
    assert!(ctx.drain_notifications_for_char(char_id).is_empty());
    let _ = scope_poison.take_tx_error();
    scope_poison.discard_staged_notifications();
    assert!(ctx.dispatch_scope().is_none());
}
