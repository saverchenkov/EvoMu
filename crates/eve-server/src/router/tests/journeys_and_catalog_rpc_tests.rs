//! End-to-end journey RPC helpers for missions, fleets, living world, and crimewatch (`E2E-09` through `E2E-17`).

use crate::router::ServerContext;
use eve_machonet::SessionState;
use eve_proto::PyRep;
use std::collections::HashMap;

fn agent_action_info(rep: &PyRep) -> &PyRep {
    match rep {
        PyRep::Tuple(items) if items.len() == 2 => &items[1],
        other => other,
    }
}

pub(super) async fn run_e2e_09_to_12(ctx: &ServerContext, session: &mut SessionState) {
    let empty = HashMap::new();
    let jita_handle = ctx.systems.get_or_spawn(30_000_142);

    let undock_m = ctx
        .dispatch_rpc(session, "stationSvc", None, "Undock", &[], &empty, None)
        .await
        .unwrap();
    let PyRep::KeyVal(um_kv) = undock_m else {
        panic!("Expected Undock KeyVal");
    };
    let mut cur_b_id = um_kv.get("beyonceBoundID").unwrap().as_i64().unwrap() as u64;
    ctx.dispatch_rpc(session, "beyonce", Some(cur_b_id), "CmdStop", &[], &empty, None)
        .await
        .unwrap();
    if let (Some(ship_id), Ok(Some((_, convoy_ball)))) = (
        session.ship_id,
        jita_handle.get_ball_snapshot(800_000_001).await,
    ) {
        jita_handle
            .set_ball_position(ship_id, convoy_ball.position + glam::DVec3::new(1_000.0, 0.0, 0.0))
            .await;
    }

    // E2E-17 (while in space in Jita): Living World 3-Tier LOD Materialization (auto-triggered on Undock), Convoy Combat Destruction, & +15% NPC Price Spike
    if let Some(ship_id) = session.ship_id {
        let _ = jita_handle
            .add_target_lock(
                ship_id,
                eve_destiny::TargetLock {
                    target_id: 800_000_001,
                    lock_time_ms: 0.0,
                    remaining_lock_ms: 0.0,
                    locked: true,
                    max_range_m: None,
                },
            )
            .await;
    }
    let mut lw_destroyed = false;
    let mut lw_wreck_id = 0_i64;
    for _ in 0..10 {
        for _ in 0..5 {
            let _ = jita_handle.step_manual(1.0).await.unwrap();
        }
        let lw_res = ctx
            .dispatch_rpc(
                session,
                "dogmaIM",
                None,
                "Activate",
                &[
                    PyRep::Integer(100_000_005),
                    PyRep::String("projectileFired".into()),
                    PyRep::Integer(800_000_001),
                    PyRep::Integer(0),
                ],
                &empty,
                None,
            )
            .await
            .unwrap();
        let PyRep::KeyVal(lw_kv) = lw_res else {
            panic!("Expected Living World combat destruction KeyVal");
        };
        if lw_kv.get("destroyed") == Some(&PyRep::Bool(true)) {
            lw_destroyed = true;
            lw_wreck_id = lw_kv
                .get("wreckItemID")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            break;
        }
    }
    assert!(lw_destroyed);
    assert!(lw_wreck_id > 0);
    assert!(
        ctx.living_world
            .get_convoy(800_000_001)
            .is_some_and(|c| c.destroyed)
    );
    let lw_new_ask = ctx.db.with_snapshot(|s| {
        s.market_orders
            .get(&700_000_001)
            .map(|o| o.price.to_wire_f64())
            .unwrap_or(0.0)
    });
    assert!((lw_new_ask - 5.0).abs() < 1e-6);

    // E2E-09: Jump Jita (30000142) -> Perimeter (30000144) for L1 Caldari Navy Security BasicAgent 3012018 (`Ogyura Unao`),
    // run Combat NPC Room Clear, Acceleration Gate (`keeper`), & 16-Mission Storyline Trigger, then return to Jita 4-4.
    ctx.dispatch_rpc(
        session,
        "beyonce",
        Some(cur_b_id),
        "CmdWarpToStuff",
        &[PyRep::String("item".into()), PyRep::Integer(50_001_249)],
        &empty,
        None,
    )
    .await
    .unwrap();
    for _ in 0..200 {
        let _ = jita_handle.step_manual(1.0).await.unwrap();
    }
    ctx.advance_secs(30);
    let jump_perim = ctx
        .dispatch_rpc(
            session,
            "beyonce",
            Some(cur_b_id),
            "CmdStargateJump",
            &[PyRep::Integer(50_001_249)],
            &empty,
            None,
        )
        .await
        .unwrap();
    let PyRep::KeyVal(jp_kv) = jump_perim else {
        panic!("Expected Perimeter jump KeyVal");
    };
    cur_b_id = jp_kv.get("beyonceBoundID").unwrap().as_i64().unwrap() as u64;
    let perim_handle = ctx.systems.get_or_spawn(30_000_144);
    ctx.dispatch_rpc(session, "beyonce", Some(cur_b_id), "CmdStop", &[], &empty, None)
        .await
        .unwrap();
    let perim_agent_oid = ctx.bind_object(session, "agentMgr", 3_012_018).unwrap();
    let mut storyline_triggered = false;
    for iter in 1..=16i64 {
        if iter == 1 {
            // Warp to station 60_003_754 in Perimeter so pilot can dock to accept offers from 3_012_018
            ctx.dispatch_rpc(
                session,
                "beyonce",
                Some(cur_b_id),
                "CmdWarpToStuff",
                &[PyRep::String("item".into()), PyRep::Integer(60_003_754)],
                &empty,
                None,
            )
            .await
            .unwrap();
            for _ in 0..200 {
                let _ = perim_handle.step_manual(1.0).await.unwrap();
            }
            ctx.advance_secs(15);
            ctx.dispatch_rpc(
                session,
                "stationSvc",
                None,
                "Dock",
                &[PyRep::Integer(60_003_754)],
                &empty,
                None,
            )
            .await
            .unwrap();
        }
        let req_m = ctx
            .dispatch_rpc(
                session,
                "agentMgr",
                Some(perim_agent_oid),
                "DoAction",
                &[PyRep::Integer(2)],
                &empty,
                None,
            )
            .await
            .unwrap();
        let req_info = agent_action_info(&req_m);
        let mid = req_info
            .dict_get("missionID")
            .expect("Expected DoAction(RequestMission) missionID")
            .as_i64()
            .unwrap();
        let acc_m = ctx
            .dispatch_rpc(
                session,
                "agentMgr",
                Some(perim_agent_oid),
                "DoAction",
                &[PyRep::Integer(3), PyRep::Integer(mid)],
                &empty,
                None,
            )
            .await
            .unwrap();
        let acc_info = agent_action_info(&acc_m);
        assert_eq!(acc_info.dict_get("spawnedNpcBallID"), Some(&PyRep::None));
        let bm_id = acc_info.dict_get("bookmarkID").unwrap().as_i64().unwrap();
        if let Some(ship_id) = session.ship_id {
            ctx.db.with_mut_snapshot(|snap| {
                if let Some(ammo) = snap.items.get_mut(&100_000_040) {
                    ammo.quantity = 120;
                } else {
                    snap.items.insert(
                        100_000_040,
                        eve_db::InventoryItemRecord {
                            item_id: 100_000_040,
                            type_id: 21924,
                            owner_id: 90_000_001,
                            location_id: ship_id,
                            flag: eve_db::InventoryFlag::HiSlot0,
                            quantity: 120,
                            singleton: false,
                            version: 1,
                            ..Default::default()
                        },
                    );
                }
            });
            ctx.invalidate_ship_fitting(ship_id);
        }
        ctx.advance_secs(15);
        let PyRep::KeyVal(undock_kv) = ctx
            .dispatch_rpc(session, "stationSvc", None, "Undock", &[], &empty, None)
            .await
            .unwrap()
        else {
            panic!("Expected Undock KeyVal");
        };
        cur_b_id = undock_kv.get("beyonceBoundID").unwrap().as_i64().unwrap() as u64;
        ctx.dispatch_rpc(
            session,
            "beyonce",
            Some(cur_b_id),
            "CmdWarpToStuff",
            &[PyRep::String("bookmark".into()), PyRep::Integer(bm_id)],
            &empty,
            None,
        )
        .await
        .unwrap();
        for _ in 0..200 {
            let _ = perim_handle.step_manual(1.0).await.unwrap();
        }
        ctx.dispatch_rpc(session, "beyonce", Some(cur_b_id), "CmdStop", &[], &empty, None)
            .await
            .unwrap();
        let npc_ball_id = ctx.db.with_snapshot(|snap| {
            snap.missions
                .get_by_character_template(90_000_001, mid as u32)
                .expect("accepted mission after pocket warp")
                .spawned_npc_ball_ids()[0]
        });
        ctx.dispatch_rpc(
            session,
            "beyonce",
            Some(cur_b_id),
            "CmdFollowBall",
            &[PyRep::Integer(npc_ball_id), PyRep::Real(500.0)],
            &empty,
            None,
        )
        .await
        .unwrap();
        for _ in 0..50 {
            let _ = perim_handle.step_manual(1.0).await.unwrap();
        }
        ctx.dispatch_rpc(session, "beyonce", Some(cur_b_id), "CmdStop", &[], &empty, None)
            .await
            .unwrap();
        if let Some(ship_id) = session.ship_id {
            let _ = perim_handle
                .add_target_lock(
                    ship_id,
                    eve_destiny::TargetLock {
                        target_id: npc_ball_id,
                        lock_time_ms: 0.0,
                        remaining_lock_ms: 0.0,
                        locked: true,
                        max_range_m: None,
                    },
                )
                .await;
        }
        ctx.set_invention_roll_override(Some(0.001));
        let mut destroyed = false;
        for _ in 0..200 {
            for _ in 0..5 {
                let _ = perim_handle.step_manual(1.0).await.unwrap();
            }
            let shot = ctx
                .dispatch_rpc(
                    session,
                    "dogmaIM",
                    None,
                    "Activate",
                    &[
                        PyRep::Integer(100_000_005),
                        PyRep::String("projectileFired".into()),
                        PyRep::Integer(npc_ball_id),
                        PyRep::Integer(0),
                    ],
                    &empty,
                    None,
                )
                .await
                .unwrap();
            if let PyRep::KeyVal(skv) = shot {
                if skv.get("destroyed") == Some(&PyRep::Bool(true)) {
                    destroyed = true;
                    break;
                }
            }
        }
        ctx.set_invention_roll_override(None);
        assert!(destroyed, "NPC should be destroyed during combat sequence");
        ctx.dispatch_rpc(
            session,
            "keeper",
            None,
            "ActivateAccelerationGate",
            &[PyRep::Integer(mid)],
            &empty,
            None,
        )
        .await
        .unwrap();
        if iter == 1 {
            // Regular L1 encounter is not remote-eligible; DoAction(7) from space must fail.
            let remote_err = ctx
                .dispatch_rpc(
                    session,
                    "agentMgr",
                    Some(perim_agent_oid),
                    "DoAction",
                    &[PyRep::Integer(7), PyRep::Integer(mid)],
                    &empty,
                    None,
                )
                .await
                .unwrap_err();
            assert_eq!(remote_err.code, "CannotCompleteRemotely");
        }
        // Warp back and dock at station 60_003_754 to complete co-located via DoAction(6).
        ctx.dispatch_rpc(
            session,
            "beyonce",
            Some(cur_b_id),
            "CmdWarpToStuff",
            &[PyRep::String("item".into()), PyRep::Integer(60_003_754)],
            &empty,
            None,
        )
        .await
        .unwrap();
        for _ in 0..200 {
            let _ = perim_handle.step_manual(1.0).await.unwrap();
        }
        ctx.advance_secs(15);
        ctx.dispatch_rpc(
            session,
            "stationSvc",
            None,
            "Dock",
            &[PyRep::Integer(60_003_754)],
            &empty,
            None,
        )
        .await
        .unwrap();
        let mres = ctx
            .dispatch_rpc(
                session,
                "agentMgr",
                Some(perim_agent_oid),
                "DoAction",
                &[PyRep::Integer(6), PyRep::Integer(mid)],
                &empty,
                None,
            )
            .await
            .unwrap();
        if agent_action_info(&mres).dict_get("storylineTriggered") == Some(&PyRep::Bool(true)) {
            storyline_triggered = true;
        }
    }
    assert!(
        storyline_triggered,
        "16th mission must trigger storyline offer"
    );

    // Undock from Perimeter station before returning to Jita.
    ctx.advance_secs(15);
    let PyRep::KeyVal(post_loop_undock) = ctx
        .dispatch_rpc(session, "stationSvc", None, "Undock", &[], &empty, None)
        .await
        .unwrap()
    else {
        panic!("Expected Undock KeyVal after mission loop");
    };
    cur_b_id = post_loop_undock.get("beyonceBoundID").unwrap().as_i64().unwrap() as u64;

    // Return Perimeter (30000144, gate 50002185) -> Jita (30000142) and warp back to Jita 4-4 (60003760)
    ctx.dispatch_rpc(
        session,
        "beyonce",
        Some(cur_b_id),
        "CmdWarpToStuff",
        &[PyRep::String("item".into()), PyRep::Integer(50_002_185)],
        &empty,
        None,
    )
    .await
    .unwrap();
    for _ in 0..200 {
        let _ = perim_handle.step_manual(1.0).await.unwrap();
    }
    ctx.advance_secs(65);
    let jump_jita = ctx
        .dispatch_rpc(
            session,
            "beyonce",
            Some(cur_b_id),
            "CmdStargateJump",
            &[PyRep::Integer(50_002_185)],
            &empty,
            None,
        )
        .await
        .unwrap();
    let PyRep::KeyVal(jj_kv) = jump_jita else {
        panic!("Expected Jita return jump KeyVal");
    };
    cur_b_id = jj_kv.get("beyonceBoundID").unwrap().as_i64().unwrap() as u64;
    ctx.dispatch_rpc(
        session,
        "beyonce",
        Some(cur_b_id),
        "CmdWarpToStuff",
        &[PyRep::String("item".into()), PyRep::Integer(60_003_760)],
        &empty,
        None,
    )
    .await
    .unwrap();
    for _ in 0..200 {
        let _ = jita_handle.step_manual(1.0).await.unwrap();
    }
    ctx.advance_secs(30);
    ctx.dispatch_rpc(session, "beyonce", Some(cur_b_id), "CmdStop", &[], &empty, None)
        .await
        .unwrap();

    // E2E-10: Fleet Creation, EveMail, & Bookmark Creation
    ctx.dispatch_rpc(session, "fleetObjectHandler", None, "CreateFleet", &[], &empty, None)
        .await
        .unwrap();
    ctx.dispatch_rpc(
        session,
        "bookmark",
        None,
        "BookmarkLocation",
        &[PyRep::String("Wormhole Entry".into())],
        &empty,
        None,
    )
    .await
    .unwrap();
    ctx.dispatch_rpc(
        session,
        "mailMgr",
        None,
        "SendMail",
        &[
            PyRep::Integer(90_000_002),
            PyRep::String("o7".into()),
            PyRep::String("Fly safe!".into()),
        ],
        &empty,
        None,
    )
    .await
    .unwrap();
}
