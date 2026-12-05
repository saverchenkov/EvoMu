//! Unit tests for RPC dispatch gates, `MachoBindObject`, and Quasar gateway routing.

use crate::router::ServerContext;
use eve_machonet::{service_roles, SessionState};
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

fn test_ctx() -> ServerContext {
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

#[tokio::test]
async fn dispatch_gates_timecontrol_macho_bind_and_quasar_domains() {
    let ctx = test_ctx();
    let mut session = SessionState::default();
    session.session_id = 777;
    session.user_id = Some(1);
    session.character_id = Some(90_000_001);
    session.solar_system_id = Some(30_000_142);

    // Feature flag disabled gates
    ctx.feature_flags
        .write()
        .expect("feature_flags lock poisoned")
        .enable_living_world = false;
    let tale_err = ctx
        .dispatch_rpc(&mut session, "taleMgr", None, "", &[], &HashMap::new(), None)
        .await
        .unwrap_err();
    assert!(tale_err.message.contains("disabled"));
    ctx.feature_flags
        .write()
        .expect("feature_flags lock poisoned")
        .enable_living_world = true;

    ctx.feature_flags
        .write()
        .expect("feature_flags lock poisoned")
        .enable_quasar_gateway = false;
    let err = ctx
        .dispatch_rpc(
            &mut session,
            "publicGatewaySvc",
            None,
            "SendRequest",
            &[],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "FeatureDisabled");
    ctx.feature_flags
        .write()
        .expect("feature_flags lock poisoned")
        .enable_quasar_gateway = true;

    // Non-GM denied on timeControl & slash
    let err = ctx
        .dispatch_rpc(
            &mut session,
            "timeControl",
            None,
            "AdvanceClock",
            &[PyRep::Integer(10)],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "InsufficientRole");

    let err = ctx
        .dispatch_rpc(&mut session, "slash", None, "SlashCmd", &[], &HashMap::new(), None)
        .await
        .unwrap_err();
    assert_eq!(err.code, "InsufficientRole");

    // Grant GM role and test AdvanceClock (negative -> InvalidArgument, positive -> true) & FastForwardSessionTimer
    session.role = service_roles::ROLE_GMH | service_roles::ROLE_QA;
    let err = ctx
        .dispatch_rpc(
            &mut session,
            "timeControl",
            None,
            "AdvanceClock",
            &[PyRep::Integer(-5)],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "InvalidArgument");

    let res = ctx
        .dispatch_rpc(
            &mut session,
            "timeControl",
            None,
            "AdvanceClock",
            &[PyRep::Integer(15)],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(res, PyRep::Bool(true));

    let ff = ctx
        .dispatch_rpc(
            &mut session,
            "timeControl",
            None,
            "FastForwardSessionTimer",
            &[],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(ff, PyRep::Bool(true));

    // PublicGateway unknown domain check
    let err = ctx
        .dispatch_rpc(
            &mut session,
            "publicGatewaySvc",
            None,
            "SendRequest",
            &[PyRep::String("nonexistent.domain".into())],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "UnknownQuasarDomain");

    // MachoResolveObject & MachoBindObject (with string moniker and invalid arg)
    let node = ctx
        .dispatch_rpc(
            &mut session,
            "invbroker",
            None,
            "MachoResolveObject",
            &[PyRep::Integer(60_003_760)],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(node, PyRep::Integer(eve_machonet::MACHO_PROXY_NODE_ID as i64));

    assert!(ctx
        .dispatch_rpc(&mut session, "invbroker", None, "MachoBindObject", &[], &HashMap::new(), None)
        .await
        .is_err());

    if let Some(cid) = session.character_id {
        eve_testkit::legal_fixture::seed_legal_corp_member(
            &ctx.db,
            cid,
            98_000_001,
            "Dispatch Test Corp",
            "DSTC",
            true,
            eve_db::corp_roles::ROLE_DIRECTOR,
            None,
        );
        ctx.sync_session(&mut session);
    }
    let bound = ctx
        .dispatch_rpc(
            &mut session,
            "corpRegistry",
            None,
            "MachoBindObject",
            &[PyRep::Integer(98_000_001)],
            &HashMap::new(),
            Some("machoNet:26000"),
        )
        .await
        .unwrap();
    assert!(matches!(bound, PyRep::Tuple(_)));
    assert!(ctx
        .dispatch_rpc(
            &mut session,
            "corpRegistry",
            None,
            "MachoBindObject",
            &[PyRep::Integer(98_000_002)],
            &HashMap::new(),
            Some("machoNet:26000"),
        )
        .await
        .is_err());

    // Unimplemented RPC on an internal non-client service returns UnimplementedRPC
    let err = ctx
        .dispatch_rpc(
            &mut session,
            "timeControl",
            None,
            "",
            &[],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "UnimplementedRPC");
}

#[tokio::test]
async fn macho_bind_object_forms_and_scan_mgr_routing() {
    let ctx = test_ctx();

    // MachoBindObject forms (string objectID, tuple objectID, invalid arg, piggybacked call, machoNet:26000)
    let mut sess = eve_machonet::SessionState::default();
    sess.session_id = 88_001;
    sess.user_id = Some(101);
    sess.character_id = Some(90_000_001);
    sess.solar_system_id = Some(30_000_142);

    let bound_tuple_res = ctx
        .dispatch_rpc(
            &mut sess,
            "beyonce",
            None,
            "MachoBindObject",
            &[
                eve_proto::PyRep::Tuple(vec![eve_proto::PyRep::Integer(30_000_142)]),
                eve_proto::PyRep::Tuple(vec![
                    eve_proto::PyRep::String("UpdateStateRequest".into()),
                    eve_proto::PyRep::Tuple(vec![]),
                    eve_proto::PyRep::Dict(vec![(
                        eve_proto::PyRep::String("extra".into()),
                        eve_proto::PyRep::Integer(1),
                    )]),
                ]),
            ],
            &Default::default(),
            Some("machoNet:26000"),
        )
        .await;
    assert!(bound_tuple_res.is_ok());

    let bad_bind = ctx
        .dispatch_rpc(
            &mut sess,
            "beyonce",
            None,
            "MachoBindObject",
            &[eve_proto::PyRep::None],
            &Default::default(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_bind.code, "InvalidArgument");

    let scan_mgr_res = ctx
        .dispatch_rpc(
            &mut sess,
            "scanMgr",
            None,
            "GetSystemScanMgr",
            &[eve_proto::PyRep::Integer(30_000_142)],
            &Default::default(),
            Some("machoNet:26000"),
        )
        .await;
    assert!(matches!(scan_mgr_res, Ok(eve_proto::PyRep::SubStruct(_))));
}

