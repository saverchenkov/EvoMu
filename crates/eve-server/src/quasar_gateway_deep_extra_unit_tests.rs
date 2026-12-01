//! Deep branch-coverage and mutation-killing unit tests for `quasar_gateway` and `quasar_grpc`.

use crate::quasar_gateway::{
    BoundedIdempotencyCache, CachedIdempotentResponse, MAX_GATEWAY_SUBSCRIBERS,
    MAX_IDEMPOTENCY_ENTRIES, NoticeRoutingCache, NoticeScope,
    PublicGatewayRouter, STATUS_BAD_REQUEST, STATUS_FORBIDDEN, STATUS_INTERNAL_ERROR, STATUS_OK,
    STATUS_UNAUTHORIZED, require_admin_role, validate_raw_wire_frame,
};
use eve_machonet::{SessionState, service_roles};
use eve_proto::PyRep;
use eve_proto::quasar::{
    AuthoritativeContext, DynamicQuasarMessage, EveInternalRequest,
    EvePublicRequest, GoogleAny,
    InternalGatewayRequest, QuasarDescriptorRegistry, QuasarMessage, TYPE_GOOGLEAPIS_PREFIX,
};
use eve_sde::SdeRegistry;
use std::collections::HashMap;
use std::sync::Arc;

#[test]
fn gateway_routing_idempotency_subscriber_cap_internal_envelopes_and_rpc_edges() {
    let db = Arc::new(eve_db::WorldRepository::with_demo_seed());
    let sde = Arc::new(SdeRegistry::with_canonical_seed());
    let descriptors = Arc::new(QuasarDescriptorRegistry::empty_with_builtins());
    let router = PublicGatewayRouter::new(descriptors, Arc::clone(&db), sde);
    let now = 1_700_100_000_u64;

    // 1. NoticeRoutingCache capacity eviction & OOM boundary
    let mut cache = NoticeRoutingCache::new(64);
    for seq in 0..4u64 {
        let mut n = eve_proto::quasar::EvePublicNotice {
            tenant: "tranquility".into(),
            uuid: vec![seq as u8; 16],
            ..Default::default()
        };
        n.internal_origin = "orig".into();
        let sz = n.encode_proto().len();
        assert!(sz <= 64);
        cache
            .add_notice(n, NoticeScope::SolarSystem(30_000_142), now + seq)
            .unwrap();
        assert!(cache.current_bytes <= 64);
    }
    let mut huge_notice = eve_proto::quasar::EvePublicNotice::default();
    huge_notice.uuid = vec![9u8; 128];
    assert_eq!(
        cache
            .add_notice(huge_notice, NoticeScope::Broadcast, now)
            .unwrap_err()
            .code,
        "CacheOOMException"
    );

    // 2. BoundedIdempotencyCache overwrite timestamp guard + max-entry eviction
    let mut idem = BoundedIdempotencyCache::default();
    let k0 = (1, 100, "svc.Req".into(), vec![1]);
    idem.insert(
        k0.clone(),
        CachedIdempotentResponse {
            status_code: STATUS_OK,
            status_message: "v1".into(),
            payload: None,
            created_at_unix: 100,
        },
        100,
    );
    idem.insert(
        k0.clone(),
        CachedIdempotentResponse {
            status_code: STATUS_OK,
            status_message: "v2".into(),
            payload: None,
            created_at_unix: 200,
        },
        200,
    );
    // At now = 700, old ts=100 is expired (>=600s) but map entry has created_at_unix=200 so it stays
    assert_eq!(idem.get(&k0, 700).unwrap().status_message, "v2");
    for i in 1..=(MAX_IDEMPOTENCY_ENTRIES + 5) {
        let key = (2, i as u32, "svc.Req".into(), (i as u32).to_be_bytes().to_vec());
        idem.insert(
            key,
            CachedIdempotentResponse {
                status_code: STATUS_OK,
                status_message: "ok".into(),
                payload: None,
                created_at_unix: 750,
            },
            750,
        );
    }
    assert!(idem.map.len() <= MAX_IDEMPOTENCY_ENTRIES);

    // 3. Subscriber capacity eviction, unsubscribed on_session_changed / poll_notices, and type filter
    let mut sub_sess = SessionState::new(10);
    sub_sess.user_id = Some(1);
    sub_sess.character_id = Some(90_000_001);
    sub_sess.solar_system_id = Some(30_000_142);
    let _rx = router.subscribe_session(
        &sub_sess,
        vec!["eve_public.wanted.Notice".into()],
        1_000,
    );
    let (_, delivered_filtered) = router
        .publish_notice(
            NoticeScope::Character(90_000_001),
            GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.ignored.Notice"),
                value: Vec::new(),
            },
            1_001,
        )
        .unwrap();
    assert_eq!(delivered_filtered, 0);

    // Fill to MAX_GATEWAY_SUBSCRIBERS to exercise oldest subscriber eviction (session 10)
    for sid in 100..(100 + MAX_GATEWAY_SUBSCRIBERS as u64) {
        let mut s = SessionState::new(sid);
        s.user_id = Some(sid);
        let _r = router.subscribe_session(&s, Vec::new(), 2_000 + sid);
    }
    assert!(!router.has_subscriber(10));
    assert_eq!(router.on_session_changed(&sub_sess, now), 0);
    assert!(router.poll_notices(10).is_empty());

    // 4. Unauthenticated AuthoritativeContext in GetNamesByUserRequest handler -> 401
    let mut sess = SessionState::new(50_001);
    sess.user_id = Some(1);
    sess.character_id = Some(90_000_001);
    let names_handler = router
        .handlers
        .read()
        .unwrap()
        .get("eve_public.character.GetNamesByUserRequest")
        .cloned()
        .unwrap();
    let unauth_ctx = AuthoritativeContext::default();
    let unauth_err = names_handler(
        &unauth_ctx,
        &GoogleAny::default(),
        &DynamicQuasarMessage::new("eve_public.character.GetNamesByUserRequest"),
    )
    .unwrap_err();
    assert_eq!(unauth_err.0, STATUS_UNAUTHORIZED);

    // 5. Internal gateway & eve internal envelopes + hijack latency math + RPC edge cases
    let empty_req = EvePublicRequest {
        correlation_uuid: vec![7, 8, 9, 10],
        payload: Some(GoogleAny {
            type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}google.protobuf.Empty"),
            value: Vec::new(),
        }),
        ..Default::default()
    };
    let int_none = router.handle_internal_gateway_request(
        &sess,
        &InternalGatewayRequest {
            request: None,
            ack_id: 42,
        },
        now,
    );
    assert_eq!(int_none.ack_id, 42);
    assert_eq!(int_none.response.unwrap().status_code, STATUS_BAD_REQUEST);

    let int_ok = router.handle_internal_gateway_request(
        &sess,
        &InternalGatewayRequest {
            request: Some(empty_req.clone()),
            ack_id: 43,
        },
        now,
    );
    assert_eq!(int_ok.response.unwrap().status_code, STATUS_OK);

    // Verify latency arithmetic: now + 2.25s => seconds = now + 2, nanos = 250_000_000
    router.set_server_hijack_mode(true, None, Some(2.25));
    let eve_rsp = router.handle_eve_internal_request(
        &sess,
        &EveInternalRequest {
            correlation_uuid: "corr-44".into(),
            publisher: "svc-a".into(),
            payload: empty_req.payload.clone(),
            ..Default::default()
        },
        1_000_000,
    );
    assert_eq!(eve_rsp.status_code, STATUS_OK);
    let disp = eve_rsp.created.unwrap();
    assert_eq!(disp.seconds, 1_000_002);
    assert_eq!(disp.nanos, 250_000_000);
    router.set_server_hijack_mode(false, None, None);

    // Spoofed character in AuthoritativeContext -> 403
    let mut spoof_req = empty_req.clone();
    spoof_req.authoritative_context = Some(AuthoritativeContext::for_session_at(
        Some(1),
        Some(90_999_999),
        None,
        0,
        "tranquility",
        b"gw".to_vec(),
        now,
    ));
    assert_eq!(
        router
            .handle_public_request(&sess, &spoof_req, None, false, now)
            .status_code,
        STATUS_FORBIDDEN
    );

    // RPC hijack None latency, Subscribe mixed args, SendRequest bad idem kwarg, require_admin_role, validate_raw_wire_frame
    assert!(
        router
            .dispatch_service_gateway_mgr_rpc(
                "qa_enable_hijack_mode",
                &[PyRep::Integer(STATUS_INTERNAL_ERROR as i64), PyRep::None],
                &HashMap::new(),
            )
            .unwrap()
            .is_ok()
    );
    router.set_server_hijack_mode(false, None, None);

    assert!(
        router
            .dispatch_public_gateway_rpc(
                &sess,
                "Subscribe",
                &[PyRep::Integer(999), PyRep::String("eve_public.test.Notice".into())],
                &HashMap::new(),
                now,
            )
            .unwrap()
            .is_ok()
    );
    let mut bad_idem_kw = HashMap::new();
    bad_idem_kw.insert("idempotency_key".into(), PyRep::Integer(12345));
    let send_rep = router
        .dispatch_public_gateway_rpc(
            &sess,
            "SendRequest",
            &[PyRep::Bytes(empty_req.encode_proto())],
            &bad_idem_kw,
            now,
        )
        .unwrap()
        .unwrap();
    assert!(matches!(send_rep, PyRep::KeyVal(_)));

    assert_eq!(
        require_admin_role(&AuthoritativeContext::default()).unwrap_err().0,
        STATUS_FORBIDDEN
    );
    let gm_ctx =
        AuthoritativeContext::default().with_service_roles(service_roles::ROLE_GM_MASK);
    assert!(require_admin_role(&gm_ctx).is_ok());
    assert!(validate_raw_wire_frame(&empty_req.encode_proto()).is_ok());
    assert!(validate_raw_wire_frame(&[0x0a, 0x05, 0x01]).is_err());
}

#[test]
fn test_quasar_gateway_unsubscribe_user_and_eviction_clean_both_maps() {
    let db = Arc::new(eve_db::WorldRepository::with_demo_seed());
    let sde = Arc::new(SdeRegistry::with_canonical_seed());
    let descriptors = Arc::new(QuasarDescriptorRegistry::empty_with_builtins());
    let router = PublicGatewayRouter::new(descriptors, db, sde);
    let empty_kw = HashMap::new();

    // Populate both `subscribers` and `stream_receivers` via `Subscribe` RPC for user 10 (sids 100, 101)
    // and user 20 (sid 200).
    for (sid, uid, ts) in [(100_u64, 10_u64, 500_u64), (101, 10, 501), (200, 20, 10)] {
        let mut s = SessionState::new(sid);
        s.user_id = Some(uid);
        router
            .dispatch_public_gateway_rpc(&s, "Subscribe", &[], &empty_kw, ts)
            .unwrap()
            .unwrap();
        assert!(router.has_subscriber(sid));
        assert!(router.stream_receivers.read().unwrap().contains_key(&sid));
    }

    // Out-of-i32-range user_id is a safe no-op.
    router.unsubscribe_user(u64::MAX);
    assert_eq!(router.subscribers.read().unwrap().len(), 3);
    assert_eq!(router.stream_receivers.read().unwrap().len(), 3);

    // `unsubscribe_user(10)` removes sids 100 and 101 from BOTH `subscribers` and `stream_receivers`,
    // while preserving user 20's sid 200 in both maps.
    router.unsubscribe_user(10);
    assert!(!router.has_subscriber(100));
    assert!(!router.has_subscriber(101));
    assert!(router.has_subscriber(200));
    {
        let rxs = router.stream_receivers.read().unwrap();
        assert!(!rxs.contains_key(&100));
        assert!(!rxs.contains_key(&101));
        assert!(rxs.contains_key(&200));
    }

    // Fill to `MAX_GATEWAY_SUBSCRIBERS` with newer timestamps (`subscribed_at_unix >= 1_000`)
    // so `sid = 200` (`subscribed_at_unix = 10`) is evicted on the next new session subscription,
    // and verify `200` is removed from BOTH `subscribers` and `stream_receivers`.
    for idx in 0..MAX_GATEWAY_SUBSCRIBERS as u64 {
        let sid = 10_000 + idx;
        let mut s = SessionState::new(sid);
        s.user_id = Some(30);
        let _rx = router.subscribe_session(&s, Vec::new(), 1_000 + idx);
    }
    assert!(!router.has_subscriber(200));
    assert!(!router.stream_receivers.read().unwrap().contains_key(&200));
}

#[test]
fn gateway_persistence_hooks_cow_abort_hijack_and_subscriber_boundaries() {
    struct TempDirGuard(std::path::PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("evomu_qgw_rb_{}_{}", std::process::id(), nanos));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let _guard = TempDirGuard(dir.clone());

    let db_path = dir.join("world.sqlite");
    let db = Arc::new(eve_db::WorldRepository::open_sqlite(&db_path).expect("open sqlite"));
    let sde = Arc::new(SdeRegistry::with_canonical_seed());
    let descriptors = Arc::new(QuasarDescriptorRegistry::empty_with_builtins());
    let router = PublicGatewayRouter::new(descriptors, Arc::clone(&db), sde);
    let now = 1_750_000_000_u64;

    // 1. Persistence hooks + sync_all_to_db + rehydrate_all_from_db + sync_meta_into_snapshot
    let rehydrate_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let sync_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let rh_clone = Arc::clone(&rehydrate_hits);
    let sh_clone = Arc::clone(&sync_hits);
    router.register_persistence_hooks(
        Arc::new(move || {
            rh_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }),
        Arc::new(move || {
            sh_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }),
    );

    router.set_server_hijack_mode(true, Some(503), Some(1.5));
    assert!(router.is_server_hijack_mode_enabled());
    router.sync_all_to_db();
    assert_eq!(sync_hits.load(std::sync::atomic::Ordering::SeqCst), 1);

    let meta_json = db
        .with_snapshot(|snap| snap.quasar_state_blobs.get("quasar_gateway_meta").cloned())
        .expect("quasar_gateway_meta must be synced to DB");
    assert!(meta_json.contains("503"));

    // Mutate DB blob directly without `next_notice_seq` (`default_notice_seq` -> 1) and hydrate
    db.with_mut_snapshot(|snap| {
        snap.quasar_state_blobs.insert(
            "quasar_gateway_meta".into(),
            r#"{"server_hijack_state":{"enabled":true,"error_code":418,"latency_sec":null}}"#.into(),
        );
    });
    router.rehydrate_all_from_db();
    assert_eq!(rehydrate_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(router.is_server_hijack_mode_enabled());

    let mut sess = SessionState::new(71_001);
    sess.user_id = Some(1);
    sess.character_id = Some(90_000_001);
    let empty_req = EvePublicRequest {
        correlation_uuid: vec![1, 2, 3, 4],
        payload: Some(GoogleAny {
            type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}google.protobuf.Empty"),
            value: Vec::new(),
        }),
        ..Default::default()
    };
    let rsp_418 = router.handle_public_request(&sess, &empty_req, None, false, now);
    assert_eq!(rsp_418.status_code, 418);
    assert_eq!(rsp_418.correlation_uuid, vec![1, 2, 3, 4]);

    // Direct sync_meta_into_snapshot + absent meta resets hijack state on hydrate
    router.set_server_hijack_mode(false, None, None);
    assert!(!router.is_server_hijack_mode_enabled());
    db.with_mut_snapshot(|snap| {
        snap.quasar_state_blobs.remove("quasar_gateway_meta");
        router.sync_meta_into_snapshot(snap);
        assert!(snap.quasar_state_blobs.contains_key("quasar_gateway_meta"));
        snap.quasar_state_blobs.remove("quasar_gateway_meta");
    });
    router.set_server_hijack_mode(true, Some(500), None);
    db.with_mut_snapshot(|snap| {
        snap.quasar_state_blobs.remove("quasar_gateway_meta");
    });
    router.hydrate_meta_from_db();
    assert!(!router.is_server_hijack_mode_enabled());

    // 2. CoW abort keeps published snapshot clean and leaves commit count untouched; rehydrate_all_from_db restores DB
    router.set_server_hijack_mode(false, None, None);
    *router.server_hijack_state.write().unwrap() = crate::quasar_gateway::QuasarHijackState {
        enabled: true,
        error_code: Some(502),
        latency_sec: None,
    };
    let commits_before = db.tx_commit_count();
    let abort_res: Result<(), String> = db.try_with_mut_snapshot(|snap| {
        snap.service_state_blobs.insert("rb_probe".into(), "{}".into());
        Err("simulated rollback".into())
    });
    assert!(abort_res.is_err());
    assert_eq!(db.tx_commit_count(), commits_before);
    assert!(!db.with_snapshot(|s| s.service_state_blobs.contains_key("rb_probe")));
    assert!(router.is_server_hijack_mode_enabled());
    router.rehydrate_all_from_db();
    assert!(
        !router.is_server_hijack_mode_enabled(),
        "rehydrate_all_from_db must reload persisted hijack state from DB"
    );

    // 3. handle_public_request OK path & publish_notice delivered counts (0 vs 2) & live Receiver channel
    let ok_rsp = router.handle_public_request(&sess, &empty_req, None, false, now);
    assert_eq!(ok_rsp.status_code, STATUS_OK);
    assert!(ok_rsp.payload.is_some());

    let notice_payload = GoogleAny {
        type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve.test.CustomNotice"),
        value: vec![1, 2, 3],
    };
    let (unmatched_notice, unmatched_count) = router
        .publish_notice(NoticeScope::Character(90_000_001), notice_payload.clone(), now)
        .unwrap();
    assert_eq!(unmatched_count, 0);
    assert_eq!(unmatched_notice.internal_origin, "evomu.quasar.notice_publisher");
    assert_eq!(unmatched_notice.uuid.len(), 16);
    assert!(unmatched_notice.dispatched.is_some());

    // Re-subscribe two sessions for user/char, verify rx receives notice and delivered == 2
    let mut s1 = SessionState::new(72_001);
    s1.user_id = Some(101);
    s1.character_id = Some(90_000_101);
    let mut s2 = SessionState::new(72_002);
    s2.user_id = Some(102);
    s2.character_id = Some(90_000_101);
    let mut rx1 = router.subscribe_session(&s1, Vec::new(), now + 1);
    let mut rx2 = router.subscribe_session(&s2, Vec::new(), now + 2);
    let (_, matched_count) = router
        .publish_notice(NoticeScope::Character(90_000_101), notice_payload, now + 3)
        .unwrap();
    assert_eq!(matched_count, 2);
    assert!(rx1.try_recv().is_ok(), "subscribe_session must return live receiver");
    assert!(rx2.try_recv().is_ok(), "second subscriber must also receive via live channel");

    // 4. `subs.len() >= MAX_GATEWAY_SUBSCRIBERS && !subs.contains_key(&sid)` exact eviction guards
    assert!(router.has_subscriber(72_001));
    assert!(router.has_subscriber(72_002));
    // Re-subscribing existing sid=72_001 below cap must not evict sid=72_002
    let _rx1b = router.subscribe_session(&s1, Vec::new(), now + 4);
    assert!(router.has_subscriber(72_001));
    assert!(router.has_subscriber(72_002));
    assert_eq!(router.subscribers.read().unwrap().len(), 2);

    // Fill to exact MAX_GATEWAY_SUBSCRIBERS (already have 2 subscribers: 72_001, 72_002)
    for i in 0..(MAX_GATEWAY_SUBSCRIBERS as u64 - 2) {
        let sid = 80_000 + i;
        let mut sx = SessionState::new(sid);
        sx.user_id = Some(200);
        let _ = router.subscribe_session(&sx, Vec::new(), now + 100 + i);
    }
    assert_eq!(router.subscribers.read().unwrap().len(), MAX_GATEWAY_SUBSCRIBERS);
    assert!(router.has_subscriber(72_002), "oldest subscriber 72_002 still present at exact cap");

    // Re-subscribing an ALREADY present sid=72_001 at exact cap must NOT evict oldest sid=72_002!
    let _rx1c = router.subscribe_session(&s1, Vec::new(), now + 10_000);
    assert!(router.has_subscriber(72_002));
    assert_eq!(router.subscribers.read().unwrap().len(), MAX_GATEWAY_SUBSCRIBERS);

    // Subscribing one NEW sid at exact cap evicts oldest (72_002, subscribed_at = now+2)
    let mut s_new = SessionState::new(99_999);
    s_new.user_id = Some(300);
    let _rx_new = router.subscribe_session(&s_new, Vec::new(), now + 10_001);
    assert!(!router.has_subscriber(72_002));
    assert!(router.has_subscriber(99_999));
    assert_eq!(router.subscribers.read().unwrap().len(), MAX_GATEWAY_SUBSCRIBERS);
}
