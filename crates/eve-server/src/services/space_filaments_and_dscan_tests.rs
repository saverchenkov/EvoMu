//! Semantic unit tests split from `space_cyno_filaments_tests`.

#![forbid(unsafe_code)]

use super::*;

use crate::router::BoundObjectEntry;
use crate::services::mobile_deployables::{
    write_deployable_state_snap, MobileDeployableRecord,
};
use eve_db::types::FleetRecord;
use eve_db::InventoryFlag;
use eve_proto::PyRep;
use glam::DVec3;
use std::collections::HashMap;

#[tokio::test]
async fn random_jump_filament_teleports_fleet_away_from_stargates() {
    let mut ctx = test_ctx();
    let cur_sys = 30000142;
    let char_id = 95_301;
    let ship_id = 77_301;
    let filament_tid = 99_620;
    // Attribute 3025 = filamentSystemDistributionID: 4041 = Noise/Needlejack Null-Sec
    clone_type_with(
        &mut ctx.sde,
        58958,
        filament_tid,
        4041,
        30,
        0.1,
        0.0,
        &[(3025, 4041.0)],
    );

    let fil_item_id = ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("demo char");
        ch.character_id = char_id;
        ch.solar_system_id = cur_sys;
        ch.active_ship_id = ship_id;
        ch.station_id = None;
        ch.structure_id = None;
        snap.characters.insert(char_id, ch);
        snap.fleets.insert(
            7301,
            FleetRecord {
                fleet_id: 7301,
                boss_id: char_id,
                members: vec![char_id],
                wings: vec![],
                squads: vec![],
                free_move: true,
                is_registered: false,
                ..Default::default()
            },
        );
        put_item(snap, ship_id, 588, char_id, i64::from(cur_sys), InventoryFlag::Hangar, 1, true);
        put_item(
            snap,
            77_302,
            filament_tid,
            char_id,
            ship_id,
            InventoryFlag::Cargo,
            2,
            false,
        )
    });
    let sys_h = ctx.systems.get_or_spawn(cur_sys);
    // Safe deep-space coordinate > 1,000,000 m from all gates/stations
    spawn_ship(
        &sys_h,
        ship_id,
        588,
        25,
        6,
        DVec3::new(1.5e13, -2.1e13, 0.9e13),
        DVec3::ZERO,
        false,
    )
    .await;

    let mut sess = make_session(char_id, 98000001, Some(cur_sys), Some(ship_id));
    let kw = HashMap::new();
    let res = handle(
        &ctx,
        &mut sess,
        None,
        "randomJumpMgr",
        "ActivateRandomJumpFilament",
        &[PyRep::Integer(fil_item_id)],
        &kw,
    )
    .await
    .expect("handled")
    .expect("filament ok");

    let PyRep::KeyVal(kv) = res else {
        panic!("expected KeyVal");
    };
    let new_sys = kv.get("solarSystemID").and_then(|v| v.as_i64()).expect("destination system id") as u32;
    assert_ne!(new_sys, cur_sys);
    assert_eq!(sess.solar_system_id, Some(new_sys));
    let rem_qty = ctx.db.get_item(fil_item_id).map(|i| i.quantity).unwrap_or(0);
    assert_eq!(rem_qty, 1);
}

#[tokio::test]
async fn cone_scan_filters_angles_inhibitors_cloaks_and_docks() {
    let ctx = test_ctx();
    let sys_id = 30000142;
    let char_id = 95_401;
    let caller_ship = 77_401;
    let in_cone_ship = 77_402;
    let out_cone_ship = 77_403;
    let cloaked_ship = 77_404;
    let inhibited_ship = 77_405;
    let inhibitor_id = 77_406;

    let sys_h = ctx.systems.get_or_spawn(sys_id);
    // Caller moving +X, visible +X target, behind -X target, cloaked +X target, inhibitor + hidden ship
    spawn_ship(&sys_h, caller_ship, 588, 25, 6, DVec3::ZERO, DVec3::new(200.0, 0.0, 0.0), false).await;
    spawn_ship(&sys_h, in_cone_ship, 588, 25, 6, DVec3::new(1_000_000.0, 0.0, 0.0), DVec3::ZERO, false).await;
    spawn_ship(&sys_h, out_cone_ship, 588, 25, 6, DVec3::new(-1_000_000.0, 0.0, 0.0), DVec3::ZERO, false).await;
    spawn_ship(&sys_h, cloaked_ship, 588, 25, 6, DVec3::new(1_200_000.0, 0.0, 0.0), DVec3::ZERO, true).await;
    spawn_ship(
        &sys_h,
        inhibitor_id,
        crate::services::mobile_deployables_ext::TYPE_MOBILE_SCAN_INHIBITOR,
        crate::services::mobile_deployables_ext::GROUP_MOBILE_SCAN_INHIBITOR,
        22,
        DVec3::new(5_000_000.0, 0.0, 0.0),
        DVec3::ZERO,
        false,
    )
    .await;
    spawn_ship(&sys_h, inhibited_ship, 588, 25, 6, DVec3::new(5_005_000.0, 0.0, 0.0), DVec3::ZERO, false).await;

    let now_u = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        write_deployable_state_snap(snap, |st| {
            st.deployables.insert(
                inhibitor_id,
                MobileDeployableRecord {
                    item_id: inhibitor_id,
                    type_id: crate::services::mobile_deployables_ext::TYPE_MOBILE_SCAN_INHIBITOR,
                    group_id: crate::services::mobile_deployables_ext::GROUP_MOBILE_SCAN_INHIBITOR,
                    owner_id: 9002,
                    solar_system_id: sys_id,
                    anchor_start_unix: now_u.saturating_sub(120),
                    anchor_duration_secs: 60,
                    anchor_completed: true,
                    is_unanchored: false,
                    expires_at_unix: now_u + 3600,
                    last_interaction_unix: now_u,
                    reinforced_until_unix: None,
                    last_ping_unix: None,
                    position: [5_000_000.0, 0.0, 0.0],
                    deployed_fleet_id: None,
                },
            );
        });
    });
    let balls = sys_h.list_balls().await.unwrap_or_default();
    assert_eq!(active_scan_inhibitor_positions(&ctx, sys_id, &balls).len(), 1);

    let mut sess = make_session(char_id, 98000001, Some(sys_id), Some(caller_ship));
    let bound = BoundObjectEntry {
        bound_id: 1,
        session_id: sess.session_id,
        user_id: 30,
        character_id: char_id,
        service: "scanMgr".into(),
        object_id: sys_id as i64,
        oid_str: format!("N=1:{sys_id}"),
        ref_id: 1,
        is_simulated_stub: false,
    };
    let kw = HashMap::new();

    // Pass 0.5236 radians (~30 deg)
    let res = handle(
        &ctx,
        &mut sess,
        Some(&bound),
        "scanMgr",
        "ConeScan",
        &[PyRep::Real(0.5236), PyRep::Real(14.3 * 149_597_870_700.0)],
        &kw,
    )
    .await
    .expect("handled")
    .expect("ConeScan ok");

    let PyRep::List(list) = res else {
        panic!("expected List");
    };
    let hit_ids: Vec<i64> = list
        .iter()
        .filter_map(|r| match r {
            PyRep::KeyVal(kv) => kv.get("id").and_then(PyRep::as_i64),
            _ => None,
        })
        .collect();
    assert!(hit_ids.contains(&in_cone_ship));
    assert!(hit_ids.contains(&inhibitor_id));
    assert!(!hit_ids.contains(&out_cone_ship));
    assert!(!hit_ids.contains(&cloaked_ship));
    assert!(!hit_ids.contains(&inhibited_ship));

    // Docked session cannot d-scan
    let mut docked = sess;
    docked.station_id = Some(60003760);
    let err_res = handle(
        &ctx,
        &mut docked,
        Some(&bound),
        "scanMgr",
        "ConeScan",
        &[PyRep::Real(360.0), PyRep::Real(1.0e12)],
        &kw,
    )
    .await
    .expect("handled");
    assert!(err_res.is_err());
}

#[tokio::test]
async fn fleet_beacon_jump_rejects_highsec_and_non_fleet_targets() {
    let ctx = test_ctx();
    let sys_id = 30000142;
    let boss_id = 95_501;
    let member_id = 95_502;
    let boss_ship = 77_501;
    let member_ship = 77_502;

    let sys_h = ctx.systems.get_or_spawn(sys_id);
    spawn_ship(&sys_h, boss_ship, 588, 25, 6, DVec3::new(9_000_000.0, 4_000_000.0, 0.0), DVec3::ZERO, false).await;
    spawn_ship(&sys_h, member_ship, 588, 25, 6, DVec3::ZERO, DVec3::ZERO, false).await;

    ctx.db.with_mut_snapshot(|snap| {
        put_item(snap, boss_ship, 588, boss_id, i64::from(sys_id), InventoryFlag::Hangar, 1, true);
        put_item(snap, member_ship, 588, member_id, i64::from(sys_id), InventoryFlag::Hangar, 1, true);
    });

    let mut member_sess = make_session(member_id, 98000001, Some(sys_id), Some(member_ship));
    let kw = HashMap::new();
    // rpc-lint: allow live crucible:src/eve-server/ship/BeyonceService.h CmdBeaconJumpFleet
    let non_fleet_err = handle(&ctx, &mut member_sess, None, "beyonce", "CmdBeaconJumpFleet", &[PyRep::Integer(boss_id), PyRep::Integer(boss_ship), PyRep::Integer(i64::from(sys_id))], &kw)
        .await
        .expect("handled")
        .unwrap_err();
    assert_eq!(non_fleet_err.code, "FleetNotInFleet");

    ctx.db.with_mut_snapshot(|snap| {
        snap.fleets.insert(
            7501,
            FleetRecord {
                fleet_id: 7501,
                boss_id,
                members: vec![boss_id, member_id],
                wings: vec![],
                squads: vec![],
                free_move: true,
                is_registered: false,
                ..Default::default()
            },
        );
    });
    // rpc-lint: allow live crucible:src/eve-server/ship/BeyonceService.h CmdBeaconJumpFleet
    let hs_err = handle(&ctx, &mut member_sess, None, "beyonce", "CmdBeaconJumpFleet", &[PyRep::Integer(boss_id), PyRep::Integer(boss_ship), PyRep::Integer(i64::from(sys_id))], &kw)
        .await
        .expect("handled")
        .unwrap_err();
    assert_eq!(hs_err.code, "CannotJumpToHighSecBeacon");
}

#[tokio::test]
async fn random_jump_filament_defers_set_state_until_bind_and_keeps_valid_ess_slim_items() {
    let mut ctx = test_ctx();
    let cur_sys = 30_000_142_u32;
    let char_id = 95_601_i64;
    let ship_id = 77_601_i64;
    let filament_tid = 99_621_u32;
    clone_type_with(
        &mut ctx.sde,
        58958,
        filament_tid,
        4041,
        30,
        0.1,
        0.0,
        &[(3025, 4041.0)],
    );

    let fil_item_id = ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("demo char");
        ch.character_id = char_id;
        ch.solar_system_id = cur_sys;
        ch.active_ship_id = ship_id;
        ch.station_id = None;
        ch.structure_id = None;
        snap.characters.insert(char_id, ch);
        snap.fleets.insert(
            7601,
            FleetRecord {
                fleet_id: 7601,
                boss_id: char_id,
                members: vec![char_id],
                wings: vec![],
                squads: vec![],
                free_move: true,
                is_registered: false,
                ..Default::default()
            },
        );
        put_item(snap, ship_id, 588, char_id, i64::from(cur_sys), InventoryFlag::Hangar, 1, true);
        put_item(
            snap,
            77_602,
            filament_tid,
            char_id,
            ship_id,
            InventoryFlag::Cargo,
            1,
            false,
        )
    });
    let sys_h = ctx.systems.get_or_spawn(cur_sys);
    spawn_ship(
        &sys_h,
        ship_id,
        588,
        25,
        6,
        DVec3::new(1.5e13, -2.1e13, 0.9e13),
        DVec3::ZERO,
        false,
    )
    .await;

    let mut sess = make_session(char_id, 98_000_001, Some(cur_sys), Some(ship_id));
    let kw = HashMap::new();
    let res = handle(
        &ctx,
        &mut sess,
        None,
        "randomJumpMgr",
        "ActivateRandomJumpFilament",
        &[PyRep::Integer(fil_item_id)],
        &kw,
    )
    .await
    .expect("handled")
    .expect("filament ok");

    let PyRep::KeyVal(kv) = res else {
        panic!("expected KeyVal");
    };
    let dest_sys = kv
        .get("solarSystemID")
        .and_then(|v| v.as_i64())
        .expect("destination system id") as u32;
    let dest_beyonce_id = kv
        .get("beyonceBoundID")
        .and_then(|v| v.as_i64())
        .expect("destination beyonceBoundID") as u64;
    assert_ne!(dest_sys, cur_sys);
    let dest_h = ctx.systems.get_or_spawn(dest_sys);

    // 1. Destination ballpark must NOT pre-queue `SetState` before destination scene/ballpark bind (#1779)
    let (_tick, obs_evs, _updates) = dest_h
        .drain_observer_updates(ship_id)
        .await
        .expect("drain observer updates");
    assert!(
        !obs_evs
            .iter()
            .any(|ev| matches!(ev, eve_destiny::DestinyEvent::SetState { .. })),
        "ActivateRandomJumpFilament must defer SetState until beyonce.MachoBindObject / UpdateStateRequest (#1779), got {obs_evs:?}"
    );
    assert!(
        ctx.db
            .with_snapshot(|snap| snap.item_positions.get(&ship_id).copied())
            .is_some(),
        "expected ship item_positions to be updated after filament jump"
    );

    // 2. Nullsec ESS query seeds ESS beacon + gate with valid non-Ship SlimItemMeta
    let _ = crate::services::space_destiny::handle(
        &ctx,
        &mut sess,
        None,
        "essMgr",
        "GetDataForClientSolarSystem",
        &[],
        &kw,
    )
    .await
    .expect("essMgr handled")
    .expect("essMgr ok");

    // 3. Explicit beyonce.UpdateStateRequest delivers SetState cleanly once client is ready
    let bound_entry = ctx.bound_objects.read().unwrap().get(&dest_beyonce_id).cloned();
    assert!(bound_entry.is_some(), "expected bound destination beyonce entry");
    let _ = crate::services::space_destiny::handle(
        &ctx,
        &mut sess,
        bound_entry.as_ref(),
        "beyonce",
        "UpdateStateRequest",
        &[],
        &kw,
    )
    .await
    .expect("UpdateStateRequest handled")
    .expect("UpdateStateRequest ok");
    let (_upd_tick, upd_evs, _upd_updates) = dest_h
        .drain_observer_updates(ship_id)
        .await
        .expect("drain observer updates after UpdateStateRequest");
    assert!(
        matches!(
            upd_evs.first(),
            Some(eve_destiny::DestinyEvent::SetState { observer_ball_id }) if *observer_ball_id == ship_id
        ),
        "expected SetState at index 0 after UpdateStateRequest, got {upd_evs:?}"
    );

    let dest_sys_i64 = i64::from(dest_sys);
    let visible_slims: Vec<(i64, bool, i64, i64, i64, String)> = dest_h
        .test_with_ballpark_async(move |bp| {
            let visible = bp.visible_balls_for_observer(ship_id);
            visible
                .into_iter()
                .map(|ball| {
                    let meta = eve_destiny::wire::resolve_slim_item_meta(Some(bp), ball);
                    let slim = eve_destiny::wire::slim_item_dict(ball, &meta);
                    let tid = slim.dict_get("typeID").and_then(|v| v.as_i64()).unwrap_or(0);
                    let gid = slim.dict_get("groupID").and_then(|v| v.as_i64()).unwrap_or(0);
                    let cid = slim.dict_get("categoryID").and_then(|v| v.as_i64()).unwrap_or(0);
                    (
                        ball.id,
                        matches!(ball.mode, eve_destiny::MovementMode::Rigid),
                        tid,
                        gid,
                        cid,
                        format!("{slim:?}"),
                    )
                })
                .collect()
        })
        .await;
    assert!(!visible_slims.is_empty(), "expected visible destination balls");
    for (ball_id, is_rigid, tid, gid, cid, slim_dbg) in visible_slims {
        assert!(tid > 0 && gid > 0 && cid > 0, "invalid slim item for ball {ball_id}: {slim_dbg}");
        if is_rigid {
            assert_ne!(cid, 6, "rigid ball {ball_id} ({tid}) must not be misclassified as category Ship");
        }
        if ball_id == crate::services::pve_ess_reserve_banks::ESS_BEACON_ID_BASE + dest_sys_i64 {
            assert_eq!((tid, gid, cid), (55914, 4079, 2));
        }
        if ball_id == crate::services::pve_ess_reserve_banks::ESS_GATE_ID_BASE + dest_sys_i64 {
            assert_eq!((tid, gid, cid), (17831, 366, 2));
        }
    }

    let (_st_tick, set_state_rep, _up) = dest_h.get_set_state(ship_id).await.expect("get_set_state");
    assert!(matches!(set_state_rep, PyRep::KeyVal(_)));
}

fn destiny_frame_action_names(frames: &[crate::outbound_sequencer::OutFrame]) -> Vec<String> {
    let mut names = Vec::new();
    for frame in frames {
        if let crate::outbound_sequencer::OutFrame::DoDestinyUpdate { updates, .. } = frame {
            if let PyRep::List(entries) = updates {
                for entry in entries {
                    if let PyRep::Tuple(outer) = entry {
                        if let Some(PyRep::Tuple(action)) = outer.get(1) {
                            if let Some(name) = action.first().and_then(|v| v.as_str()) {
                                names.push(name.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    names
}

#[tokio::test]
async fn activate_random_jump_filament_defers_set_state_across_pre_bind_rpcs_gh1779() {
    use crate::outbound_sequencer::{DestinyStream, OutFrame};
    use crate::router::client_wire::ClientWireSession;

    let mut ctx = test_ctx();
    let cur_sys = 30_000_142_u32;
    let char_1 = 95_701_i64;
    let char_2 = 95_702_i64;
    let ship_1 = 77_701_i64;
    let ship_2 = 77_702_i64;
    let filament_tid = 53_977_u32;
    clone_type_with(
        &mut ctx.sde,
        58958,
        filament_tid,
        4041,
        30,
        0.1,
        0.0,
        &[(3025, 4041.0), (2832, 5.0)],
    );

    let fil_item_id = ctx.db.with_mut_snapshot(|snap| {
        let tmpl = snap.characters.values().next().cloned().expect("demo char");
        for (idx, (cid, sid)) in [(char_1, ship_1), (char_2, ship_2)].into_iter().enumerate() {
            let mut ch = tmpl.clone();
            ch.character_id = cid;
            ch.user_id = 95_700_u64 + idx as u64;
            ch.name = format!("FilWirePilot{idx}");
            ch.solar_system_id = cur_sys;
            ch.active_ship_id = sid;
            ch.station_id = None;
            ch.structure_id = None;
            snap.characters.insert(cid, ch);
            snap.accounts.insert(
                format!("filwire{idx}"),
                eve_db::AccountRecord {
                    user_id: 95_700_u64 + idx as u64,
                    username: format!("filwire{idx}"),
                    password_token: String::new(),
                    role: eve_machonet::service_roles::ROLE_PLAYER_DEFAULT,
                    ..Default::default()
                },
            );
            put_item(
                snap,
                sid,
                588,
                cid,
                i64::from(cur_sys),
                InventoryFlag::Hangar,
                1,
                true,
            );
        }
        snap.fleets.insert(
            7701,
            FleetRecord {
                fleet_id: 7701,
                boss_id: char_1,
                members: vec![char_1, char_2],
                wings: vec![],
                squads: vec![],
                free_move: true,
                is_registered: false,
                ..Default::default()
            },
        );
        put_item(
            snap,
            77_703,
            filament_tid,
            char_1,
            ship_1,
            InventoryFlag::Cargo,
            1,
            false,
        )
    });

    let now_u = ctx.now_unix_secs();
    ctx.db
        .acquire_online_lock(95_700, 95_711, Some(char_1), true, now_u)
        .expect("online lock 1");
    ctx.db
        .acquire_online_lock(95_701, 95_712, Some(char_2), true, now_u)
        .expect("online lock 2");

    let cur_h = ctx.systems.get_or_spawn(cur_sys);
    spawn_ship(
        &cur_h,
        ship_1,
        588,
        25,
        6,
        DVec3::new(1.5e13, -2.1e13, 0.9e13),
        DVec3::ZERO,
        false,
    )
    .await;
    spawn_ship(
        &cur_h,
        ship_2,
        588,
        25,
        6,
        DVec3::new(1.5e13 + 500.0, -2.1e13, 0.9e13),
        DVec3::ZERO,
        false,
    )
    .await;

    let mut s1 = make_session(char_1, 98_000_001, Some(cur_sys), Some(ship_1));
    s1.session_id = 95_711;
    s1.user_id = Some(95_700);
    let mut s2 = make_session(char_2, 98_000_001, Some(cur_sys), Some(ship_2));
    s2.session_id = 95_712;
    s2.user_id = Some(95_701);

    let kw = HashMap::new();
    let mut w1 = ClientWireSession::from_session(&ctx, s1);
    let mut w2 = ClientWireSession::from_session(&ctx, s2);
    // Bring both sessions into Live ballpark streams in Jita before activating the filament.
    let init1 = w1
        .call_wire(
            "beyonce",
            None,
            "MachoBindObject",
            &[PyRep::Integer(i64::from(cur_sys)), PyRep::None],
            &kw,
        )
        .await;
    assert!(init1.rpc_result.is_ok());
    let init2 = w2
        .call_wire(
            "beyonce",
            None,
            "MachoBindObject",
            &[PyRep::Integer(i64::from(cur_sys)), PyRep::None],
            &kw,
        )
        .await;
    assert!(init2.rpc_result.is_ok());
    assert!(matches!(w1.wire_state.destiny, DestinyStream::Live { .. }));
    assert!(matches!(w2.wire_state.destiny, DestinyStream::Live { .. }));

    // 1. Activate Needlejack filament on wire: must emit SessionChangeNotification before CallRsp
    //    and zero destination SetState / AddBalls* frames while the client transitions scenes.
    let jump_out = w1
        .call_wire(
            "randomJumpMgr",
            None,
            "ActivateRandomJumpFilament",
            &[PyRep::Integer(fil_item_id)],
            &kw,
        )
        .await;
    assert!(jump_out.marshal_errors.is_empty(), "{:?}", jump_out.marshal_errors);
    let jump_kv = jump_out
        .rpc_result
        .as_ref()
        .expect("ActivateRandomJumpFilament must succeed");
    let dest_sys = jump_kv
        .dict_get("solarSystemID")
        .and_then(|v| v.as_i64())
        .expect("solarSystemID") as u32;
    assert_ne!(dest_sys, cur_sys);
    assert_eq!(w1.session.solar_system_id, Some(dest_sys));
    assert!(
        matches!(
            w1.wire_state.destiny,
            DestinyStream::Detached | DestinyStream::AwaitingSetState { .. }
        ),
        "caller wire destiny stream must not be Live before destination SetState (#1779): {:?}",
        w1.wire_state.destiny
    );
    let sess_chg_idx = jump_out
        .out_frames
        .iter()
        .position(|f| matches!(f, OutFrame::SessionChange { .. }))
        .expect("SessionChange frame missing on ActivateRandomJumpFilament");
    let rsp_idx = jump_out
        .out_frames
        .iter()
        .position(|f| matches!(f, OutFrame::CallRsp { .. }))
        .expect("CallRsp frame missing on ActivateRandomJumpFilament");
    assert!(sess_chg_idx < rsp_idx, "SessionChange must precede CallRsp");
    assert!(
        !jump_out
            .out_frames
            .iter()
            .any(|f| matches!(f, OutFrame::DoDestinyUpdate { has_set_state: true, .. })),
        "ActivateRandomJumpFilament must not emit destination SetState inline: {:?}",
        jump_out.out_frames
    );
    let jump_actions = destiny_frame_action_names(&jump_out.out_frames);
    assert!(
        !jump_actions
            .iter()
            .any(|a| matches!(a.as_str(), "SetState" | "AddBall" | "AddBalls" | "AddBalls2")),
        "ActivateRandomJumpFilament must not leak SetState/AddBalls before scene switch: {jump_actions:?}"
    );

    // 2. Step destination system ticks and issue non-ballpark pre-bind RPCs
    //    (`essMgr.GetDataForClientSolarSystem`) for both caller and fleetmate BEFORE calling
    //    `beyonce.MachoBindObject(dest_sys)` — zero SetState or AddBalls* may leak before
    //    destination ballpark init (`beyonce.MachoBindObject` / `GetFormations` / `UpdateStateRequest`).
    let dest_h = ctx.systems.get_or_spawn(dest_sys);
    dest_h.step_manual(1.0).await.expect("step dest system tick 1");
    dest_h.step_manual(1.0).await.expect("step dest system tick 2");

    let (w1_tick_frames, _) = w1.drain_pending_frames();
    let (w2_tick_frames, _) = w2.drain_pending_frames();
    assert!(
        !w1_tick_frames
            .iter()
            .chain(w2_tick_frames.iter())
            .any(|f| matches!(f, OutFrame::DoDestinyUpdate { .. })),
        "Pre-bind destination ticks must not emit DoDestinyUpdate before MachoBindObject (#1779): w1={w1_tick_frames:?} w2={w2_tick_frames:?}"
    );
    assert_eq!(w2.session.solar_system_id, Some(dest_sys));

    let ess1 = w1
        .call_wire("essMgr", None, "GetDataForClientSolarSystem", &[], &kw)
        .await;
    assert!(ess1.rpc_result.is_ok(), "essMgr failed: {:?}", ess1.rpc_result);
    let ess1_actions = destiny_frame_action_names(&ess1.out_frames);
    assert!(
        !ess1_actions
            .iter()
            .any(|a| matches!(a.as_str(), "SetState" | "AddBall" | "AddBalls" | "AddBalls2")),
        "Pre-bind essMgr query must not emit SetState/AddBalls (#1779): {ess1_actions:?}"
    );

    let ess2 = w2
        .call_wire("essMgr", None, "GetDataForClientSolarSystem", &[], &kw)
        .await;
    assert!(ess2.rpc_result.is_ok(), "fleetmate essMgr failed: {:?}", ess2.rpc_result);
    let ess2_actions = destiny_frame_action_names(&ess2.out_frames);
    assert!(
        !ess2_actions
            .iter()
            .any(|a| matches!(a.as_str(), "SetState" | "AddBall" | "AddBalls" | "AddBalls2")),
        "Fleetmate pre-bind essMgr query must not emit SetState/AddBalls (#1779): {ess2_actions:?}"
    );

    // 3. Destination `beyonce.MachoBindObject` delivers SetState cleanly once client scene is ready.
    let bind1 = w1
        .call_wire(
            "beyonce",
            None,
            "MachoBindObject",
            &[PyRep::Integer(i64::from(dest_sys)), PyRep::None],
            &kw,
        )
        .await;
    assert!(bind1.rpc_result.is_ok());
    assert!(bind1.marshal_errors.is_empty(), "{:?}", bind1.marshal_errors);
    let bind1_actions = destiny_frame_action_names(&bind1.out_frames);
    assert_eq!(
        bind1_actions.first().map(String::as_str),
        Some("SetState"),
        "Destination beyonce.MachoBindObject must emit SetState at index 0: {bind1_actions:?}"
    );
    assert!(matches!(w1.wire_state.destiny, DestinyStream::Live { .. }));

    let bind2 = w2
        .call_wire(
            "beyonce",
            None,
            "MachoBindObject",
            &[PyRep::Integer(i64::from(dest_sys)), PyRep::None],
            &kw,
        )
        .await;
    assert!(bind2.rpc_result.is_ok());
    assert!(bind2.marshal_errors.is_empty(), "{:?}", bind2.marshal_errors);
    let bind2_actions = destiny_frame_action_names(&bind2.out_frames);
    assert_eq!(
        bind2_actions.first().map(String::as_str),
        Some("SetState"),
        "Fleetmate destination beyonce.MachoBindObject must emit SetState at index 0: {bind2_actions:?}"
    );
    assert!(matches!(w2.wire_state.destiny, DestinyStream::Live { .. }));
}
