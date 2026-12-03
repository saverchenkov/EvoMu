//! Unit tests for `account_services` (playtime, subscriptions, redeem tokens, MCT, resculpt, kiringMgr).

#![forbid(unsafe_code)]

use super::*;
use crate::router::ServerContext;
use eve_db::{AccountRecord, InventoryFlag, InventoryItemRecord, OwnerNoteRecord};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

pub(crate) static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

pub(crate) fn test_ctx() -> ServerContext {
    if let Some(sde) = SHARED_SDE.get() {
        ServerContext::with_sde_and_repository(
            Arc::clone(sde),
            Arc::new(eve_db::WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED)
    } else {
        let ctx = ServerContext::new();
        let _ = SHARED_SDE.set(Arc::clone(&ctx.sde));
        ctx
    }
}

pub(crate) fn auth_session(uid: u64, cid: i64, corp_id: i64, sys_id: u32) -> SessionState {
    let mut s = SessionState::new(100);
    s.user_id = Some(uid);
    s.character_id = Some(cid);
    s.corporation_id = Some(corp_id);
    s.solar_system_id = Some(sys_id);
    s
}

pub(crate) trait PyRepTestExt {
    fn as_list(&self) -> Option<&[PyRep]>;
    fn as_dict(&self) -> Option<&[(PyRep, PyRep)]>;
}

impl PyRepTestExt for PyRep {
    fn as_list(&self) -> Option<&[PyRep]> {
        match self {
            PyRep::List(items) | PyRep::Tuple(items) | PyRep::PySet(items) => Some(items),
            _ => None,
        }
    }

    fn as_dict(&self) -> Option<&[(PyRep, PyRep)]> {
        match self {
            PyRep::Dict(entries) => Some(entries),
            PyRep::Object { args, .. } | PyRep::ObjectEx { header: args, .. } => args.as_dict(),
            _ => None,
        }
    }
}

#[test]
fn store_allocators_playtime_underage_and_subscription_sync() {
    let ctx = test_ctx();
    ctx.set_clock(Arc::new(eve_db::clock::VirtualServerClock::with_fixed_base(1_800_000_000)));
    let mut store = AccountServicesStore::default();
    assert_eq!(store.alloc_id(), 600_001);
    assert_eq!(store.alloc_id(), 600_002);
    assert_eq!(store.alloc_message_id(), 1);
    assert_eq!(store.alloc_message_id(), 2);

    let uid = 1_u64;
    on_login(&ctx, uid);
    set_user_country(&ctx, uid, "IS");
    with_store(&ctx, |_, st| {
        assert_eq!(st.user_countries.get(&uid).map(String::as_str), Some("IS"));
        st.login_start_unix.insert(uid, ctx.now_unix().saturating_sub(180));
    });

    let mut sess = auth_session(uid, 90_000_001, 98_000_001, 30_000_142);
    let kw = HashMap::new();
    let accrued = handle_inner(&ctx, &mut sess, "authentication", "AccruedTime", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(accrued.as_i64(), Some(180));

    let mins = handle_inner(&ctx, &mut sess, "userSvc", "GetSessionPlaytimeMinutes", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(mins.as_i64(), Some(3));

    on_logout(&ctx, uid);
    with_store(&ctx, |_, st| {
        assert!(!st.login_start_unix.contains_key(&uid));
        assert!(st.accrued_playtime_secs.get(&uid).copied().unwrap_or(0) >= 180);
    });

    // Underage + Kiring checks
    assert_eq!(
        handle_inner(&ctx, &mut sess, "authentication", "AmUnderage", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Bool(false)
    );
    set_underage(&ctx, uid, true);
    assert_eq!(
        handle_inner(&ctx, &mut sess, "authentication", "AmUnderage", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Bool(true)
    );
    let kiring_cfg = handle_inner(&ctx, &mut sess, "kiringMgr", "GetKiringConfiguration", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(kiring_cfg.dict_get("enabled"), Some(&PyRep::Bool(false)));
    assert_eq!(
        kiring_cfg.dict_get("antiAddictionEnabled"),
        Some(&PyRep::Bool(true))
    );
    assert_eq!(
        kiring_cfg.dict_get("mode"),
        Some(&PyRep::String("live".into()))
    );
    assert_eq!(
        kiring_cfg.dict_get("client_id"),
        Some(&PyRep::String("evomu".into()))
    );
    let endpoints = kiring_cfg.dict_get("endpoints").expect("endpoints key");
    assert_eq!(endpoints.dict_get("mpay"), Some(&PyRep::String(String::new())));
    assert_eq!(endpoints.dict_get("billing"), Some(&PyRep::String(String::new())));
    assert_eq!(
        endpoints.dict_get("redirect_uri"),
        Some(&PyRep::String(String::new()))
    );
    let channels = kiring_cfg.dict_get("channels").expect("channels key");
    assert_eq!(channels.dict_get("login"), Some(&PyRep::String(String::new())));
    assert_eq!(channels.dict_get("pay"), Some(&PyRep::String(String::new())));
    assert_eq!(channels.dict_get("app"), Some(&PyRep::String(String::new())));
    assert_eq!(
        handle_inner(&ctx, &mut sess, "kiringMgr", "GetAntiAddictionCode", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Integer(1)
    );
    assert_eq!(
        handle_inner(&ctx, &mut sess, "kiringMgr", "GetSAuthAid", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Integer(1)
    );
    assert_eq!(
        handle_inner(&ctx, &mut sess, "kiringMgr", "GetEveGuardServerAddress", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::None
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.service_state_blobs.insert(
            "kiring:eveguard_server_address".into(),
            "https://eveguard.example.invalid".into(),
        );
    });
    assert_eq!(
        handle_inner(&ctx, &mut sess, "kiringMgr", "GetEveGuardServerAddress", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::String("https://eveguard.example.invalid".into())
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.service_state_blobs.remove("kiring:eveguard_server_address");
    });
    assert_eq!(
        handle_inner(&ctx, &mut sess, "kiringMgr", "IsMonochromeStyleEnabled", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Bool(true)
    );
    assert_eq!(
        handle_inner(&ctx, &mut sess, "kiringMgr", "ShouldKickCheater", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Bool(true)
    );
    set_underage(&ctx, uid, false);
    assert_eq!(
        handle_inner(&ctx, &mut sess, "kiringMgr", "GetAntiAddictionCode", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Integer(0)
    );

    // Subscription expiry sync: future vs past vs quasar note max
    let now = ctx.now_unix();
    let (grade_fut, exp_fut) = set_subscription_expiry(&ctx, uid, now + 3600);
    assert_eq!(grade_fut, 2);
    assert_eq!(exp_fut, now + 3600);

    ctx.db.with_mut_snapshot(|snap| {
        snap.cluster_and_runtime
            .omega_subscriptions
            .insert(uid, now + 7200);
        assert_eq!(subscription_expiry_for_user(snap, uid), Some(now + 7200));
    });

    let sub_rep = handle_inner(&ctx, &mut sess, "subscriptionMgr", "GetSubscriptionTime", &[], &kw)
        .unwrap()
        .unwrap();
    let expected_omega_ft = ((now + 7200) as i64 + 11_644_473_600) * 10_000_000;
    assert_eq!(sub_rep, PyRep::Integer(expected_omega_ft));
    assert_eq!(
        handle_inner(&ctx, &mut sess, "subscriptionMgr", "GetCloneGrade", &[], &kw).unwrap(),
        None
    );

    // Lapsed subscription downgrades to Alpha (1) and GetSubscriptionTime returns None
    ctx.db.with_mut_snapshot(|snap| {
        snap.owner_notes.remove(&-8_500_000_000_000_i64);
    });
    let (grade_past, _) = set_subscription_expiry(&ctx, uid, now.saturating_sub(10));
    assert_eq!(grade_past, 1);
    let sub_alpha = handle_inner(&ctx, &mut sess, "subscriptionMgr", "GetSubscriptionTime", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(sub_alpha, PyRep::None);

    // Default-Omega account with no explicit expiry (exp == 0) gets a future Win32 FILETIME integer
    ctx.db.with_mut_snapshot(|snap| {
        snap.item_custom_names.remove(&ACCOUNT_SERVICES_STORE_KEY);
        snap.cluster_and_runtime.omega_subscriptions.remove(&uid);
        for ch in snap.characters.values_mut().filter(|c| c.user_id == uid) {
            ch.clone_grade = 2;
        }
    });
    let sub_default_omega = handle_inner(&ctx, &mut sess, "subscriptionMgr", "GetSubscriptionTime", &[], &kw)
        .unwrap()
        .unwrap();
    let expected_fallback_ft = ((now + 30 * 86_400) as i64 + 11_644_473_600) * 10_000_000;
    assert_eq!(sub_default_omega, PyRep::Integer(expected_fallback_ft));
}

#[test]
fn slash_commands_redeem_tokens_mct_resculpt_and_user_svc_misc() {
    let ctx = test_ctx();
    let uid = 1_u64;
    let cid = 90_000_001_i64;
    let mut sess = auth_session(uid, cid, 98_000_001, 30_000_142);
    let kw = HashMap::new();

    // Non-GM rejected on slash and CreateRedeemTokenQA
    let crate::router::slash_registry::SlashDispatchOutcome::Handled(denied) =
        crate::router::slash_registry::dispatch_slash_command(
            &ctx,
            &sess,
            "slash",
            &[PyRep::String("/setomega 1 9999999999".into())],
        )
    else {
        panic!("expected Handled");
    };
    assert_eq!(denied.unwrap_err().code, "InsufficientRole"); // rpc-lint: allow MachoNet error code assertion
    assert_eq!(
        handle_inner(&ctx, &mut sess, " slash ", "SlashCmd", &[PyRep::String("/other".into())], &kw)
            .unwrap_or(None),
        None
    );

    sess.role = eve_machonet::service_roles::ROLE_GMH;
    let now = ctx.now_unix();
    let crate::router::slash_registry::SlashDispatchOutcome::Handled(omega_res) =
        crate::router::slash_registry::dispatch_slash_command(
            &ctx,
            &sess,
            "slash",
            &[PyRep::String(format!("/setomega {uid} {}", now + 5000))],
        )
    else {
        panic!("expected Handled");
    };
    let omega_res = omega_res.unwrap();
    assert_eq!(omega_res.dict_get("cloneGrade"), Some(&PyRep::Integer(2)));

    let crate::router::slash_registry::SlashDispatchOutcome::Handled(underage_res) =
        crate::router::slash_registry::dispatch_slash_command(
            &ctx,
            &sess,
            "slash",
            &[PyRep::String(format!("/setunderage {uid} true"))],
        )
    else {
        panic!("expected Handled");
    };
    let underage_res = underage_res.unwrap();
    assert_eq!(underage_res.dict_get("underage"), Some(&PyRep::Bool(true)));

    let crate::router::slash_registry::SlashDispatchOutcome::Handled(missing) =
        crate::router::slash_registry::dispatch_slash_command(
            &ctx,
            &sess,
            "slash",
            &[PyRep::String("/setomega 999999 100".into())],
        )
    else {
        panic!("expected Handled");
    };
    assert_eq!(missing.unwrap_err().code, "AccountNotFound"); // rpc-lint: allow MachoNet error code assertion

    // CreateRedeemTokenQA + GetRedeemTokens + ClaimRedeemTokens + TrashRedeemTokens
    assert_eq!(
        handle_inner(&ctx, &mut sess, "userSvc", "CreateRedeemTokenQA", &[PyRep::Integer(0)], &kw)
            .unwrap_err()
            .code,
        "InvalidTypeID"
    );
    let created_tok = handle_inner(
        &ctx,
        &mut sess,
        "userSvc",
        "CreateRedeemTokenQA",
        &[
            PyRep::Integer(587),
            PyRep::Integer(1),
            PyRep::String("Free Rifter".into()),
        ],
        &kw,
    )
    .unwrap()
    .unwrap();
    let tok1_id = created_tok.dict_get("tokenID").and_then(|v| v.as_i64()).unwrap();

    // Enqueue a second token and an expired token
    let (tok2_id, tok_exp_id) = ctx.db.with_mut_snapshot(|snap| {
        let t2 = enqueue_redeem_token_in_snapshot(
            snap,
            uid,
            34,
            100,
            "Tritanium".into(),
            Some(60_003_760),
            None,
        );
        let t3 = enqueue_redeem_token_in_snapshot(
            snap,
            uid,
            34,
            50,
            "Expired".into(),
            None,
            Some(1),
        );
        (t2, t3)
    });

    let list_rep = handle_inner(&ctx, &mut sess, "userSvc", "GetRedeemTokens", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(list_rep.as_list().map(|l| l.len()), Some(3));

    // Claiming only expired token fails with RedeemTokenNotFound
    assert_eq!(
        handle_inner(
            &ctx,
            &mut sess,
            "userSvc",
            "ClaimRedeemTokens",
            &[PyRep::List(vec![PyRep::Integer(tok_exp_id)]), PyRep::Integer(cid)],
            &kw,
        )
        .unwrap_err()
        .code,
        "RedeemTokenNotFound"
    );

    // Claim tok1_id via KeyVal and tok2_id via Tuple
    let claim_rep = handle_inner(
        &ctx,
        &mut sess,
        "userSvc",
        "ClaimRedeemTokens",
        &[
            PyRep::List(vec![
                PyRep::keyval([("tokenID", PyRep::Integer(tok1_id))]),
                PyRep::Tuple(vec![PyRep::Integer(tok2_id), PyRep::Integer(0)]),
            ]),
            PyRep::Integer(cid),
        ],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        claim_rep
            .dict_get("claimedTokenIDs")
            .and_then(|v| v.as_list())
            .map(|l| l.len()),
        Some(2)
    );

    // Trash the remaining expired token
    assert_eq!(
        handle_inner(
            &ctx,
            &mut sess,
            "userSvc",
            "TrashRedeemTokens",
            &[PyRep::Integer(tok_exp_id)],
            &kw,
        )
        .unwrap()
        .unwrap(),
        PyRep::Bool(true)
    );
    assert_eq!(
        handle_inner(
            &ctx,
            &mut sess,
            "userSvc",
            "ReverseRedeem",
            &[PyRep::Integer(tok_exp_id)],
            &kw,
        )
        .unwrap()
        .unwrap(),
        PyRep::Bool(false)
    );

    // ActivateMultiTraining & ActivateCharacterReSculpt
    assert!(handle_inner(&ctx, &mut sess, "userSvc", "ActivateMultiTraining", &[], &kw).is_err());
    assert!(handle_inner(&ctx, &mut sess, "userSvc", "ActivateCharacterReSculpt", &[], &kw).is_err());

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            770_001,
            InventoryItemRecord {
                item_id: 770_001,
                type_id: 34189,
                owner_id: cid,
                location_id: 60_003_760,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            770_002,
            InventoryItemRecord {
                item_id: 770_002,
                type_id: 34132,
                owner_id: cid,
                location_id: 60_003_760,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                ..Default::default()
            },
        );
    });

    let mct_act = handle_inner(&ctx, &mut sess, "userSvc", "ActivateMultiTraining", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(mct_act.dict_get("slotActivated"), Some(&PyRep::Bool(true)));
    let mct_slots = handle_inner(
        &ctx,
        &mut sess,
        "userSvc",
        "GetMultiCharactersTrainingSlots",
        &[],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert!(mct_slots.as_dict().is_some_and(|d| d.len() == 1));
    let mct_upd = handle_inner(
        &ctx,
        &mut sess,
        "userSvc",
        "InvalidateMultiCharacterTrainingCache",
        &[],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(mct_upd.as_list().map(|l| l.len()), Some(1));

    assert_eq!(
        handle_inner(&ctx, &mut sess, "userSvc", "ActivateCharacterReSculpt", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Bool(true)
    );

    // GetUserName, GetCreateDate, GetUserToken, CastUpvote/Downvote, ReportBot, ProcessEVESessionCreated
    assert!(matches!(
        handle_inner(&ctx, &mut sess, "userSvc", "GetUserName", &[], &kw).unwrap().unwrap(),
        PyRep::String(_)
    ));
    assert!(
        handle_inner(&ctx, &mut sess, "userSvc", "GetCreateDate", &[], &kw)
            .unwrap()
            .unwrap()
            .as_i64()
            .unwrap()
            > 0
    );
    let PyRep::String(tok_str) =
        handle_inner(&ctx, &mut sess, "userSvc", "GetUserToken", &[], &kw)
            .unwrap()
            .unwrap()
    else {
        panic!("expected String JWT from userSvc.GetUserToken");
    };
    let verified = ctx.db.verify_quasar_bearer_jwt(&tok_str, ctx.now_unix()).unwrap();
    assert_eq!(verified.user_id, 1);
    assert_eq!(
        handle_inner(&ctx, &mut sess, "userSvc", "CastUpvote", &[PyRep::String("ui".into())], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Bool(true)
    );
    assert_eq!(
        handle_inner(&ctx, &mut sess, "userSvc", "CastDownvote", &[PyRep::String("ui".into())], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Bool(true)
    );
    assert!(
        handle_inner(
            &ctx,
            &mut sess,
            "userSvc",
            "ReportBot",
            &[PyRep::Integer(90_000_002), PyRep::String("macro".into())],
            &kw,
        )
        .unwrap()
        .unwrap()
        .as_i64()
        .unwrap()
            > 0
    );
    assert_eq!(
        handle_inner(
            &ctx,
            &mut sess,
            "userSvc",
            "ProcessEVESessionCreated",
            &[PyRep::Integer(cid)],
            &kw,
        )
        .unwrap()
        .unwrap(),
        PyRep::None
    );
    assert!(handle_inner(
        &ctx,
        &mut sess,
        "userSvc",
        "ProcessEVESessionCreated",
        &[PyRep::Integer(99_999_999)],
        &kw,
    )
    .is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_logout_logoff_and_multilogin_blocker_paths() {
    let ctx = test_ctx();
    let uid = 1_u64;
    let cid = 90_000_001_i64;
    let mut sess = auth_session(uid, cid, 98_000_001, 30_000_142);
    sess.station_id = Some(60_003_760);
    let kw = HashMap::new();

    // multiLoginBlocker.Login validation and success
    let blank_hash = [PyRep::String("  ".into())];
    let err = handle(&ctx, &mut sess, "multiLoginBlocker", "Login", &blank_hash, &kw)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(err.code, "InvalidComputerHash");
    let valid_hash = [PyRep::Bytes(b"hw-hash-001".to_vec())];
    let ok = handle(&ctx, &mut sess, "multiLoginBlocker", "Login", &valid_hash, &kw)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ok, PyRep::Bool(true));

    // UserLogOffCharacter clears character fields while preserving user_id
    let logoff = handle(&ctx, &mut sess, "userSvc", "UserLogOffCharacter", &[], &kw)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(logoff, PyRep::Bool(true));
    assert_eq!(sess.user_id, Some(uid));
    assert_eq!(sess.character_id, None);

    // Re-bind character and test authentication.Logout
    sess.character_id = Some(cid);
    sess.solar_system_id = Some(30_000_142);
    sess.station_id = Some(60_003_760);
    let logout = handle(&ctx, &mut sess, "authentication", "Logout", &[], &kw)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(logout.dict_get("loggedOut"), Some(&PyRep::Bool(true)));
    assert_eq!(sess.user_id, None);
    assert_eq!(sess.character_id, None);

    // Banned account check in multiLoginBlocker
    ctx.db.with_mut_snapshot(|snap| {
        snap.accounts.insert(
            "banned_user".into(),
            AccountRecord {
                user_id: 500,
                username: "banned_user".into(),
                password_token: String::new(),
                role: eve_db::service_roles::ROLE_PLAYER_DEFAULT,
                banned_until_unix: Some(u64::MAX),
                ban_reason: None,
            },
        );
    });
    let mut banned_sess = auth_session(500, 0, 0, 30_000_142);
    banned_sess.character_id = None;
    let err = handle(
        &ctx,
        &mut banned_sess,
        "multiLoginBlocker",
        "Login",
        &[PyRep::String("hw-hash-002".into())],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err.code, "UserBanned");
}

#[test]
fn subscription_and_create_date_reads_do_not_mutate_db() {
    let ctx = test_ctx();
    ctx.set_clock(Arc::new(eve_db::clock::VirtualServerClock::with_fixed_base(1_800_000_000)));
    let kw = HashMap::new();
    let mut sess = auth_session(1, 90_000_001, 98_000_001, 30_000_142);
    let mut alpha_sess = auth_session(999, 90_000_999, 98_000_001, 30_000_142);

    let epoch_before = ctx.db.state_epoch();
    let commits_before = ctx.db.tx_commit_count();
    let dt1 = handle_inner(&ctx, &mut alpha_sess, "userSvc", "GetCreateDate", &[], &kw)
        .unwrap()
        .unwrap();
    let dt2 = handle_inner(&ctx, &mut alpha_sess, "userSvc", "GetCreateDate", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(dt1, dt2);
    assert!(dt1.as_i64().unwrap() > 130_000_000_000_000_000);
    assert_eq!(
        handle_inner(&ctx, &mut alpha_sess, "subscriptionMgr", "GetSubscriptionTime", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::None
    );
    assert_eq!(
        handle_inner(&ctx, &mut alpha_sess, "subscriptionMgr", "GetCloneGrade", &[], &kw).unwrap(),
        None
    );

    let omega_dt = handle_inner(&ctx, &mut sess, "userSvc", "GetCreateDate", &[], &kw)
        .unwrap()
        .unwrap();
    assert!(omega_dt.as_i64().unwrap() > 130_000_000_000_000_000);
    let expected_omega_ft = (1_800_000_000_i64 + 30 * 86_400 + 11_644_473_600) * 10_000_000;
    assert_eq!(
        handle_inner(&ctx, &mut sess, "subscriptionMgr", "GetSubscriptionTime", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Integer(expected_omega_ft)
    );
    assert_eq!(
        handle_inner(&ctx, &mut sess, "subscriptionMgr", "GetCloneGrade", &[], &kw).unwrap(),
        None
    );
    assert_eq!(ctx.db.state_epoch(), epoch_before);
    assert_eq!(ctx.db.tx_commit_count(), commits_before);
}

#[test]
fn subscription_get_subscription_time_is_read_pure_with_quasar_or_lapsed_state() {
    let ctx = test_ctx();
    ctx.set_clock(Arc::new(eve_db::VirtualServerClock::with_fixed_base(
        1_800_000_000,
    )));
    let kw = HashMap::new();

    // Unauthenticated callers fail closed with zero DB mutations on account/subscription reads.
    let mut unauth = SessionState::default();
    let unauth_epoch = ctx.db.state_epoch();
    let unauth_commits = ctx.db.tx_commit_count();
    for (svc, meth) in [
        ("userSvc", "GetCreateDate"),
        ("subscriptionMgr", "GetSubscriptionTime"),
    ] {
        let err = handle_inner(&ctx, &mut unauth, svc, meth, &[], &kw).unwrap_err();
        assert_eq!(err.code, "Unauthorized", "{svc}.{meth}");
    }
    assert_eq!(ctx.db.state_epoch(), unauth_epoch);
    assert_eq!(ctx.db.tx_commit_count(), unauth_commits);

    let uid = 777_u64;
    let cid = 90_777_001_i64;
    let now = ctx.now_unix();
    let future_exp = now + 7_200;
    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap
            .characters
            .get(&90_000_001)
            .expect("base char")
            .clone();
        ch.character_id = cid;
        ch.user_id = uid;
        ch.name = "QuasarReadonly".into();
        ch.clone_grade = 1;
        ch.create_date_unix = 0;
        snap.characters.insert(cid, ch);
        snap.accounts.insert(
            "quasar_readonly".into(),
            AccountRecord {
                user_id: uid,
                username: "quasar_readonly".into(),
                password_token: String::new(),
                role: 0,
                banned_until_unix: None,
                ban_reason: None,
            },
        );
        snap.cluster_and_runtime
            .omega_subscriptions
            .insert(uid, future_exp);
        let mut qstore = crate::services::quasar_auth_user::QuasarIdentityStore::default();
        qstore.omega_subscriptions.insert(uid, future_exp);
        snap.owner_notes.insert(
            -8_500_000_000_000_i64,
            OwnerNoteRecord {
                note_id: -8_500_000_000_000_i64,
                character_id: 0,
                item_id: 0,
                label: "quasar".into(),
                note: serde_json::to_string(&qstore).unwrap(),
                timestamp_unix: now,
            },
        );
    });

    let mut sess = auth_session(uid, cid, 98_000_001, 30_000_142);
    let _ = ctx.drain_notifications_for_char(cid);
    let epoch0 = ctx.db.state_epoch();
    let commits0 = ctx.db.tx_commit_count();

    let expected_fallback_dt =
        PyRep::Integer((1_700_000_000_i64 + 11_644_473_600) * 10_000_000);
    assert_eq!(
        handle_inner(&ctx, &mut sess, "userSvc", "GetCreateDate", &[], &kw)
            .unwrap()
            .unwrap(),
        expected_fallback_dt
    );
    assert_eq!(
        handle_inner(&ctx, &mut sess, "userSvc", "GetCreateDate", &[], &kw)
            .unwrap()
            .unwrap(),
        expected_fallback_dt
    );

    let expected_future_ft =
        PyRep::Integer(((future_exp as i64) + 11_644_473_600) * 10_000_000);
    assert_eq!(
        handle_inner(
            &ctx,
            &mut sess,
            "subscriptionMgr",
            "GetSubscriptionTime",
            &[],
            &kw
        )
        .unwrap()
        .unwrap(),
        expected_future_ft
    );
    assert_eq!(ctx.db.state_epoch(), epoch0);
    assert_eq!(ctx.db.tx_commit_count(), commits0);
    assert!(ctx.drain_notifications_for_char(cid).is_empty());
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            snap.characters.get(&cid).expect("char").clone_grade,
            1
        );
        let st = load_store(snap);
        assert!(!st.subscription_expiry.contains_key(&uid));
        assert!(!st.account_create_date.contains_key(&uid));
    });

    // Lapsed Omega in Quasar store with un-synced grade-2 DB char must still read Alpha without mutating DB.
    let past_exp = now.saturating_sub(60);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&cid) {
            ch.clone_grade = 2;
        }
        snap.cluster_and_runtime
            .omega_subscriptions
            .insert(uid, past_exp);
        let mut qstore = crate::services::quasar_auth_user::QuasarIdentityStore::default();
        qstore.omega_subscriptions.insert(uid, past_exp);
        snap.owner_notes.insert(
            -8_500_000_000_000_i64,
            OwnerNoteRecord {
                note_id: -8_500_000_000_000_i64,
                character_id: 0,
                item_id: 0,
                label: "quasar".into(),
                note: serde_json::to_string(&qstore).unwrap(),
                timestamp_unix: now,
            },
        );
    });
    let _ = ctx.drain_notifications_for_char(cid);
    let epoch1 = ctx.db.state_epoch();
    let commits1 = ctx.db.tx_commit_count();
    assert_eq!(
        handle_inner(
            &ctx,
            &mut sess,
            "subscriptionMgr",
            "GetSubscriptionTime",
            &[],
            &kw
        )
        .unwrap()
        .unwrap(),
        PyRep::None
    );
    assert_eq!(ctx.db.state_epoch(), epoch1);
    assert_eq!(ctx.db.tx_commit_count(), commits1);
    assert!(ctx.drain_notifications_for_char(cid).is_empty());
    assert_eq!(
        ctx.db
            .with_snapshot(|snap| snap.characters.get(&cid).expect("char").clone_grade),
        2
    );
}

#[test]
fn trash_and_reverse_redeem_tokens_precheck_before_mutating_store() {
    let ctx = test_ctx();
    let uid = 1_u64;
    let cid = 90_000_001_i64;
    let mut sess = auth_session(uid, cid, 98_000_001, 30_000_142);
    let kw = HashMap::new();

    let (tok1, tok2) = ctx.db.with_mut_snapshot(|snap| {
        let t1 = enqueue_redeem_token_in_snapshot(
            snap,
            uid,
            587,
            1,
            "Rifter".into(),
            None,
            None,
        );
        let t2 = enqueue_redeem_token_in_snapshot(
            snap,
            uid,
            34,
            100,
            "Tritanium".into(),
            None,
            None,
        );
        (t1, t2)
    });
    let _ = ctx.drain_notifications_for_char(cid);
    let epoch0 = ctx.db.state_epoch();
    let commits0 = ctx.db.tx_commit_count();

    for meth in ["TrashRedeemTokens", "ReverseRedeem"] {
        assert_eq!(
            handle_inner(&ctx, &mut sess, "userSvc", meth, &[PyRep::List(vec![])], &kw)
                .unwrap()
                .unwrap(),
            PyRep::Bool(false)
        );
        assert_eq!(
            handle_inner(
                &ctx,
                &mut sess,
                "userSvc",
                meth,
                &[PyRep::List(vec![PyRep::Integer(tok1 + 99_999)])],
                &kw,
            )
            .unwrap()
            .unwrap(),
            PyRep::Bool(false)
        );
    }
    assert_eq!(ctx.db.state_epoch(), epoch0);
    assert_eq!(ctx.db.tx_commit_count(), commits0);
    assert!(ctx.drain_notifications_for_char(cid).is_empty());
    assert_eq!(
        ctx.db
            .with_snapshot(|s| load_store(s).redeem_tokens.get(&uid).map(|v| v.len())),
        Some(2)
    );

    assert_eq!(
        handle_inner(
            &ctx,
            &mut sess,
            "userSvc",
            "TrashRedeemTokens",
            &[PyRep::List(vec![PyRep::Integer(tok1)])],
            &kw,
        )
        .unwrap()
        .unwrap(),
        PyRep::Bool(true)
    );
    assert_eq!(
        ctx.db
            .with_snapshot(|s| load_store(s).redeem_tokens.get(&uid).map(|v| v.len())),
        Some(1)
    );

    assert_eq!(
        handle_inner(
            &ctx,
            &mut sess,
            "userSvc",
            "ReverseRedeem",
            &[PyRep::List(vec![PyRep::Integer(tok2)])],
            &kw,
        )
        .unwrap()
        .unwrap(),
        PyRep::Bool(true)
    );
    assert_eq!(
        ctx.db
            .with_snapshot(|s| load_store(s).redeem_tokens.get(&uid).map(|v| v.len())),
        Some(0)
    );
}

#[cfg(test)]
#[path = "account_services_extra_unit_tests.rs"]
mod account_services_extra_unit_tests;

#[test]
fn omega_subscriptions_typed_lookup_migration_and_provisioned_create_date() {
    let ctx = test_ctx();
    ctx.set_clock(Arc::new(eve_db::clock::VirtualServerClock::with_fixed_base(
        1_825_000_000,
    )));
    let provisioned_uid = ctx.db.provision_player_account("fresh_acct", "secret");
    let mut fresh_sess = auth_session(provisioned_uid, 0, 0, 0);
    let kw = HashMap::new();

    // ECO-63: Provisioned account with zero characters and zero logins returns exact creation FILETIME
    let dt = handle_inner(&ctx, &mut fresh_sess, "userSvc", "GetCreateDate", &[], &kw)
        .unwrap()
        .unwrap();
    let expected_ft = (1_825_000_000_i64 + 11_644_473_600) * 10_000_000;
    assert_eq!(dt, PyRep::Integer(expected_ft));

    // ECO-62: One-time legacy migration populates typed omega_subscriptions when empty, and hot reads need zero JSON
    let legacy_exp = 1_826_000_000_u64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.cluster_and_runtime.omega_subscriptions.clear();
        let mut qstore = crate::services::quasar_auth_user::QuasarIdentityStore::default();
        qstore.omega_subscriptions.insert(provisioned_uid, legacy_exp);
        snap.owner_notes.insert(
            -8_500_000_000_000_i64,
            OwnerNoteRecord {
                note_id: -8_500_000_000_000_i64,
                character_id: 0,
                item_id: 0,
                label: "legacy".into(),
                note: serde_json::to_string(&qstore).unwrap(),
                timestamp_unix: 1_825_000_000,
            },
        );
    });
    migrate_legacy_omega_subscriptions_if_needed(&ctx.db);
    assert_eq!(read_subscription_state(&ctx, provisioned_uid), (2, legacy_exp));

    // Corrupting legacy JSON after migration does not break typed subscription lookups
    ctx.db.with_mut_snapshot(|snap| {
        snap.owner_notes.get_mut(&-8_500_000_000_000_i64).unwrap().note = "not-json".into();
    });
    assert_eq!(read_subscription_state(&ctx, provisioned_uid), (2, legacy_exp));
    assert_eq!(sync_subscription(&ctx, provisioned_uid), (2, legacy_exp));

    // Legacy accounts preserve historical FILETIME / character timestamps across on_login & re-provisioning
    let legacy_uid = 42_001_u64;
    let legacy_ts = 1_650_000_000_u64;
    let legacy_ft = eve_db::clock::WallFileTime::from_unix_secs_saturating(legacy_ts).as_ticks();
    with_store(&ctx, |snap, store| {
        snap.cluster_and_runtime.account_created_unix.remove(&legacy_uid);
        store.account_create_date.insert(legacy_uid, legacy_ft);
    });
    on_login(&ctx, legacy_uid);
    let mut legacy_sess = auth_session(legacy_uid, 0, 0, 0);
    let legacy_dt = handle_inner(&ctx, &mut legacy_sess, "userSvc", "GetCreateDate", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(legacy_dt, PyRep::Integer(legacy_ft));
    assert_eq!(
        ctx.db.with_snapshot(|s| s.cluster_and_runtime.account_created_unix.get(&legacy_uid).copied()),
        Some(legacy_ts)
    );

    // Character-only legacy account preserves earliest character create_date_unix on login & provision_player_account
    let char_legacy_ts = 1_660_000_000_u64;
    let char_legacy_ft = eve_db::clock::WallFileTime::from_unix_secs_saturating(char_legacy_ts).as_ticks();
    let char_uid = ctx.db.provision_player_account("legacy_char_acct", "pw1");
    ctx.db.with_mut_snapshot(|snap| {
        snap.cluster_and_runtime.account_created_unix.remove(&char_uid);
        snap.characters.insert(
            90_420_002,
            eve_db::CharacterRecord {
                character_id: 90_420_002,
                user_id: char_uid,
                name: "LegacyPilot".into(),
                create_date_unix: char_legacy_ts,
                ..eve_db::CharacterRecord::default()
            },
        );
    });
    on_login(&ctx, char_uid);
    let mut char_sess = auth_session(char_uid, 90_420_002, 0, 0);
    let char_dt = handle_inner(&ctx, &mut char_sess, "userSvc", "GetCreateDate", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(char_dt, PyRep::Integer(char_legacy_ft));

    let char_uid_reprov = ctx.db.provision_player_account("legacy_char_reprov", "pw1");
    ctx.db.with_mut_snapshot(|snap| {
        snap.cluster_and_runtime.account_created_unix.remove(&char_uid_reprov);
        snap.characters.insert(
            90_420_003,
            eve_db::CharacterRecord {
                character_id: 90_420_003,
                user_id: char_uid_reprov,
                name: "ReprovPilot".into(),
                create_date_unix: char_legacy_ts,
                ..eve_db::CharacterRecord::default()
            },
        );
    });
    let _ = ctx.db.provision_player_account("legacy_char_reprov", "pw2");
    assert_eq!(
        ctx.db.with_snapshot(|s| s.cluster_and_runtime.account_created_unix.get(&char_uid_reprov).copied()),
        Some(char_legacy_ts)
    );
}

#[test]
fn omega_subscriptions_typed_isolation_across_identity_store_and_setomega_revert() {
    use eve_proto::quasar::{AuthoritativeContext, DynamicQuasarMessage, DynamicValue, GoogleAny};

    let ctx = test_ctx();
    let now = 1_830_000_000_u64;
    ctx.set_clock(Arc::new(eve_db::clock::VirtualServerClock::with_fixed_base(now)));

    let uid_a = ctx.db.provision_player_account("omega_iso_a", "secret");
    let uid_b = ctx.db.provision_player_account("omega_iso_b", "secret");
    let uid_c = ctx.db.provision_player_account("omega_iso_c", "secret");
    let char_a = 95_001_001_i64;
    let char_c = 95_001_003_i64;
    ctx.db.with_mut_snapshot(|snap| {
        let tpl = snap.characters.values().next().unwrap().clone();
        for (uid, cid) in [(uid_a, char_a), (uid_c, char_c)] {
            let mut ch = tpl.clone();
            ch.character_id = cid;
            ch.user_id = uid;
            ch.clone_grade = 1;
            ch.corporation_id = 1_000_009;
            snap.characters.insert(cid, ch);
        }
        assert_eq!(snap.adjust_unified_plex(char_c, 1_500), Some(1_500));
        let _ = snap
            .kv_mut(eve_db::Ns::CharTransferConsentToken)
            .set(uid_a as i64, "", &"xfer_tok");
    });

    // 1. Admin /setomega -> Quasar store Omega activation -> /setomega revert back to admin t0.
    let admin_t0 = now + 10 * 86_400;
    assert_eq!(set_subscription_expiry(&ctx, uid_a, admin_t0), (2, admin_t0));
    ctx.db.with_mut_snapshot(|snap| {
        let _ = crate::services::quasar_auth_user::try_activate_user_omega_license_in_snapshot(
            snap,
            uid_a,
            30 * 86_400,
            now,
        );
    });
    assert_eq!(read_subscription_state(&ctx, uid_a), (2, admin_t0 + 30 * 86_400));
    assert_eq!(set_subscription_expiry(&ctx, uid_a, admin_t0), (2, admin_t0));

    // 2. Unrelated user B mutates identity store -> must NOT clobber uid_a's reverted expiry or revoke.
    crate::services::quasar_auth_user::with_identity_store(&ctx.db, |st| {
        st.accepted_agreements.insert(uid_b, vec!["2026-12-01".into()]);
    });
    assert_eq!(read_subscription_state(&ctx, uid_a), (2, admin_t0));

    // Revoke via /setomega(0) then another unrelated with_identity_store by uid_b must NOT resurrect uid_a.
    assert_eq!(set_subscription_expiry(&ctx, uid_a, 0), (1, 0));
    crate::services::quasar_auth_user::with_identity_store(&ctx.db, |st| {
        st.accepted_agreements.insert(uid_b, vec!["2026-12-02".into()]);
    });
    assert_eq!(sync_subscription(&ctx, uid_a), (1, 0));

    // 3. user.license.api.GetRequest, entitlement.user.api.GetRequest, and character transfer QueueRequest
    // read typed omega_subscriptions rather than stale owner_notes JSON.
    let handlers = ctx.quasar_gateway.handlers.read().unwrap();
    let reg = &ctx.quasar_gateway.descriptors;
    let auth_a = AuthoritativeContext::for_session(
        Some(uid_a as i32),
        Some(char_a as u32),
        Some(1_000_009),
        0,
        "tranquility",
        vec![],
    );
    let any = GoogleAny::default();

    let lic_lapsed = handlers["eve_public.user.license.api.GetRequest"](
        &auth_a,
        &any,
        &DynamicQuasarMessage::new("GetRequest"),
    )
    .expect("license GetRequest when revoked");
    let lic_lapsed_dyn = reg
        .decode_dynamic("eve_public.user.license.api.GetResponse", &lic_lapsed.value)
        .unwrap();
    assert!(!format!("{lic_lapsed_dyn:?}").contains(&admin_t0.to_string()));

    let ent_lapsed = handlers["eve_public.entitlement.user.api.GetRequest"](
        &auth_a,
        &any,
        &DynamicQuasarMessage::new("GetRequest"),
    )
    .expect("entitlement GetRequest when revoked");
    assert!(ent_lapsed.value.is_empty());

    // Extend uid_a directly in typed storage (leaving stale 0 in owner_notes JSON) and verify transfer & getters see t2.
    let t2 = now + 90 * 86_400;
    assert_eq!(set_subscription_expiry(&ctx, uid_a, t2), (2, t2));
    crate::services::quasar_auth_user::with_identity_store(&ctx.db, |st| {
        st.accepted_agreements.insert(uid_b, vec!["2026-12-03".into()]);
    });
    assert_eq!(read_subscription_state(&ctx, uid_a), (2, t2));

    let lic_active = handlers["eve_public.user.license.api.GetRequest"](
        &auth_a,
        &any,
        &DynamicQuasarMessage::new("GetRequest"),
    )
    .expect("license GetRequest active");
    let lic_active_dyn = reg
        .decode_dynamic("eve_public.user.license.api.GetResponse", &lic_active.value)
        .unwrap();
    assert!(format!("{lic_active_dyn:?}").contains(&t2.to_string()));

    let ent_active = handlers["eve_public.entitlement.user.api.GetRequest"](
        &auth_a,
        &any,
        &DynamicQuasarMessage::new("GetRequest"),
    )
    .expect("entitlement GetRequest active");
    assert!(!ent_active.value.is_empty());

    // Stale owner_notes JSON still says 0 for uid_a; QueueRequest must still promote char_c to grade 2.
    ctx.db.with_mut_snapshot(|snap| {
        let mut stale = crate::services::quasar_auth_user::load_identity_store_from_snap(snap);
        stale.omega_subscriptions.insert(uid_a, 0);
        snap.owner_notes.insert(
            -8_500_000_000_000_i64,
            OwnerNoteRecord {
                note_id: -8_500_000_000_000_i64,
                character_id: 0,
                item_id: 0,
                label: "S:QUASAR_IDENTITY_STORE".into(),
                note: serde_json::to_string(&stale).unwrap(),
                timestamp_unix: 0,
            },
        );
    });
    let auth_c = AuthoritativeContext::for_session(
        Some(uid_c as i32),
        Some(char_c as u32),
        Some(1_000_009),
        0,
        "tranquility",
        vec![],
    );
    let mut xfer = DynamicQuasarMessage::new("QueueXfer");
    xfer.fields.insert(1, DynamicValue::Uint64(char_c as u64));
    xfer.fields.insert(2, DynamicValue::Uint64(uid_a));
    xfer.fields.insert(3, DynamicValue::String("xfer_tok".into()));
    assert!(handlers["eve.user.character.transfer.QueueRequest"](&auth_c, &any, &xfer).is_ok());
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.characters[&char_c].user_id, uid_a);
        assert_eq!(snap.characters[&char_c].clone_grade, 2);
    });

    // 4. Partial legacy migration: fills missing uid_b from legacy note even when uid_a already exists in typed map.
    let legacy_b_exp = now + 45 * 86_400;
    ctx.db.with_mut_snapshot(|snap| {
        let mut qstore = crate::services::quasar_auth_user::load_identity_store_from_snap(snap);
        qstore.omega_subscriptions.insert(uid_b, legacy_b_exp);
        qstore.omega_subscriptions.insert(uid_a, 123); // stale legacy must NOT overwrite typed t2
        snap.owner_notes.insert(
            -8_500_000_000_000_i64,
            OwnerNoteRecord {
                note_id: -8_500_000_000_000_i64,
                character_id: 0,
                item_id: 0,
                label: "S:QUASAR_IDENTITY_STORE".into(),
                note: serde_json::to_string(&qstore).unwrap(),
                timestamp_unix: 0,
            },
        );
    });
    migrate_legacy_omega_subscriptions_if_needed(&ctx.db);
    assert_eq!(read_subscription_state(&ctx, uid_b), (2, legacy_b_exp));
    assert_eq!(read_subscription_state(&ctx, uid_a), (2, t2));
}

#[tokio::test]
async fn activate_character_resculpt_v24_certificates_and_item_id_validation() {
    let ctx = test_ctx();
    let uid = 51_u64;
    let cid = 90_000_051_i64;
    let other_cid = 90_000_052_i64;
    let station_id = 60_003_760_i64;
    let kw = HashMap::new();

    if !ctx.sde.types.is_empty() {
        let expected_names = [
            (34132_u32, "Pilot's Body Resculpt Certificate"),
            (89956_u32, "Pilot's Body Resculpt Certificate (Untradeable)"),
        ];
        for (tid, expected_name) in expected_names {
            let ty = ctx
                .sde
                .types
                .get(&tid)
                .unwrap_or_else(|| panic!("V24 SDE missing resculpt cert type_id={tid}"));
            assert_eq!(ty.name, expected_name);
            assert!(ty.published, "resculpt cert {tid} should be published");
            assert_eq!(ty.group_id, 1301, "resculpt cert {tid} belongs to Services group 1301");
            assert_eq!(ty.category_id, 5, "resculpt cert {tid} belongs to Accessories category 5");
        }
        assert_eq!(
            ctx.sde.types.get(&28662).map(|t| t.name.as_str()),
            Some("Kronos Blueprint")
        );
        assert_eq!(
            ctx.sde.types.get(&33502).map(|t| t.name.as_str()),
            Some("Guristas Sentry")
        );
        for ty in ctx.sde.types.values().filter(|t| t.group_id == 1301) {
            if ty.name.to_ascii_lowercase().contains("resculpt") {
                assert!(
                    is_resculpt_certificate_type(ty.type_id),
                    "unhandled Services resculpt type {} ({})",
                    ty.type_id,
                    ty.name
                );
            }
        }
    }
    assert!(!is_resculpt_certificate_type(28662));
    assert!(!is_resculpt_certificate_type(33502));
    assert!(!is_resculpt_certificate_type(34133));

    let kronos_bp_id = 970_001_i64;
    let guristas_sentry_id = 970_002_i64;
    let mct_cert_id = 970_003_i64;
    let cert_tradeable_id = 970_004_i64;
    let cert_untradeable_id = 970_005_i64;
    let other_char_cert_id = 970_006_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters[&90_000_001].clone();
        ch.character_id = cid;
        ch.user_id = uid;
        ch.station_id = Some(station_id);
        snap.characters.insert(cid, ch);

        for (iid, tid, owner, qty) in [
            (kronos_bp_id, 28662_u32, cid, 1),
            (guristas_sentry_id, 33502, cid, 1),
            (mct_cert_id, 34133, cid, 1),
            (other_char_cert_id, 34132, other_cid, 1),
        ] {
            snap.items.insert(
                iid,
                InventoryItemRecord {
                    item_id: iid,
                    type_id: tid,
                    owner_id: owner,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: qty,
                    singleton: false,
                    ..Default::default()
                },
            );
        }
    });

    let mut sess = auth_session(uid, cid, 98_000_001, 30_000_142);
    sess.station_id = Some(station_id);

    // Invalid types (Kronos Blueprint 28662, Guristas Sentry 33502, MCT 34133) and foreign cert rejected.
    for args in [
        vec![],
        vec![PyRep::Integer(kronos_bp_id)],
        vec![PyRep::Integer(guristas_sentry_id)],
        vec![PyRep::Integer(mct_cert_id)],
        vec![PyRep::Integer(other_char_cert_id)],
    ] {
        let err = handle(&ctx, &mut sess, "userSvc", "ActivateCharacterReSculpt", &args, &kw)
            .await
            .expect("handled")
            .expect_err("invalid resculpt target must fail");
        assert_eq!(err.code, "UserError");
        assert_eq!(err.message, "NoResculptCertificateFound");
    }

    ctx.db.with_snapshot(|snap| {
        assert!(!snap.cluster_and_runtime.resculpt_pending.contains(&cid));
        assert!(snap.items.contains_key(&kronos_bp_id));
        assert!(snap.items.contains_key(&guristas_sentry_id));
        assert!(snap.items.contains_key(&mct_cert_id));
    });

    // Seed stacked V24 tradeable (34132) and untradeable (89956) certificates.
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            cert_tradeable_id,
            InventoryItemRecord {
                item_id: cert_tradeable_id,
                type_id: 34132,
                owner_id: cid,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 2,
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            cert_untradeable_id,
            InventoryItemRecord {
                item_id: cert_untradeable_id,
                type_id: 89956,
                owner_id: cid,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 2,
                singleton: false,
                ..Default::default()
            },
        );
    });

    // Bad explicit item_id / malformed args must NOT fall back to consuming valid certificates.
    for bad_args in [
        vec![PyRep::Integer(kronos_bp_id)],
        vec![PyRep::Integer(guristas_sentry_id)],
        vec![PyRep::Integer(mct_cert_id)],
        vec![PyRep::Integer(other_char_cert_id)],
        vec![PyRep::Integer(999_888_777)],
        vec![PyRep::Integer(0)],
        vec![PyRep::Integer(-1)],
        vec![PyRep::String("bad".into())],
        vec![PyRep::None],
        vec![PyRep::Integer(cert_tradeable_id), PyRep::Integer(cert_untradeable_id)],
    ] {
        let err = handle(&ctx, &mut sess, "userSvc", "ActivateCharacterReSculpt", &bad_args, &kw)
            .await
            .expect("handled")
            .expect_err("explicit invalid arg must not fallback");
        assert_eq!(err.message, "NoResculptCertificateFound");
    }
    for (bad_args, bad_kw_key, bad_kw_val) in [
        (vec![], "itemID", PyRep::None),
        (vec![], "itemID", PyRep::Integer(0)),
        (vec![], "itemID", PyRep::Integer(-1)),
        (vec![], "itemID", PyRep::String("bad".into())),
        (vec![], "itemID", PyRep::Integer(kronos_bp_id)),
        (vec![], "item_id", PyRep::Integer(cert_untradeable_id)),
        (vec![PyRep::None], "itemID", PyRep::Integer(cert_untradeable_id)),
        (vec![PyRep::Integer(cert_tradeable_id)], "itemID", PyRep::String("bad".into())),
        (vec![PyRep::Integer(cert_tradeable_id)], "itemID", PyRep::Integer(cert_tradeable_id)),
    ] {
        let mut bad_kw = HashMap::new();
        bad_kw.insert(bad_kw_key.to_string(), bad_kw_val);
        let err = handle(&ctx, &mut sess, "userSvc", "ActivateCharacterReSculpt", &bad_args, &bad_kw)
            .await
            .expect("handled")
            .expect_err("malformed/mixed kwargs must fail without fallback");
        assert_eq!(err.message, "NoResculptCertificateFound");
    }
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&cert_tradeable_id].quantity, 2);
        assert_eq!(snap.items[&cert_untradeable_id].quantity, 2);
        assert!(!snap.cluster_and_runtime.resculpt_pending.contains(&cid));
    });

    // Explicit positional item_id with live wire `machoVersion` kwarg selects cert_untradeable (89956)
    // and leaves cert_tradeable (34132) untouched.
    let mut macho_kw = HashMap::new();
    macho_kw.insert("machoVersion".to_string(), PyRep::Integer(1));
    let ok1 = handle(
        &ctx,
        &mut sess,
        "userSvc",
        "ActivateCharacterReSculpt",
        &[PyRep::Integer(cert_untradeable_id)],
        &macho_kw,
    )
    .await
    .expect("handled")
    .expect("activate 89956 by item_id with machoVersion kwarg");
    assert_eq!(ok1, PyRep::Bool(true));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&cert_untradeable_id].quantity, 1);
        assert_eq!(snap.items[&cert_tradeable_id].quantity, 2);
        assert!(snap.cluster_and_runtime.resculpt_pending.contains(&cid));
        assert_eq!(snap.cluster_and_runtime.account_resculpt_tokens.get(&uid.to_string()).copied(), Some(1));
        assert_eq!(snap.cluster_and_runtime.account_resculpt_tokens.get(&cid.to_string()).copied(), Some(1));
    });

    // kwargs itemID consumes remaining unit of cert_untradeable (89956) and removes the stack.
    let mut kw_id = HashMap::new();
    kw_id.insert("itemID".to_string(), PyRep::Integer(cert_untradeable_id));
    let ok2 = handle(&ctx, &mut sess, "userSvc", "ActivateCharacterReSculpt", &[], &kw_id)
        .await
        .expect("handled")
        .expect("activate 89956 by kwargs itemID");
    assert_eq!(ok2, PyRep::Bool(true));
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&cert_untradeable_id));
        assert_eq!(snap.items[&cert_tradeable_id].quantity, 2);
    });

    // Explicit positional item_id activates tradeable cert (34132) twice until stack removed.
    assert_eq!(
        handle(
            &ctx,
            &mut sess,
            "userSvc",
            "ActivateCharacterReSculpt",
            &[PyRep::Integer(cert_tradeable_id)],
            &kw,
        )
        .await
        .expect("handled")
        .expect("activate 34132 #1"),
        PyRep::Bool(true)
    );
    ctx.db.with_snapshot(|snap| assert_eq!(snap.items[&cert_tradeable_id].quantity, 1));

    assert_eq!(
        handle(
            &ctx,
            &mut sess,
            "userSvc",
            "ActivateCharacterReSculpt",
            &[PyRep::Integer(cert_tradeable_id)],
            &kw,
        )
        .await
        .expect("handled")
        .expect("activate 34132 #2"),
        PyRep::Bool(true)
    );
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&cert_tradeable_id));
        assert_eq!(snap.cluster_and_runtime.account_resculpt_tokens.get(&uid.to_string()).copied(), Some(4));
        assert_eq!(snap.cluster_and_runtime.account_resculpt_tokens.get(&cid.to_string()).copied(), Some(4));
    });

    // Replay on consumed item_id fails.
    let replay_err = handle(
        &ctx,
        &mut sess,
        "userSvc",
        "ActivateCharacterReSculpt",
        &[PyRep::Integer(cert_tradeable_id)],
        &kw,
    )
    .await
    .expect("handled")
    .expect_err("replay on consumed cert must fail");
    assert_eq!(replay_err.message, "NoResculptCertificateFound");
}
