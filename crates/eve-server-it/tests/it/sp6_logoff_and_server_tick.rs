//! Integration tests for `plan:SP-6` (`Logoff, disconnect and login in space`),
//! `feat:crimewatch.pvp-logoff-timer-renewal`, `feat:lifecycle.self-destruct-server-timer`,
//! and `feat:lifecycle.abyssal-disconnect`.

#[allow(unused_imports)]
    use crate::common::*;
use eve_db::{InventoryFlag, InventoryItemRecord, WorldRepository};
use eve_destiny::{ DamageVector, MovementMode };
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use eve_server::sp6_lifecycle::{
    record_npc_aggression_timer,
    record_pvp_aggression_and_renew_logoff_timer, unix_to_filetime, with_sp6_state,
};
use eve_server::system_actor::ActiveModuleCycle;
use glam::DVec3;
use std::collections::HashMap;
use std::sync::Arc;

pub(crate) fn sp6_item(
    item_id: i64,
    type_id: u32,
    owner_id: i64,
    location_id: i64,
    flag: InventoryFlag,
    dynamic_attributes: HashMap<u16, f64>,
) -> InventoryItemRecord {
    InventoryItemRecord {
        item_id,
        type_id,
        owner_id,
        location_id,
        flag,
        quantity: 1,
        singleton: true,
        version: 1,
        dynamic_attributes,
        ..Default::default()
    }
}

pub(crate) fn persist_and_reopen_sqlite(ctx: &ServerContext, tag: &str) -> ServerContext {
    static NEXT_PERSIST_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let pid = std::process::id();
    let seq = NEXT_PERSIST_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let sqlite_path = std::env::temp_dir().join(format!("evomu_{tag}_{pid}_{seq}.sqlite"));
    let sqlite_wal = std::path::PathBuf::from(format!("{}-wal", sqlite_path.display()));
    let sqlite_shm = std::path::PathBuf::from(format!("{}-shm", sqlite_path.display()));
    let _ = std::fs::remove_file(&sqlite_path);
    let _ = std::fs::remove_file(&sqlite_wal);
    let _ = std::fs::remove_file(&sqlite_shm);

    ctx.db
        .save_to_sqlite(&sqlite_path)
        .expect("save_to_sqlite");
    let reopened = Arc::new(WorldRepository::open_sqlite(&sqlite_path).expect("reopen sqlite"));
    let _ = std::fs::remove_file(&sqlite_path);
    let _ = std::fs::remove_file(&sqlite_wal);
    let _ = std::fs::remove_file(&sqlite_shm);
    ServerContext::with_repository(reopened).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle())
}

pub(crate) async fn setup_pilot_in_space(
    ctx: &ServerContext,
    char_id: i64,
) -> (SessionState, u32, i64) {
    let mut sess = SessionState::default();
    let empty = HashMap::new();
    let (u, p) = if char_id == 90_000_001 {
        ("demo", "demo-secret")
    } else {
        ("other", "other-secret")
    };
    login_pilot(ctx, &mut sess, u, p).await;
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(char_id)],
        &empty,
        None,
    )
    .await
    .expect("SelectCharacterID");

    if sess.station_id.is_some() {
        ctx.dispatch_rpc(&mut sess, "ship", None, "Undock", &[], &empty, None)
            .await
            .expect("Undock");
    } else if let Some(sys_id) = sess.solar_system_id {
        let oid = ctx.bind_object(&sess, "beyonce", sys_id as i64).expect("bind beyonce");
        ctx.dispatch_rpc(&mut sess, "beyonce", Some(oid), "UpdateStateRequest", &[], &empty, None)
            .await
            .expect("UpdateStateRequest");
    }
    (sess.clone(), sess.solar_system_id.unwrap_or(30_000_142), sess.ship_id.expect("ship_id"))
}

#[tokio::test]
async fn test_sp6_safe_logoff_refusals_aborts_and_30s_completion() {
    // parity: plan:SP-6
    eve_testkit::attest(&["plan:SP-6"]);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    pin_clock(&ctx);
    let empty = HashMap::new();

    // 1. Login while docked -> `ship.SafeLogoff` must refuse with `SAFE_LOGOFF_DOCKED` and emit `OnSafeLogoffFailed`
    let mut sess = SessionState::default();
    login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(90_000_001)],
        &empty,
        None,
    )
    .await
    .expect("SelectCharacterID");
    let _ = sess.drain_notifications();
    let _ = ctx.drain_notifications_for_char(90_000_001);

    let docked_res = ctx
        .dispatch_rpc(&mut sess, "ship", None, "SafeLogoff", &[], &empty, None)
        .await
        .expect("SafeLogoff while docked returns failed conditions list");
    assert_eq!(
        docked_res,
        PyRep::List(vec![PyRep::String("SAFE_LOGOFF_DOCKED".into())])
    );
    let docked_notifs = sess.drain_notifications();
    assert!(
        docked_notifs.iter().any(|(name, args)| {
            name == "OnSafeLogoffFailed"
                && *args
                    == vec![PyRep::List(vec![PyRep::String(
                        "SAFE_LOGOFF_DOCKED".into(),
                    )])]
        }),
        "OnSafeLogoffFailed must be emitted with arity 1 containing failed conditions"
    );

    // 2. Undock into space
    ctx.dispatch_rpc(&mut sess, "ship", None, "Undock", &[], &empty, None)
        .await
        .expect("Undock");
    let sys_id = sess.solar_system_id.unwrap();
    let ship_id = sess.ship_id.unwrap();
    let sys_handle = ctx.systems.get_or_spawn(sys_id);

    // 3. Test refusal under Warp Scramble (`SAFE_LOGOFF_WARP_SCRAMBLED`)
    sys_handle
        .set_warp_scramble_strength(ship_id, 2)
        .await
        .expect("set_warp_scramble_strength");
    let _ = sess.drain_notifications();
    let scram_res = ctx
        .dispatch_rpc(&mut sess, "ship", None, "SafeLogoff", &[], &empty, None)
        .await
        .expect("SafeLogoff while scrambled");
    assert_eq!(
        scram_res,
        PyRep::List(vec![PyRep::String("SAFE_LOGOFF_WARP_SCRAMBLED".into())])
    );
    sys_handle
        .set_warp_scramble_strength(ship_id, 0)
        .await
        .expect("clear warp scramble");

    // 4. Test refusal under NPC timer (`SAFE_LOGOFF_NPC_TIMER`) and PvP/Weapons timer (`SAFE_LOGOFF_PVP_TIMER`, `SAFE_LOGOFF_WEAPONS_TIMER`)
    record_npc_aggression_timer(&ctx, 90_000_001, ctx.now_unix());
    let npc_res = ctx
        .dispatch_rpc(&mut sess, "ship", None, "SafeLogoff", &[], &empty, None)
        .await
        .expect("SafeLogoff under NPC timer");
    assert_eq!(
        npc_res,
        PyRep::List(vec![PyRep::String("SAFE_LOGOFF_NPC_TIMER".into())])
    );

    record_pvp_aggression_and_renew_logoff_timer(&ctx, 90_000_001, 90_000_002, ctx.now_unix());
    let pvp_res = ctx
        .dispatch_rpc(&mut sess, "ship", None, "SafeLogoff", &[], &empty, None)
        .await
        .expect("SafeLogoff under PvP + Weapons + NPC timers");
    let PyRep::List(conds) = pvp_res else {
        panic!("expected list of failed conditions");
    };
    assert!(conds.contains(&PyRep::String("SAFE_LOGOFF_WEAPONS_TIMER".into())));
    assert!(conds.contains(&PyRep::String("SAFE_LOGOFF_NPC_TIMER".into())));
    assert!(conds.contains(&PyRep::String("SAFE_LOGOFF_PVP_TIMER".into())));

    // Advance past 15m PvP timer
    ctx.advance_secs(901);

    // 4b. Test refusal under active module cycle (`SAFE_LOGOFF_ACTIVE_MODULES`) and deployed drone (`SAFE_LOGOFF_DRONES_IN_SPACE`)
    sys_handle
        .add_module_cycle(ActiveModuleCycle {
            ship_id,
            module_id: 999_888,
            module_type_id: 1_999,
            effect_name: "shieldBoosting".into(),
            repeat: 1,
            duration_s: 10.0,
            ..Default::default()
        })
        .await
        .expect("add_module_cycle");
    let mod_res = ctx
        .dispatch_rpc(&mut sess, "ship", None, "SafeLogoff", &[], &empty, None)
        .await
        .expect("SafeLogoff with active module");
    assert_eq!(
        mod_res,
        PyRep::List(vec![PyRep::String("SAFE_LOGOFF_ACTIVE_MODULES".into())])
    );
    sys_handle
        .remove_module_cycle(ship_id, 999_888)
        .await
        .expect("remove_module_cycle");

    // 5. Start valid SafeLogoff -> returns `[]` and emits `OnSafeLogoffTimerStarted` with FILETIME for `now + 30s`
    let _ = sess.drain_notifications();
    let _ = ctx.drain_notifications_for_char(90_000_001);
    let expected_ft = unix_to_filetime(ctx.now_unix() + 30);
    let ok_res = ctx
        .dispatch_rpc(&mut sess, "ship", None, "SafeLogoff", &[], &empty, None)
        .await
        .expect("SafeLogoff when clear");
    assert_eq!(ok_res, PyRep::List(vec![]));
    let started_notifs = sess.drain_notifications();
    assert!(
        started_notifs.iter().any(|(name, args)| {
            name == "OnSafeLogoffTimerStarted" && *args == vec![PyRep::Integer(expected_ft)]
        }),
        "OnSafeLogoffTimerStarted must carry Windows FILETIME of T+30s"
    );

    // 6. Abort via movement (`beyonce.CmdSetSpeedFraction`) -> emits `OnSafeLogoffAborted("SAFE_LOGOFF_ABORT_MOVING")`
    let beyonce_oid = ctx
        .bind_object(&sess, "beyonce", sys_id as i64)
        .expect("bind beyonce");
    let _ = ctx.drain_notifications_for_char(90_000_001);
    ctx.dispatch_rpc(
        &mut sess,
        "beyonce",
        Some(beyonce_oid),
        "CmdSetSpeedFraction",
        &[PyRep::Real(0.5)],
        &empty,
        None,
    )
    .await
    .expect("CmdSetSpeedFraction");
    let move_aborts = ctx.drain_notifications_for_char(90_000_001);
    assert!(
        move_aborts.iter().any(|n| {
            n.event == "OnSafeLogoffAborted"
                && n.args == vec![PyRep::String("SAFE_LOGOFF_ABORT_MOVING".into())]
        }),
        "Movement must abort active safe logoff with SAFE_LOGOFF_ABORT_MOVING"
    );

    // 7. Restart SafeLogoff and abort via explicit `ship.AbortSafeLogoff`
    ctx.dispatch_rpc(&mut sess, "ship", None, "SafeLogoff", &[], &empty, None)
        .await
        .expect("SafeLogoff restart");
    let _ = sess.drain_notifications();
    let abort_res = ctx
        .dispatch_rpc(&mut sess, "ship", None, "AbortSafeLogoff", &[], &empty, None)
        .await
        .expect("AbortSafeLogoff");
    assert_eq!(abort_res, PyRep::Bool(true));
    let abort_notifs = sess.drain_notifications();
    assert!(abort_notifs.iter().any(|(name, args)| {
        name == "OnSafeLogoffAborted"
            && *args == vec![PyRep::String("SAFE_LOGOFF_ABORT_GENERIC".into())]
    }));

    // 8. Restart SafeLogoff and advance 30s -> ship ball is removed from Ballpark, coordinates saved, `OnSafeLogoffActivated` emitted
    let _ = sys_handle
        .set_movement_mode(ship_id, MovementMode::Stop)
        .await;
    let _ = sys_handle.step_manual(30.0).await;
    let custom_pos = DVec3::new(42_000.0, -15_000.0, 88_000.0);
    let _ = sys_handle.set_ball_position(ship_id, custom_pos).await;

    let _ = ctx.drain_notifications_for_char(90_000_001);
    ctx.dispatch_rpc(&mut sess, "ship", None, "SafeLogoff", &[], &empty, None)
        .await
        .expect("SafeLogoff before 30s completion");

    // At T+29s, ship is still in space
    ctx.advance_secs(29);
    assert!(
        sys_handle
            .get_ball_snapshot(ship_id)
            .await
            .unwrap()
            .is_some(),
        "Ship ball must remain in space at T+29s"
    );

    // At T+30s, ship ball is removed and OnSafeLogoffActivated (arity 0) is emitted
    ctx.advance_secs(1);
    assert!(
        sys_handle
            .get_ball_snapshot(ship_id)
            .await
            .unwrap()
            .is_none(),
        "Ship ball must be removed from Ballpark at T+30s"
    );
    let activated_notifs = ctx.drain_notifications_for_char(90_000_001);
    assert!(
        activated_notifs
            .iter()
            .any(|n| n.event == "OnSafeLogoffActivated" && n.args.is_empty()),
        "OnSafeLogoffActivated (arity 0) must be emitted at T+30s"
    );
    let saved_pos = ctx
        .db
        .with_snapshot(|s| s.item_positions.get(&ship_id).copied())
        .expect("ship position saved on safe logoff");
    assert_eq!(saved_pos[0].round() as i64, custom_pos.x.round() as i64);
}

#[tokio::test]
async fn test_sp6_ungraceful_disconnect_emergency_warp_timers_pvp_renewal_and_reconnect_across_restart()
{
    // parity: plan:SP-6, feat:crimewatch.pvp-logoff-timer-renewal
    eve_testkit::attest(&["plan:SP-6", "feat:crimewatch.pvp-logoff-timer-renewal"]);

    let (ctx2, sys_id, ship_id, expected_shield, expected_armor, final_pos) = {
        let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
        pin_clock(&ctx);
        let empty = HashMap::new();

        let (mut sess, sys_id, ship_id) = setup_pilot_in_space(&ctx, 90_000_001).await;
        let sys_handle = ctx.systems.get_or_spawn(sys_id);

        // Unaggressed logoff (`userSvc.UserLogOffCharacter`) -> 60s removal timer + emergency warp ~1,000,000 km (`1e9 m`)
        let origin_pos = sys_handle
            .get_ball_position_sync(ship_id)
            .unwrap_or(DVec3::ZERO);
        ctx.dispatch_rpc(
            &mut sess,
            "userSvc",
            None,
            "UserLogOffCharacter",
            &[PyRep::Integer(90_000_001)],
            &empty,
            None,
        )
        .await
        .expect("UserLogOffCharacter");

        let disc_entry = with_sp6_state(&ctx.db, |st| {
            st.disconnected_ships.get(&90_000_001).cloned()
        })
        .expect("DisconnectedShipEntry recorded");
        assert_eq!(
            disc_entry.remove_at_unix,
            disc_entry.disconnected_at_unix + 60,
            "Unaggressed logoff timer must be 60s"
        );
        let warp_dest = DVec3::from_array(
            disc_entry
                .emergency_warp_dest
                .expect("Unscrambled ship must initiate emergency warp"),
        );
        let warp_dist = warp_dest.distance(origin_pos);
        assert!(
            (warp_dist - 1_000_000_000.0).abs() < 1_000.0,
            "Emergency warp destination must be ~1,000,000 km (1e9 m) away, got {warp_dist}"
        );

        // Ship ball is still in space at T+30s
        ctx.advance_secs(30);
        assert!(
            sys_handle
                .get_ball_snapshot(ship_id)
                .await
                .unwrap()
                .is_some(),
            "Disconnected ship must remain in Ballpark before timer expiry"
        );

        // NPC aggression against an already-disconnected ship must NOT renew its log-off timer
        let prev_remove_at = with_sp6_state(&ctx.db, |st| {
            st.disconnected_ships[&90_000_001].remove_at_unix
        });
        record_npc_aggression_timer(&ctx, 90_000_001, ctx.now_unix());
        let after_npc_remove_at = with_sp6_state(&ctx.db, |st| {
            st.disconnected_ships[&90_000_001].remove_at_unix
        });
        assert_eq!(
            after_npc_remove_at, prev_remove_at,
            "NPC aggression must NOT renew disconnected ship's log-off timer"
        );

        // Capsuleer (PvP) aggression against the disconnected ship MUST renew its removal timer to `now + 900s` (15m)
        let now_pvp = ctx.now_unix();
        record_pvp_aggression_and_renew_logoff_timer(&ctx, 90_000_002, 90_000_001, now_pvp);
        let renewed_remove_at = with_sp6_state(&ctx.db, |st| {
            st.disconnected_ships[&90_000_001].remove_at_unix
        });
        assert_eq!(
            renewed_remove_at,
            now_pvp + 900,
            "Capsuleer aggression must renew disconnected ship's PvP removal timer to now + 900s"
        );

        // Apply shield + armor damage to the disconnected ship while it is in space
        let _ = sys_handle
            .apply_damage(ship_id, DamageVector::new(120.0, 80.0, 0.0, 0.0))
            .await
            .expect("apply_damage to disconnected ship");
        let damaged_cs = sys_handle
            .get_combat_state(ship_id)
            .await
            .unwrap()
            .expect("combat state");
        assert!(
            damaged_cs.shield_hp < damaged_cs.max_shield_hp,
            "Disconnected ship took shield damage"
        );

        // Verify that the attacker (`90_000_002`), who now has an active 15m PvP timer, is blocked from
        // activating Abyssal, Noise/Signal Random Jump, and Proving Grounds filaments
        let (mut att_sess, _, _) = setup_pilot_in_space(&ctx, 90_000_002).await;
        for (svc, method, args) in [
            ("abyssalMgr", "AbyssalEntranceDeployment", vec![PyRep::Integer(47_765)]),
            ("randomJumpMgr", "ActivateRandomJumpFilament", vec![PyRep::Integer(1)]),
            ("pvpFilamentMgr", "JoinPVPQueue", vec![PyRep::Integer(1), PyRep::Integer(56_303)]),
        ] {
            let err = ctx
                .dispatch_rpc(&mut att_sess, svc, None, method, &args, &empty, None)
                .await
                .expect_err("Filament must be blocked by active PvP timer");
            assert_eq!(err.code, "PvpTimerActive");
        }

        // At T+899s after PvP aggression, victim's ship is still in space
        ctx.advance_secs(899);
        assert!(sys_handle.get_ball_snapshot(ship_id).await.unwrap().is_some());

        // At T+900s, victim's ship is removed from the Ballpark while preserving character in-space state
        ctx.advance_secs(1);
        assert!(sys_handle.get_ball_snapshot(ship_id).await.unwrap().is_none());
        let saved_pos = ctx.db.with_snapshot(|snap| {
            let ch = &snap.characters[&90_000_001];
            assert_eq!(ch.solar_system_id, sys_id);
            assert!(ch.station_id.is_none() && ch.structure_id.is_none());
            snap.item_positions[&ship_id]
        });
        assert!(DVec3::from_array(saved_pos).distance(warp_dest) < 1.0);
        assert!(DVec3::from_array(saved_pos).distance(origin_pos) > 999_000_000.0);

        let ctx2 = persist_and_reopen_sqlite(&ctx, "sp6_disconnect");
        (ctx2, sys_id, ship_id, damaged_cs.shield_hp, damaged_cs.armor_hp, saved_pos)
    };

    // Reopen SQLite in a fresh ServerContext and log pilot back in
    pin_clock(&ctx2);
    let empty = HashMap::new();
    let mut sess2 = SessionState::default();
    login_pilot(&ctx2, &mut sess2, "demo", "demo-secret").await;
    ctx2.dispatch_rpc(&mut sess2, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(90_000_001)], &empty, None)
        .await
        .expect("SelectCharacterID on reconnect");
    assert_eq!(sess2.solar_system_id, Some(sys_id));
    assert_eq!(sess2.ship_id, Some(ship_id));
    assert_eq!(sess2.station_id, None);

    let beyonce_oid2 = ctx2.bind_object(&sess2, "beyonce", sys_id as i64).expect("bind beyonce");
    ctx2.dispatch_rpc(&mut sess2, "beyonce", Some(beyonce_oid2), "UpdateStateRequest", &[], &empty, None)
        .await
        .expect("UpdateStateRequest on reconnect");

    let sys_handle2 = ctx2.systems.get_or_spawn(sys_id);
    let (_tick2, reconnect_evs, _pyrep2) = sys_handle2
        .drain_observer_updates(ship_id)
        .await
        .expect("drain observer updates on reconnect");
    assert!(
        reconnect_evs.iter().any(|e| matches!(
            e,
            eve_destiny::DestinyEvent::SetState { observer_ball_id } if *observer_ball_id == ship_id
        )),
        "In-space reconnect must emit SetState even when ship is in return-warp: got {reconnect_evs:?}"
    );
    let all_balls = sys_handle2.list_balls().await.unwrap();
    let matching_ship_balls: Vec<_> = all_balls.iter().filter(|b| b.id == ship_id).collect();
    assert_eq!(matching_ship_balls.len(), 1);
    assert!(matching_ship_balls[0].position.distance(DVec3::from_array(final_pos)) < 1.0);
    let reconnected_cs = sys_handle2.get_combat_state(ship_id).await.unwrap().expect("reconnected combat state");
    assert_eq!(reconnected_cs.shield_hp.round() as i64, expected_shield.round() as i64);
    assert_eq!(reconnected_cs.armor_hp.round() as i64, expected_armor.round() as i64);
}

#[tokio::test]
async fn test_sp7_self_destruct_server_timer_detonates_without_second_client_call() {
    // parity: feat:lifecycle.self-destruct-server-timer
    eve_testkit::attest(&["feat:lifecycle.self-destruct-server-timer"]);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    pin_clock(&ctx);
    let empty = HashMap::new();

    let (mut sess, sys_id, ship_id) = setup_pilot_in_space(&ctx, 90_000_001).await;
    let sys_handle = ctx.systems.get_or_spawn(sys_id);

    // Launch a drone in space before starting self-destruct
    let drone_id = 991_500_001_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.get_mut(&ship_id).unwrap().type_id = 626; // Vexor (drone bandwidth)
        snap.items.insert(
            drone_id,
            sp6_item(drone_id, 2_454, 90_000_001, ship_id, InventoryFlag::DroneBay, HashMap::new()),
        );
    });
    ctx.invalidate_ship_fitting(ship_id);
    ctx.dispatch_rpc(&mut sess, "ship", None, "LaunchDrones", &[PyRep::List(vec![PyRep::Integer(drone_id)])], &empty, None)
        .await
        .expect("LaunchDrones before self-destruct");

    // Start 120s self-destruct via a single `ship.SelfDestruct([ship_id])` call
    let start_res = ctx
        .dispatch_rpc(&mut sess, "ship", None, "SelfDestruct", &[PyRep::Integer(ship_id)], &empty, None)
        .await
        .expect("SelfDestruct start");
    let PyRep::KeyVal(start_kv) = start_res else {
        panic!("expected KeyVal from SelfDestruct, got {start_res:?}");
    };
    assert_eq!(start_kv.get("countdownStarted"), Some(&PyRep::Bool(true)));
    assert_eq!(start_kv.get("remainingSeconds"), Some(&PyRep::Integer(120)));

    // At T+119s, ship has not detonated yet
    ctx.advance_secs(119);
    assert_eq!(ctx.db.with_snapshot(|s| s.items.contains_key(&ship_id)), true);

    // At T+120s, server timer detonates the ship automatically without any second client `SelfDestruct` call
    let _ = ctx.drain_notifications_for_char(90_000_001);
    ctx.advance_secs(1);
    let cap_id = ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items.contains_key(&ship_id), false);
        let ch = &snap.characters[&90_000_001];
        assert_eq!(snap.items[&ch.active_ship_id].type_id, 670);
        assert!(snap.killmails.values().any(|km| km.victim_character_id == 90_000_001));
        ch.active_ship_id
    });
    assert!(sys_handle.get_ball_snapshot(ship_id).await.unwrap().is_none());
    let is_abandoned = eve_server::services::drone_test_helpers::find_active_drone_by_item(&ctx, drone_id)
        .map(|d| d.is_abandoned);
    assert_eq!(is_abandoned, Some(true), "Drone in space must be abandoned when ship self-destructs on server timer");
    let death_notifs = ctx.drain_notifications_for_char(90_000_001);
    assert!(
        death_notifs.iter().any(|n| n.event == "OnSessionChanged"),
        "OnSessionChanged must be emitted when server self-destruct timer destroys ship"
    );
    let _ = ctx.dispatch_rpc(&mut sess, "dogmaIM", None, "GetAllInfo", &[], &empty, None).await;
    assert_eq!(sess.ship_id, Some(cap_id), "Connected session ship_id must reconcile to capsule after server-timer death");
}

fn decode_set_state_ball_it(pyrep: &PyRep, ship_id: i64) -> eve_destiny::wire::DecodedBall {
    let PyRep::List(entries) = pyrep else {
        panic!("expected DoDestinyUpdate PyRep::List, got {pyrep:?}");
    };
    for entry in entries {
        let PyRep::Tuple(stamped) = entry else {
            continue;
        };
        let Some(PyRep::Tuple(action)) = stamped.get(1) else {
            continue;
        };
        if action.first() != Some(&PyRep::String("SetState".into())) {
            continue;
        }
        let Some(PyRep::Tuple(args)) = action.get(1) else {
            panic!("expected SetState args tuple");
        };
        let Some(PyRep::KeyVal(kv)) = args.first() else {
            panic!("expected SetState KeyVal");
        };
        let Some((_, PyRep::Bytes(state_bytes))) = kv.iter().find(|(k, _)| *k == "state") else {
            panic!("expected SetState state bytes");
        };
        let (_, _, decoded) =
            eve_destiny::wire::decode_add_balls(state_bytes).expect("decode SetState bytes");
        return decoded
            .into_iter()
            .find(|b| b.id == ship_id)
            .expect("ship ball present in SetState bytes");
    }
    panic!("SetState action missing from DoDestinyUpdate: {pyrep:?}");
}

/// Steps `sys_handle` until `ship_id` exits warp into `MovementMode::Stop` and verifies CCP
/// subwarp coast clamping, monotonic decay below `0.5 m/s`, and negligible post-coast drift.
async fn assert_warp_lands_with_ccp_coast(
    sys_handle: &eve_server::system_actor::SystemHandle,
    ship_id: i64,
    label: &str,
) {
    let mut exit_speed = None;
    for _ in 0..240 {
        let _ = sys_handle.step_manual(1.0).await;
        let (_, b) = sys_handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
        if matches!(b.mode, MovementMode::Stop) {
            let speed = b.velocity.length();
            assert!(
                speed <= b.max_velocity + 1e-6,
                "{label}: warp exit coast speed {speed} exceeds max_velocity {}",
                b.max_velocity
            );
            assert_eq!(b.speed_fraction, 0.0, "{label}: warp exit speed_fraction");
            exit_speed = Some(speed);
            break;
        }
    }
    let mut prev_speed = exit_speed.unwrap_or_else(|| panic!("{label}: warp must land cleanly"));
    for _ in 0..120 {
        let _ = sys_handle.step_manual(1.0).await;
        let (_, b) = sys_handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
        let speed = b.velocity.length();
        if prev_speed > 1e-6 {
            assert!(
                speed < prev_speed,
                "{label}: post-warp velocity must decay monotonically (prev={prev_speed}, cur={speed})"
            );
        }
        prev_speed = speed;
        if prev_speed < 0.05 {
            break;
        }
    }
    assert!(
        prev_speed < 0.5,
        "{label}: post-warp coast must decay below 0.5 m/s, got {prev_speed}"
    );
    let (_, settled_ball) = sys_handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    for _ in 0..10 {
        let _ = sys_handle.step_manual(1.0).await;
    }
    let (_, post_drift_ball) = sys_handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert!(
        post_drift_ball.position.distance(settled_ball.position) < 0.5,
        "{label}: negligible residual drift after warp coast settles, moved {} m",
        post_drift_ball.position.distance(settled_ball.position)
    );
}

#[tokio::test]
async fn test_sp6_bonused_venture_hp_and_mid_warp_restart_recovery_across_sqlite_reopen() {
    let char_id = 90_000_001_i64;
    let empty = HashMap::new();

    let (ctx2, sys_id, ship_id, warp_dest) = {
        let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
        pin_clock(&ctx);

        ctx.db.with_mut_snapshot(|snap| {
            let ch = snap.characters.get_mut(&char_id).unwrap();
            ch.clone_grade = 2; // Omega so level 5 HP skills are uncapped
            let sid = ch.active_ship_id;
            snap.items.get_mut(&sid).unwrap().type_id = 32_880; // Venture: base 225 / 175 / 200
            snap.items.retain(|_, it| {
                it.location_id != sid || !matches!(it.flag as u16, 11..=34 | 92..=94 | 125..=129)
            });
            for (skill_id, level) in [
                (3419_u32, 5_u8),  // Shield Management -> +25% (281.25)
                (3394_u32, 5_u8),  // Hull Upgrades -> +25% (218.75)
                (3392_u32, 5_u8),  // Mechanics -> +25% (250.0)
                (32918_u32, 1_u8), // Mining Frigate
            ] {
                snap.skills.entry(char_id).or_default().insert(
                    skill_id,
                    eve_db::TrainedSkillRecord {
                        type_id: skill_id,
                        level,
                        skill_points: 256_000.0,
                    },
                );
            }
        });

        let (mut sess, sys_id, ship_id) = setup_pilot_in_space(&ctx, char_id).await;
        let sys_handle = ctx.systems.get_or_spawn(sys_id);

        let initial_cs = sys_handle
            .get_combat_state(ship_id)
            .await
            .unwrap()
            .expect("initial Venture combat state");
        assert!((initial_cs.max_shield_hp - 281.25).abs() < 1e-6);
        assert!((initial_cs.shield_hp - 281.25).abs() < 1e-6);
        assert!((initial_cs.max_armor_hp - 218.75).abs() < 1e-6);
        assert!((initial_cs.armor_hp - 218.75).abs() < 1e-6);
        assert!((initial_cs.max_structure_hp - 250.0).abs() < 1e-6);
        assert!((initial_cs.structure_hp - 250.0).abs() < 1e-6);

        let origin_pos = sys_handle.get_ball_position_sync(ship_id).unwrap();
        let target_cel = ctx
            .sde
            .celestials_in_system(sys_id)
            .into_iter()
            .filter(|c| c.position.distance(origin_pos) > 5.0 * eve_destiny::AU_METERS)
            .min_by_key(|c| c.position.distance(origin_pos) as i64)
            .expect("system must have a celestial > 5 AU away");

        let beyonce_oid = ctx.bind_object(&sess, "beyonce", sys_id as i64).unwrap();
        ctx.dispatch_rpc(
            &mut sess,
            "beyonce",
            Some(beyonce_oid),
            "CmdWarpToStuff",
            &[
                PyRep::String("item".into()),
                PyRep::Integer(target_cel.celestial_id),
            ],
            &empty,
            None,
        )
        .await
        .expect("CmdWarpToStuff");

        let mut entered_cruising = false;
        let mut warp_dest = origin_pos;
        for _ in 0..60 {
            let _ = sys_handle.step_manual(1.0).await;
            let (_, b) = sys_handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
            if let MovementMode::Warp {
                phase: eve_destiny::WarpPhase::Cruising,
                destination,
                ..
            } = b.mode
            {
                entered_cruising = true;
                warp_dest = destination;
                break;
            }
        }
        assert!(entered_cruising, "Venture must enter WarpPhase::Cruising");
        assert!(sys_handle.committed_warp_destination_sync(ship_id).is_some());

        ctx.dispatch_rpc(
            &mut sess,
            "userSvc",
            None,
            "UserLogOffCharacter",
            &[PyRep::Integer(char_id)],
            &empty,
            None,
        )
        .await
        .expect("UserLogOffCharacter mid-warp");

        let disc = with_sp6_state(&ctx.db, |st| st.disconnected_ships.get(&char_id).cloned())
            .expect("DisconnectedShipEntry persisted mid-warp");
        assert!(disc.pre_warp_position.is_none());
        assert!(disc.emergency_warp_dest.is_some());
        assert!(DVec3::from_array(disc.last_velocity).length() > eve_destiny::AU_METERS);

        let ctx2 = persist_and_reopen_sqlite(&ctx, "sp6_bonused_mid_warp");
        (ctx2, sys_id, ship_id, warp_dest)
    };

    pin_clock(&ctx2);
    // Pre-spawn system actor so `populate_persisted_space_objects` materializes persisted
    // disconnected ships before client reconnect (`#1453` + `#1454`).
    let sys_handle2 = ctx2.systems.get_or_spawn(sys_id);

    let pre_cs = sys_handle2
        .get_combat_state(ship_id)
        .await
        .unwrap()
        .expect("restored Venture combat state before login");
    assert!(
        (pre_cs.max_shield_hp - 281.25).abs() < 1e-6,
        "restarted Venture must keep bonused 281.25 shield max, got {}",
        pre_cs.max_shield_hp
    );
    assert!(
        (pre_cs.shield_hp - 281.25).abs() < 1e-6,
        "restarted Venture must not clamp bonused shield HP down to 225.0 (#1453), got {}",
        pre_cs.shield_hp
    );
    assert!((pre_cs.max_armor_hp - 218.75).abs() < 1e-6);
    assert!((pre_cs.armor_hp - 218.75).abs() < 1e-6);
    assert!((pre_cs.max_structure_hp - 250.0).abs() < 1e-6);
    assert!((pre_cs.structure_hp - 250.0).abs() < 1e-6);
    assert!(!pre_cs.is_emergency_warping);

    let (_, pre_ball) = sys_handle2.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert!(
        matches!(
            pre_ball.mode,
            MovementMode::Warp {
                phase: eve_destiny::WarpPhase::Cruising,
                destination,
                ..
            } if destination.distance(warp_dest) < 1.0
        ),
        "restart mid-warp must reconstruct Cruising phase rather than Aligning (#1454): {:?}",
        pre_ball.mode
    );
    assert!(pre_ball.velocity.length() > eve_destiny::AU_METERS);
    assert!((pre_ball.speed_fraction - 1.0).abs() < 1e-6);
    assert!(sys_handle2.committed_warp_destination_sync(ship_id).is_some());

    // Log pilot back in and verify client reconnect preserves active mid-warp and finishes cleanly.
    let mut sess2 = SessionState::default();
    login_pilot(&ctx2, &mut sess2, "demo", "demo-secret").await;
    ctx2.dispatch_rpc(
        &mut sess2,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(char_id)],
        &empty,
        None,
    )
    .await
    .expect("SelectCharacterID after mid-warp restart");
    assert_eq!(sess2.ship_id, Some(ship_id));
    assert!(sys_handle2.is_active_warp(ship_id));

    let beyonce_oid2 = ctx2.bind_object(&sess2, "beyonce", sys_id as i64).unwrap();
    let _ = ctx2.drain_notifications_for_char(char_id);
    ctx2.dispatch_rpc(
        &mut sess2,
        "beyonce",
        Some(beyonce_oid2),
        "UpdateStateRequest",
        &[],
        &empty,
        None,
    )
    .await
    .expect("UpdateStateRequest on reconnect");

    assert_warp_lands_with_ccp_coast(&sys_handle2, ship_id, "resumed mid-warp").await;
    assert!(sys_handle2.is_pending_warp_finished(ship_id));

    ctx2.dispatch_rpc(
        &mut sess2,
        "beyonce",
        Some(beyonce_oid2),
        "UpdateStateRequest",
        &[],
        &empty,
        None,
    )
    .await
    .expect("UpdateStateRequest after landing");
    let fin_notes = ctx2.drain_notifications_for_char(char_id);
    assert!(
        fin_notes.iter().any(|n| n.event == "OnWarpFinished"),
        "resumed mid-warp landing must emit OnWarpFinished (#1454)"
    );
    let final_cs = sys_handle2.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!((final_cs.shield_hp - 281.25).abs() < 1e-6);
    assert!((final_cs.armor_hp - 218.75).abs() < 1e-6);
    assert!((final_cs.structure_hp - 250.0).abs() < 1e-6);
}

#[tokio::test]
async fn test_sp6_emergency_warp_cruising_redirect_on_warp_finished_and_cold_solo_mid_warp_reopen() {
    let char_id = 90_000_002_i64;
    let empty = HashMap::new();

    // Part 1: Outbound emergency warp in WarpPhase::Cruising redirects cleanly to return warp,
    // puts return warp in SetState (#1458), lands with CCP subwarp coast, and emits OnWarpFinished (#1454).
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    pin_clock(&ctx);
    let (mut sess, sys_id, ship_id) = setup_pilot_in_space(&ctx, char_id).await;
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let orig_pos = sys_handle.get_ball_position_sync(ship_id).unwrap();

    ctx.dispatch_rpc(
        &mut sess,
        "userSvc",
        None,
        "UserLogOffCharacter",
        &[PyRep::Integer(char_id)],
        &empty,
        None,
    )
    .await
    .expect("UserLogOffCharacter emergency warp");

    let mut emg_left_aligning = false;
    for _ in 0..40 {
        let _ = sys_handle.step_manual(1.0).await;
        let (_, b) = sys_handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
        if matches!(
            b.mode,
            MovementMode::Warp { phase, .. } if phase != eve_destiny::WarpPhase::Aligning
        ) && b.position.distance(orig_pos) > 10_000.0
        {
            emg_left_aligning = true;
            break;
        }
    }
    assert!(
        emg_left_aligning,
        "outbound emergency warp must advance past Aligning phase"
    );

    ctx.dispatch_rpc(&mut sess, "authentication", None, "Logout", &[], &empty, None)
        .await
        .expect("Logout to release online lock after UserLogOffCharacter");

    let mut sess_re = SessionState::default();
    login_pilot(&ctx, &mut sess_re, "other", "other-secret").await;
    ctx.dispatch_rpc(
        &mut sess_re,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(char_id)],
        &empty,
        None,
    )
    .await
    .expect("SelectCharacterID reconnect mid-emergency-warp");

    let (_, obs_evs, pyrep) = sys_handle.drain_observer_updates(ship_id).await.unwrap();
    assert_eq!(
        obs_evs.first(),
        Some(&eve_destiny::DestinyEvent::SetState {
            observer_ball_id: ship_id
        }),
        "reconnect must queue SetState at index 0 after setting return warp (#1458), got {obs_evs:?}"
    );
    assert!(
        !obs_evs
            .iter()
            .any(|e| matches!(e, eve_destiny::DestinyEvent::Stop { .. })),
        "reconnect must not emit stale Stop before SetState (#1458), got {obs_evs:?}"
    );
    let set_state_ball = decode_set_state_ball_it(&pyrep, ship_id);
    assert_eq!(set_state_ball.mode, eve_destiny::wire::DST_BALL_WARP);
    assert!(set_state_ball
        .warp_destination
        .is_some_and(|d| d.distance(orig_pos) < 1.0));
    assert!(sys_handle.is_return_warp(ship_id));

    let beyonce_oid = ctx.bind_object(&sess_re, "beyonce", sys_id as i64).unwrap();
    let _ = ctx.drain_notifications_for_char(char_id);
    assert_warp_lands_with_ccp_coast(&sys_handle, ship_id, "reconnect return warp").await;
    ctx.dispatch_rpc(
        &mut sess_re,
        "beyonce",
        Some(beyonce_oid),
        "UpdateStateRequest",
        &[],
        &empty,
        None,
    )
    .await
    .expect("UpdateStateRequest after return warp landing");
    let return_notes = ctx.drain_notifications_for_char(char_id);
    assert!(
        return_notes.iter().any(|n| n.event == "OnWarpFinished"),
        "reconnect return-warp landing must emit OnWarpFinished (#1454)"
    );

    // Part 2: Cold SQLite reopen where the solo mid-client-warp pilot logs in BEFORE
    // `get_or_spawn(sys_id)` has materialized `populate_persisted_space_objects`.
    let target_cel = ctx
        .sde
        .celestials_in_system(sys_id)
        .into_iter()
        .filter(|c| c.position.distance(orig_pos) > 5.0 * eve_destiny::AU_METERS)
        .min_by_key(|c| c.position.distance(orig_pos) as i64)
        .expect("system must have celestial > 5 AU");
    ctx.dispatch_rpc(
        &mut sess_re,
        "beyonce",
        Some(beyonce_oid),
        "CmdWarpToStuff",
        &[
            PyRep::String("item".into()),
            PyRep::Integer(target_cel.celestial_id),
        ],
        &empty,
        None,
    )
    .await
    .expect("CmdWarpToStuff for cold reopen");
    let mut warp_cruising = false;
    for _ in 0..60 {
        let _ = sys_handle.step_manual(1.0).await;
        let (_, b) = sys_handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
        if matches!(
            b.mode,
            MovementMode::Warp {
                phase: eve_destiny::WarpPhase::Cruising,
                ..
            }
        ) {
            warp_cruising = true;
            break;
        }
    }
    assert!(warp_cruising);
    ctx.dispatch_rpc(
        &mut sess_re,
        "userSvc",
        None,
        "UserLogOffCharacter",
        &[PyRep::Integer(char_id)],
        &empty,
        None,
    )
    .await
    .expect("UserLogOffCharacter before cold SQLite reopen");
    ctx.dispatch_rpc(&mut sess_re, "authentication", None, "Logout", &[], &empty, None)
        .await
        .expect("Logout before cold SQLite reopen");

    let ctx_cold = persist_and_reopen_sqlite(&ctx, "sp6_cold_solo_mid_warp");
    pin_clock(&ctx_cold);
    let mut sess_cold = SessionState::default();
    login_pilot(&ctx_cold, &mut sess_cold, "other", "other-secret").await;
    ctx_cold
        .dispatch_rpc(
            &mut sess_cold,
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            &[PyRep::Integer(char_id)],
            &empty,
            None,
        )
        .await
        .expect("SelectCharacterID cold solo reconnect");

    let sys_cold = ctx_cold.systems.get_or_spawn(sys_id);
    let (_, cold_ball) = sys_cold.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert!(
        matches!(
            cold_ball.mode,
            MovementMode::Warp {
                phase: eve_destiny::WarpPhase::Cruising,
                ..
            }
        ),
        "cold solo reconnect mid-warp must resume Cruising warp (#1454): {:?}",
        cold_ball.mode
    );
    assert!(sys_cold.is_active_warp(ship_id));
    let beyonce_cold = ctx_cold.bind_object(&sess_cold, "beyonce", sys_id as i64).unwrap();
    let _ = ctx_cold.drain_notifications_for_char(char_id);
    assert_warp_lands_with_ccp_coast(&sys_cold, ship_id, "cold-reopened mid-warp").await;
    ctx_cold
        .dispatch_rpc(
            &mut sess_cold,
            "beyonce",
            Some(beyonce_cold),
            "UpdateStateRequest",
            &[],
            &empty,
            None,
        )
        .await
        .expect("UpdateStateRequest after cold landing");
    assert!(
        ctx_cold
            .drain_notifications_for_char(char_id)
            .iter()
            .any(|n| n.event == "OnWarpFinished"),
        "cold solo reconnect warp landing must emit OnWarpFinished (#1454)"
    );
}

#[tokio::test]
async fn test_sp6_system_actor_stop_and_restart_mid_warp_preserves_single_record_and_emits_warp_finished_once() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    pin_clock(&ctx);
    let char_id = 90_000_001_i64;
    let empty = HashMap::new();

    let (mut sess, sys_id, ship_id) = setup_pilot_in_space(&ctx, char_id).await;
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let origin_pos = sys_handle.get_ball_position_sync(ship_id).unwrap();
    let target_cel = ctx
        .sde
        .celestials_in_system(sys_id)
        .into_iter()
        .filter(|c| c.position.distance(origin_pos) > 5.0 * eve_destiny::AU_METERS)
        .min_by_key(|c| c.position.distance(origin_pos) as i64)
        .expect("system must have a celestial > 5 AU away");

    let beyonce_oid = ctx.bind_object(&sess, "beyonce", sys_id as i64).unwrap();
    ctx.dispatch_rpc(
        &mut sess,
        "beyonce",
        Some(beyonce_oid),
        "CmdWarpToStuff",
        &[
            PyRep::String("item".into()),
            PyRep::Integer(target_cel.celestial_id),
        ],
        &empty,
        None,
    )
    .await
    .expect("CmdWarpToStuff");

    let mut entered_cruising = false;
    let mut warp_dest = origin_pos;
    for _ in 0..60 {
        let _ = sys_handle.step_manual(1.0).await;
        let (_, b) = sys_handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
        if let MovementMode::Warp {
            phase: eve_destiny::WarpPhase::Cruising,
            destination,
            ..
        } = b.mode
        {
            entered_cruising = true;
            warp_dest = destination;
            break;
        }
    }
    assert!(entered_cruising, "ship must enter WarpPhase::Cruising");
    assert_eq!(sys_handle.view().active_warps.len(), 1);
    assert_eq!(sys_handle.active_warp_char(ship_id), Some(char_id));

    ctx.dispatch_rpc(
        &mut sess,
        "userSvc",
        None,
        "UserLogOffCharacter",
        &[PyRep::Integer(char_id)],
        &empty,
        None,
    )
    .await
    .expect("UserLogOffCharacter mid-warp");
    ctx.dispatch_rpc(&mut sess, "authentication", None, "Logout", &[], &empty, None)
        .await
        .expect("Logout after UserLogOffCharacter");

    drop(sys_handle);
    assert!(
        ctx.systems.stop_system(sys_id).await,
        "stop_system must stop the active system actor mid-warp"
    );
    assert!(!ctx.systems.is_system_loaded(sys_id));

    let restarted_handle = ctx.systems.get_or_spawn(sys_id);
    let restarted_view = restarted_handle.view();
    assert_eq!(
        restarted_view.active_warps.len(),
        1,
        "restarted system actor must retain exactly one active_warps record"
    );
    assert_eq!(restarted_view.active_warp_char(ship_id), Some(char_id));
    assert_eq!(
        restarted_view.warp_provenance(ship_id),
        Some(eve_server::system_actor::WarpProvenance::PlayerOrFleetWarp)
    );
    assert!(!restarted_view.is_pending_warp_finished(ship_id));
    let (_, restarted_ball) = restarted_handle
        .get_ball_snapshot(ship_id)
        .await
        .unwrap()
        .expect("mid-warp ship reconstructed on system actor restart");
    assert!(matches!(
        restarted_ball.mode,
        MovementMode::Warp { destination, .. } if destination.distance(warp_dest) < 1.0
    ));

    let mut sess_re = SessionState::default();
    login_pilot(&ctx, &mut sess_re, "demo", "demo-secret").await;
    ctx.dispatch_rpc(
        &mut sess_re,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(char_id)],
        &empty,
        None,
    )
    .await
    .expect("SelectCharacterID after system actor restart mid-warp");
    assert_eq!(sess_re.ship_id, Some(ship_id));
    assert_eq!(restarted_handle.view().active_warps.len(), 1);
    assert_eq!(restarted_handle.active_warp_char(ship_id), Some(char_id));

    let beyonce_re = ctx.bind_object(&sess_re, "beyonce", sys_id as i64).unwrap();
    let _ = ctx.drain_notifications_for_char(char_id);
    ctx.dispatch_rpc(
        &mut sess_re,
        "beyonce",
        Some(beyonce_re),
        "UpdateStateRequest",
        &[],
        &empty,
        None,
    )
    .await
    .expect("UpdateStateRequest while still mid-warp after actor restart");
    assert_eq!(
        ctx.drain_notifications_for_char(char_id)
            .iter()
            .filter(|n| n.event == "OnWarpFinished")
            .count(),
        0,
        "OnWarpFinished must not fire before landing"
    );

    assert_warp_lands_with_ccp_coast(&restarted_handle, ship_id, "actor stop/restart mid-warp").await;
    assert!(restarted_handle.view().active_warps.is_empty());
    assert_eq!(restarted_handle.warp_provenance(ship_id), None);
    assert!(restarted_handle.is_pending_warp_finished(ship_id));

    ctx.dispatch_rpc(
        &mut sess_re,
        "beyonce",
        Some(beyonce_re),
        "UpdateStateRequest",
        &[],
        &empty,
        None,
    )
    .await
    .expect("UpdateStateRequest on landing after actor restart");
    let landed_notes = ctx.drain_notifications_for_char(char_id);
    assert_eq!(
        landed_notes
            .iter()
            .filter(|n| n.event == "OnWarpFinished")
            .count(),
        1,
        "OnWarpFinished must be sent exactly once after actor stop/restart mid-warp"
    );
    assert!(!restarted_handle.is_pending_warp_finished(ship_id));

    ctx.dispatch_rpc(
        &mut sess_re,
        "beyonce",
        Some(beyonce_re),
        "UpdateStateRequest",
        &[],
        &empty,
        None,
    )
    .await
    .expect("follow-up UpdateStateRequest after OnWarpFinished delivery");
    assert_eq!(
        ctx.drain_notifications_for_char(char_id)
            .iter()
            .filter(|n| n.event == "OnWarpFinished")
            .count(),
        0,
        "follow-up UpdateStateRequest must not re-send OnWarpFinished"
    );
}



pub(crate) mod abyssal_disconnect_collapse_and_salvage_lifecycle {
    #[allow(unused_imports)]
    use super::*;

// Continuation of `sp6_logoff_and_server_tick` (`feat:lifecycle.abyssal-disconnect` & R2 Track 3 lifecycle).

#[allow(unused_imports)]
    use crate::common::*;
use crate::sp6_logoff_and_server_tick::{setup_pilot_in_space, sp6_item};
use eve_db::{InventoryFlag, InventoryItemRecord};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use eve_server::sp6_lifecycle::handle_character_logoff_or_disconnect;
use glam::DVec3;
use std::collections::HashMap;

#[tokio::test]
async fn test_sp7_abyssal_disconnect_20m_collapse_destroys_ship_and_pod() {
    // parity: feat:lifecycle.abyssal-disconnect
    eve_testkit::attest(&["feat:lifecycle.abyssal-disconnect"]);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    pin_clock(&ctx);
    let empty = HashMap::new();

    let (mut sess, origin_sys, ship_id) = setup_pilot_in_space(&ctx, 90_000_001).await;
    let _ = ctx
        .systems
        .get_or_spawn(origin_sys)
        .set_ball_position(ship_id, DVec3::new(50_000.0, 0.0, 0.0))
        .await;

    // Give pilot two Abyssal filament stacks (`47765` = T1 Calm Electrical Filament, qty 3 for Frigate) and an active implant
    let filament_1 = 992_000_001_i64;
    let filament_2 = 992_000_002_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.fleets.insert(
            99_730,
            eve_db::FleetRecord {
                fleet_id: 99_730,
                boss_id: 90_000_001,
                members: vec![90_000_001],
                ..Default::default()
            },
        );
        snap.active_implants.entry(90_000_001).or_default().push(9_899);
        let mut f1 = sp6_item(filament_1, 56_131, 90_000_001, ship_id, InventoryFlag::Cargo, HashMap::new());
        f1.quantity = 3;
        f1.singleton = false;
        let mut f2 = sp6_item(filament_2, 56_131, 90_000_001, ship_id, InventoryFlag::Cargo, HashMap::new());
        f2.quantity = 3;
        f2.singleton = false;
        snap.items.insert(filament_1, f1);
        snap.items.insert(filament_2, f2);
    });

    // 1. Enter Abyssal pocket via `abyssalMgr.AbyssalEntranceGateActivation`, disconnect for 600s (< 20m),
    //    reconnect in the pocket, and exit cleanly via `abyssalMgr.AbyssalEndGateActivation`
    ctx.dispatch_rpc(
        &mut sess,
        "abyssalMgr",
        None,
        "AbyssalEntranceGateActivation",
        &[PyRep::Integer(filament_1)],
        &empty,
        None,
    )
    .await
    .expect("AbyssalEntranceGateActivation #1");
    assert_eq!(sess.solar_system_id, Some(32_000_001));

    handle_character_logoff_or_disconnect(&ctx, 90_000_001).await;
    ctx.advance_secs(600);
    assert!(ctx.db.with_snapshot(|s| s.items.contains_key(&ship_id)));

    let mut sess_reconnect = SessionState::default();
    login_pilot(&ctx, &mut sess_reconnect, "demo", "demo-secret").await;
    ctx.dispatch_rpc(
        &mut sess_reconnect,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(90_000_001)],
        &empty,
        None,
    )
    .await
    .expect("SelectCharacterID inside Abyssal pocket before 20m expiry");
    assert_eq!(sess_reconnect.solar_system_id, Some(32_000_001));
    assert_eq!(sess_reconnect.ship_id, Some(ship_id));

    let (pid, goffset) = eve_server::services::pve_special_sites::with_abyssal_state(&ctx, |st| {
        let p = st.pockets.get_mut(&90_000_001).unwrap();
        p.current_room = 3;
        p.rooms[2].cleared = true;
        (p.pocket_id, p.grid_offset)
    });
    eve_server::services::pve_special_sites_abyssal::ensure_abyssal_room_balls_for_ctx(&ctx, 90_000_001).await;
    let _ = ctx
        .systems
        .get_or_spawn(32_000_001)
        .set_ball_position(ship_id, DVec3::from_array(goffset) + DVec3::new(0.0, 0.0, 100_000.0))
        .await;
    let exit_gate_id = 1_895_000_000 + pid * 10 + 3;
    ctx.dispatch_rpc(&mut sess_reconnect, "abyssalMgr", None, "AbyssalEndGateActivation", &[PyRep::Integer(exit_gate_id)], &empty, None)
        .await
        .expect("AbyssalEndGateActivation");
    assert_eq!(sess_reconnect.solar_system_id, Some(origin_sys));

    let _ = ctx
        .systems
        .get_or_spawn(origin_sys)
        .set_ball_position(ship_id, DVec3::new(50_000.0, 0.0, 0.0))
        .await;

    // 2. Enter a second Abyssal pocket, disconnect inside the pocket, and advance to T+1200s (20m collapse)
    ctx.db.with_mut_snapshot(|snap| {
        snap.fleets.insert(
            99_731,
            eve_db::FleetRecord {
                fleet_id: 99_731,
                boss_id: 90_000_001,
                members: vec![90_000_001],
                ..Default::default()
            },
        );
    });
    ctx.dispatch_rpc(
        &mut sess_reconnect,
        "abyssalMgr",
        None,
        "AbyssalEntranceGateActivation",
        &[PyRep::Integer(filament_2)],
        &empty,
        None,
    )
    .await
    .expect("AbyssalEntranceGateActivation #2");
    assert_eq!(sess_reconnect.solar_system_id, Some(32_000_001));

    handle_character_logoff_or_disconnect(&ctx, 90_000_001).await;

    // At T+1199s (19m59s), ship is still alive in the pocket
    ctx.advance_secs(1_199);
    assert!(ctx.db.with_snapshot(|s| s.items.contains_key(&ship_id)));

    // At T+1200s (20m00s), the Abyssal pocket collapses, destroying ship + capsule and respawning pilot at home station in their race rookie corvette (`588` Reaper)
    ctx.advance_secs(1);

    // Log the pilot back in (`SelectCharacterID`) after clock advance with no Abyssal RPC calls
    let mut sess_relogin = SessionState::default();
    login_pilot(&ctx, &mut sess_relogin, "demo", "demo-secret").await;
    ctx.dispatch_rpc(&mut sess_relogin, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(90_000_001)], &empty, None)
        .await
        .expect("SelectCharacterID after Abyssal collapse");
    assert_eq!(sess_relogin.station_id, Some(60_003_760));
    assert_eq!(sess_relogin.solar_system_id, Some(30_000_142));

    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&ship_id));
        assert!(snap.active_implants.get(&90_000_001).is_none_or(|m| m.is_empty()));
        let ch = &snap.characters[&90_000_001];
        assert_eq!(ch.station_id, Some(ch.home_station_id));
        assert_eq!(snap.items[&ch.active_ship_id].type_id, 588);
        let pocket_kms: Vec<_> = snap.killmails.values()
            .filter(|km| km.victim_character_id == 90_000_001 && km.solar_system_id == 32_000_001)
            .collect();
        assert_eq!(pocket_kms.len(), 2, "Both ship and capsule killmails must be recorded in Abyssal pocket 32000001");
        assert!(pocket_kms.iter().any(|km| km.ship_type_id == 670), "Capsule (670) killmail must be recorded");
        assert!(pocket_kms.iter().any(|km| km.ship_type_id != 670), "Ship killmail must be recorded");
    });
}

#[tokio::test]
async fn test_r2_track3_lifecycle_filaments_salvage_and_drones() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let empty = HashMap::new();
    let (mut sess, sys_id, ship_id) = setup_pilot_in_space(&ctx, 90_000_001).await;
    let sys_handle = ctx.systems.get_or_spawn(sys_id);

    // 1. Issue #75: SafeLogoff blocked while in warp or with persisted module_active_states
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            990_750,
            InventoryItemRecord {
                item_id: 990_750,
                type_id: 34593, // Entosis Link I
                owner_id: 90_000_001,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_active_states.insert(990_750);
    });
    let sl_err = ctx
        .dispatch_rpc(&mut sess, "ship", None, "SafeLogoff", &[], &empty, None)
        .await
        .expect("SafeLogoff with persisted active module");
    assert_eq!(
        sl_err,
        PyRep::List(vec![PyRep::String("SAFE_LOGOFF_ACTIVE_MODULES".into())])
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.module_active_states.remove(&990_750);
    });

    // 2. Issue #76: Filament jump blocked while warp scrambled
    let fil_id = 990_760;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(sh) = snap.items.get_mut(&ship_id) {
            sh.type_id = 626; // Vexor (Cruiser)
        }
        snap.items.insert(
            fil_id,
            InventoryItemRecord {
                item_id: fil_id,
                type_id: 47_765,
                owner_id: 90_000_001,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    sys_handle
        .test_with_ballpark_mut_async(move |bp| {
            if let Some(cs) = bp.combat_states.get_mut(&ship_id) {
                cs.warp_scramble_strength = 2;
            }
        })
        .await;
    let scram_fil = ctx
        .dispatch_rpc(
            &mut sess,
            "abyssalMgr",
            None,
            "AbyssalEntranceGateActivation",
            &[PyRep::Integer(fil_id)],
            &empty,
            None,
        )
        .await
        .expect_err("Warp-scrambled ship must not activate Abyssal filament");
    assert_eq!(scram_fil.code, "WarpScrambled");
    sys_handle
        .test_with_ballpark_mut_async(move |bp| {
            if let Some(cs) = bp.combat_states.get_mut(&ship_id) {
                cs.warp_scramble_strength = 0;
            }
        })
        .await;

    // 3. Issue #81: LaunchDrones deduplicates drone_ids, requires DroneBay + category 18, and splits stacks
    let stack_drone_id = 990_810;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            stack_drone_id,
            InventoryItemRecord {
                item_id: stack_drone_id,
                type_id: 2454, // Hobgoblin I (category 18)
                owner_id: 90_000_001,
                location_id: ship_id,
                flag: InventoryFlag::DroneBay,
                quantity: 5,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    let launched = ctx
        .dispatch_rpc(
            &mut sess,
            "ship",
            None,
            "LaunchDrones",
            &[PyRep::List(vec![
                PyRep::Integer(stack_drone_id),
                PyRep::Integer(stack_drone_id),
            ])],
            &empty,
            None,
        )
        .await
        .expect("LaunchDrones from stack with duplicate ID");
    let PyRep::List(balls) = launched else {
        panic!("Expected list of launched drone ball IDs");
    };
    assert_eq!(balls.len(), 1, "Duplicate drone IDs must be deduplicated");
    let rem_qty = ctx
        .db
        .with_snapshot(|s| s.items.get(&stack_drone_id).map(|i| i.quantity).unwrap_or(0));
    assert_eq!(rem_qty, 4, "Launching 1 drone from stack of 5 must leave 4 in DroneBay");

    // 4. Issue #80: ScoopToDroneBay rejects non-drone items (ships/structures)
    let foreign_ship_id = 990_800;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            foreign_ship_id,
            InventoryItemRecord {
                item_id: foreign_ship_id,
                type_id: 626, // Vexor (Ship, category 6)
                owner_id: 90_000_002,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });
    let ship_pos = sys_handle
        .get_ball_position_sync(ship_id)
        .unwrap_or(glam::DVec3::ZERO);
    let _ = sys_handle
        .spawn_ball(eve_destiny::Ball {
            id: foreign_ship_id,
            type_id: 626,
            position: ship_pos + glam::DVec3::new(500.0, 0.0, 0.0),
            velocity: glam::DVec3::ZERO,
            max_velocity: 200.0,
            inertia: 1.0,
            mass: 10_000_000.0,
            radius: 100.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await;
    let scoop_err = ctx
        .dispatch_rpc(
            &mut sess,
            "ship",
            None,
            "ScoopToDroneBay",
            &[PyRep::Integer(foreign_ship_id)],
            &empty,
            None,
        )
        .await
        .expect_err("Must not scoop a ship into DroneBay");
    assert_eq!(scoop_err.code, "NotADrone");

    // 5. Issue #79: CmdSalvage rejects non-wreck targets (must never delete ships/structures)
    let salv_drone_id = 990_790;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            salv_drone_id,
            InventoryItemRecord {
                item_id: salv_drone_id,
                type_id: 32787, // Salvage Drone I
                owner_id: 90_000_001,
                location_id: ship_id,
                flag: InventoryFlag::DroneBay,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });
    ctx.dispatch_rpc(
        &mut sess,
        "ship",
        None,
        "LaunchDrones",
        &[PyRep::List(vec![PyRep::Integer(salv_drone_id)])],
        &empty,
        None,
    )
    .await
    .expect("Launch Salvage Drone I");
    let salv_err = ctx
        .dispatch_rpc(
            &mut sess,
            "entity",
            None,
            "CmdSalvage",
            &[PyRep::Integer(foreign_ship_id)],
            &empty,
            None,
        )
        .await
        .expect_err("CmdSalvage must reject non-wreck ship target");
    assert_eq!(salv_err.code, "InvalidSalvageTarget");
    assert!(
        ctx.db.with_snapshot(|s| s.items.contains_key(&foreign_ship_id)),
        "Non-wreck ship must never be deleted by CmdSalvage"
    );
}
}
