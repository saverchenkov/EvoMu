//! Unit tests verifying C9 typed handler direct-dispatch wire shapes.

use eve_proto::PyRep;

#[tokio::test]
async fn quasar_c9_typed_handlers_direct_dispatch_wire_shapes() {
    let ctx = crate::router::ServerContext::new();
    let corp_id = 98_000_001_i64;
    eve_testkit::legal_fixture::seed_legal_corp_member(
        &ctx.db,
        90_000_001,
        corp_id,
        "C9 Direct Corp",
        "C9DC",
        false,
        u64::MAX,
        None,
    );
    let uid = ctx.db.with_mut_snapshot(|snap| {
        let uid = snap.characters.get(&90_000_001).unwrap().user_id;
        snap.fw_system_occupations.insert(
            30_000_142,
            eve_db::FwSystemOccupationRecord {
                solar_system_id: 30_000_142,
                owner_faction_id: 500_001,
                occupier_faction_id: 500_001,
                victory_points: 1_500,
                victory_points_threshold: 3_000,
            },
        );
        uid
    });
    let mut sess = eve_machonet::SessionState::new(93_602);
    sess.user_id = Some(uid);
    sess.character_id = Some(90_000_001);
    ctx.sync_session(&mut sess);
    let kw = std::collections::HashMap::new();

    let dev = ctx
        .dispatch_rpc(
            &mut sess,
            "devIndexManager",
            None,
            "GetAllDevelopmentIndices",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("GetAllDevelopmentIndices");
    assert!(matches!(dev, PyRep::Dict(_)));

    let vp = ctx
        .dispatch_rpc(
            &mut sess,
            "fwVictoryPointMgr",
            None,
            "GetLocalVictoryPointState",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("GetLocalVictoryPointState");
    let PyRep::Tuple(vp_parts) = vp else {
        panic!("expected 2-tuple from GetLocalVictoryPointState");
    };
    assert_eq!(vp_parts[0], PyRep::Integer(30_000_142));
    assert_eq!(vp_parts[1].dict_get("victoryPoints"), Some(&PyRep::Integer(1_500)));
}
