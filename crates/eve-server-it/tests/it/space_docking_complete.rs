//! Integration tests for session change timers and module cycle cleanup on leave space.
//!
//! Validates:
//! - `feat:lifecycle.module-cycles-stop-on-leave-space`: module cycles and active states cleared on dock/ball removal.
//! - `feat:navigation.session-change-timer-triggers`: 10s timer triggers on login, clone jump, jump drive, fleet changes, board/eject, dock/undock.
//! - `feat:lifecycle.session-change-timer-coverage`: coverage across handlers and 60s jump-drive invulnerability.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::combat::death_pipeline::execute_death_pipeline;
use eve_server::router::ServerContext;
use eve_server::services::space_destiny::{
    check_session_change_timer_active, get_session_change_timer,
};
use eve_server::system_actor::ActiveModuleCycle;
use glam::DVec3;

async fn rpc(
    ctx: &ServerContext,
    sess: &mut SessionState,
    svc: &str,
    method: &str,
    args: &[PyRep],
) -> Result<PyRep, eve_proto::BridgeRpcError> {
    ctx.dispatch_rpc(sess, svc, None, method, args, &HashMap::new(), None).await
}

#[tokio::test]
async fn test_module_cycles_stop_on_leave_space() {
    // parity: feat:lifecycle.module-cycles-stop-on-leave-space
    eve_testkit::attest(&["feat:lifecycle.module-cycles-stop-on-leave-space"]);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let char_id = 90_000_001i64;
    let ship_id = 100_000_001i64;
    let sys_id = 30_000_142u32;
    let module_id = 999_888i64;
    let station_id = 60_003_760i64;

    // 1. Setup pilot, ship, and module in space
    let sys = ctx.systems.get_or_spawn(sys_id);
    let station_pos = ctx.sde.stations[&station_id].position;
    let ball = Ball { id: ship_id, type_id: 587, position: station_pos + DVec3::new(100.0, 0.0, 0.0), velocity: DVec3::ZERO, max_velocity: 300.0, inertia: 1.0, mass: 1_000_000.0, radius: 50.0, speed_fraction: 0.0, mode: MovementMode::Stop };
    sys.spawn_ball_with_meta(ball, ctx.build_ship_combat_state(char_id, ship_id, 587), ctx.build_ship_slim_meta(char_id, 587)).await.expect("spawn_ball");

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(module_id, eve_db::InventoryItemRecord {
            item_id: module_id, type_id: 523, owner_id: char_id, location_id: ship_id,
            flag: eve_db::InventoryFlag::LoSlot0, quantity: 1, singleton: true, version: 1, ..Default::default()
        });
    });

    let mut sess = crate::common::space_pilot_session(&ctx, 8881, char_id, None, sys_id, Some(587), false);
    ctx.invalidate_ship_fitting(ship_id);
    crate::common::assert_it_legal_fixture(&ctx, "module_cycles_in_space", &sess, false, 0);
    ctx.db
        .acquire_online_lock(
            sess.user_id.expect("user_id"),
            sess.session_id,
            Some(char_id),
            false,
            ctx.now_unix(),
        )
        .expect("acquire_online_lock");

    // 2. Activate module via dogmaIM.Activate RPC and step system
    let act_rep = rpc(&ctx, &mut sess, "dogmaIM", "Activate", &[PyRep::Integer(module_id), PyRep::String("repair".into())])
        .await
        .expect("dogmaIM.Activate");
    assert_eq!(act_rep.dict_get("active"), Some(&PyRep::Bool(true)));
    assert!(ctx.db.with_snapshot(|s| s.module_active_states.contains(&module_id)));

    let _ = sys.step_manual(1.0).await.unwrap();

    // 3. Dock via stationSvc.Dock RPC after advancing clock past session timer
    ctx.advance_secs(12);
    let dock_rep = rpc(&ctx, &mut sess, "stationSvc", "Dock", &[PyRep::Integer(station_id)]).await.expect("stationSvc.Dock");
    assert!(matches!(dock_rep, PyRep::KeyVal(_)));
    assert_eq!(sess.station_id, Some(station_id));

    // 4. Assert module_active_states cleared, active cycle removed from system actor, and OnGodmaShipEffect emitted
    assert!(
        !ctx.db.with_snapshot(|s| s.module_active_states.contains(&module_id)),
        "module_active_states must be cleared on docking"
    );
    assert_eq!(
        sys.update_module_overload(ship_id, module_id, false).await,
        Ok(false),
        "ActiveModuleCycle must be removed from system actor on docking"
    );
    let notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        notifs.iter().any(|n| n.event == "OnGodmaShipEffect"),
        "OnGodmaShipEffect deactivation must be emitted on docking"
    );

    // 5. Test space exit via RemoveBall with deactivate_ship_modules_on_leave_space
    let ship_id_2 = 100_000_002i64;
    let module_id_2 = 999_889i64;
    let ball_2 = Ball { id: ship_id_2, type_id: 587, position: DVec3::new(2000.0, 0.0, 0.0), velocity: DVec3::ZERO, max_velocity: 300.0, inertia: 1.0, mass: 1_000_000.0, radius: 50.0, speed_fraction: 0.0, mode: MovementMode::Stop };
    sys.spawn_ball_with_meta(ball_2, ctx.build_ship_combat_state(char_id, ship_id_2, 587), ctx.build_ship_slim_meta(char_id, 587)).await.expect("spawn second ball");

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(module_id_2, eve_db::InventoryItemRecord {
            item_id: module_id_2, type_id: 523, owner_id: char_id, location_id: ship_id_2,
            flag: eve_db::InventoryFlag::LoSlot1, quantity: 1, singleton: true, version: 1, ..Default::default()
        });
        snap.module_active_states.insert(module_id_2);
    });
    sys.add_module_cycle(ActiveModuleCycle {
        ship_id: ship_id_2, module_id: module_id_2, module_type_id: 523, effect_name: "armorRepair".into(), repeat: 0, duration_s: 10.0, ..Default::default()
    }).await.expect("add second cycle");

    assert!(ctx.db.with_snapshot(|s| s.module_active_states.contains(&module_id_2)));
    eve_server::services::space_destiny::space_warp_jump::deactivate_ship_modules_on_leave_space(&ctx, char_id, ship_id_2);
    sys.remove_ball(ship_id_2).await;

    assert!(!ctx.db.with_snapshot(|s| s.module_active_states.contains(&module_id_2)));
    assert_eq!(
        sys.update_module_overload(ship_id_2, module_id_2, false).await,
        Ok(false)
    );
    let notifs_2 = ctx.drain_notifications_for_char(char_id);
    assert!(
        notifs_2.iter().any(|n| n.event == "OnGodmaShipEffect"),
        "OnGodmaShipEffect deactivation must be emitted on remove_ball"
    );
}

#[tokio::test]
async fn test_session_change_timer_triggers_and_coverage() {
    // parity: feat:navigation.session-change-timer-triggers, feat:lifecycle.session-change-timer-coverage
    eve_testkit::attest(&[
        "feat:navigation.session-change-timer-triggers",
        "feat:lifecycle.session-change-timer-coverage",
    ]);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let char_id = 90_000_001i64;
    let sys_id = 30_000_142u32;
    let now_unix = ctx.now_unix();

    // 1. Character Login / Selection trigger
    crate::common::grant_legal_active_ship_skills(&ctx, char_id);
    let mut sess = SessionState::new(12345);
    crate::common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;

    let sel_res = rpc(&ctx, &mut sess, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(char_id)])
        .await
        .expect("SelectCharacterID");
    assert!(matches!(sel_res, PyRep::Dict(_) | PyRep::KeyVal(_)));
    crate::common::assert_it_legal_fixture(&ctx, "session_timer_after_login", &sess, false, 0);

    let timer = get_session_change_timer(&ctx, char_id).expect("Timer must exist after login");
    assert_eq!(timer.reason, "login");
    assert_eq!(timer.expires_unix, now_unix + 10);

    // Rapid session change check within 10s: must be active and block
    let active = check_session_change_timer_active(&ctx, char_id, now_unix + 5, None);
    assert!(active.is_some(), "Timer must be active within 10s");

    // Verify SetSessionCheck rejects while timer active
    let check_err = rpc(&ctx, &mut sess, "beyonce", "SetSessionCheck", &[PyRep::String("dock".into())]).await;
    assert!(check_err.is_err(), "SetSessionCheck must reject while 10s timer is active");

    // After 10s expiration: timer must expire
    let expired = check_session_change_timer_active(&ctx, char_id, now_unix + 10, None);
    assert!(expired.is_none(), "Timer must expire after 10s");

    // 2. CloneJump trigger via RPC
    ctx.advance_secs(12);
    let pod_id = 99_000_300_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(pod_id, eve_db::InventoryItemRecord { item_id: pod_id, type_id: 670, owner_id: char_id, location_id: 60_003_760, flag: eve_db::InventoryFlag::Hangar, quantity: 1, singleton: true, ..Default::default() });
        snap.skills.entry(char_id).or_default().insert(
            24242,
            eve_db::TrainedSkillRecord { type_id: 24242, level: 5, skill_points: 256_000.0 },
        );
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = pod_id;
            ch.station_id = Some(60_003_760);
            ch.structure_id = None;
            ch.solar_system_id = sys_id;
            ch.balance.0 += 100_000_000_00;
        }
    });
    crate::common::grant_legal_active_ship_skills(&ctx, char_id);
    ctx.sync_session(&mut sess);
    crate::common::assert_it_legal_fixture(&ctx, "session_timer_before_clone_jump", &sess, false, 0);

    let inst_res = rpc(&ctx, &mut sess, "jumpCloneSvc", "InstallCloneInStation", &[])
        .await
        .expect("InstallCloneInStation");
    let jc_id = match inst_res {
        PyRep::KeyVal(kv) => kv.get("jumpCloneID").and_then(|v| v.as_i64()).unwrap(),
        _ => panic!("Expected KeyVal"),
    };

    let cj_res = rpc(&ctx, &mut sess, "jumpCloneSvc", "CloneJump", &[PyRep::Integer(jc_id)])
        .await
        .expect("CloneJump");
    assert!(matches!(cj_res, PyRep::KeyVal(_)));
    let cj_timer = get_session_change_timer(&ctx, char_id).expect("clone_jump timer");
    assert_eq!(cj_timer.reason, "clone_swap");

    // Active timer blocks immediate second CloneJump
    let cj_blocked = rpc(&ctx, &mut sess, "jumpCloneSvc", "CloneJump", &[PyRep::Integer(jc_id)]).await;
    assert_eq!(cj_blocked.unwrap_err().code, "SessionChangeTimerActive");

    // 3. Jump drive / cyno beacon arrival & 60s location-change invulnerability via RPC
    ctx.advance_secs(12);
    let dest_sys_id = 30_000_204u32;
    let beacon_struct_id = 1_040_000_000_200_i64;
    let beacon_pos = DVec3::new(450_000.0, 0.0, 0.0);
    let ship_id = 100_000_001i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            beacon_struct_id,
            eve_db::UpwellStructureRecord {
                structure_id: beacon_struct_id,
                type_id: 35840,
                solar_system_id: dest_sys_id,
                owner_corp_id: 1000002,
                name: "Cyno Beacon".into(),
                position: beacon_pos.to_array(),
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 50,
                shield_hp: 50_000.0,
                armor_hp: 50_000.0,
                hull_hp: 50_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        snap.items.insert(
            88_000_001,
            eve_db::InventoryItemRecord {
                item_id: 88_000_001,
                type_id: 16274,
                owner_id: char_id,
                location_id: ship_id,
                flag: eve_db::InventoryFlag::SpecializedFuelBay,
                quantity: 20_000,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            ship_id,
            eve_db::InventoryItemRecord {
                item_id: ship_id,
                type_id: 23757,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: eve_db::InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
        }
        snap.skills.entry(char_id).or_default().insert(
            21611,
            eve_db::TrainedSkillRecord { type_id: 21611, level: 5, skill_points: 256_000.0 },
        );
    });
    ctx.invalidate_ship_fitting(ship_id);
    crate::common::grant_legal_active_ship_skills(&ctx, char_id);
    ctx.sync_session(&mut sess);
    crate::common::assert_it_legal_fixture(&ctx, "session_timer_before_jump_drive", &sess, false, 0);

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let _ = sys_handle.spawn_ball(eve_destiny::Ball {
        id: ship_id,
        type_id: 23757,
        position: DVec3::ZERO,
        velocity: DVec3::ZERO,
        max_velocity: 100.0,
        inertia: 1.0,
        mass: 1_000_000.0,
        radius: 500.0,
        speed_fraction: 0.0,
        mode: eve_destiny::MovementMode::Stop,
    }).await;

    let jump_res = rpc(
        &ctx,
        &mut sess,
        "structureCynoBeaconMgr",
        "CmdJumpToStructureBeacon",
        &[PyRep::Integer(dest_sys_id as i64), PyRep::Integer(beacon_struct_id)],
    )
    .await
    .expect("CmdJumpToStructureBeacon");
    assert!(matches!(jump_res, PyRep::KeyVal(_)));

    let jd_timer = get_session_change_timer(&ctx, char_id).expect("jump_drive timer");
    assert_eq!(jd_timer.reason, "jump_drive");
    let dest_handle = ctx.systems.get_or_spawn(dest_sys_id);
    assert!(
        dest_handle.get_combat_state(ship_id).await.unwrap().unwrap().is_protected(),
        "Must be protected immediately after jump arrival"
    );

    // Targeting lock check: attacker attempts to lock invulnerable character via dogmaIM.AddTarget
    let mut attacker_sess = crate::common::space_pilot_session(
        &ctx,
        8882,
        90_000_002,
        None,
        dest_sys_id,
        Some(587),
        false,
    );
    crate::common::assert_it_legal_fixture(&ctx, "session_timer_jump_attacker", &attacker_sess, false, 0);
    let _ = dest_handle.spawn_ball(eve_destiny::Ball {
        id: 100_000_002,
        type_id: 587,
        position: beacon_pos + DVec3::new(1000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 1.0,
        mass: 100_000.0,
        radius: 50.0,
        speed_fraction: 0.0,
        mode: eve_destiny::MovementMode::Stop,
    }).await;

    for _ in 0..30 {
        let _ = dest_handle.step_manual(1.0).await;
    }
    assert!(
        dest_handle.get_combat_state(ship_id).await.unwrap().unwrap().is_protected(),
        "Must remain protected at T+30s"
    );
    let lock_err = rpc(&ctx, &mut attacker_sess, "dogmaIM", "AddTarget", &[PyRep::Integer(ship_id)]).await;
    assert_eq!(lock_err.unwrap_err().code, "TargetInvulnerable");

    // Advance clock and destiny ticks past 60s: arrival cloak + invulnerability expire and targeting succeeds
    ctx.advance_secs(65);
    for _ in 0..30 {
        let _ = dest_handle.step_manual(1.0).await;
    }
    let lock_ok = rpc(&ctx, &mut attacker_sess, "dogmaIM", "AddTarget", &[PyRep::Integer(ship_id)]).await;
    assert!(lock_ok.is_ok(), "AddTarget must succeed after 60s invulnerability window expires");

    // Protection preserved across rejected unbound call, then broken by bound movement
    dest_handle
        .modify_combat_state(ship_id, |cs| {
            cs.undock_invulnerable_remaining_ticks = 60;
        })
        .await
        .unwrap();
    assert!(dest_handle.get_combat_state(ship_id).await.unwrap().unwrap().is_protected());
    let unbound_err = rpc(&ctx, &mut sess, "beyonce", "CmdGotoPoint", &[PyRep::Real(100.0), PyRep::Real(200.0), PyRep::Real(300.0)]).await;
    assert!(unbound_err.is_err(), "unbound CmdGotoPoint must fail");
    assert!(dest_handle.get_combat_state(ship_id).await.unwrap().unwrap().is_protected(), "Failed movement RPC must preserve protection");
    let beyonce_bind = rpc(
        &ctx,
        &mut sess,
        "beyonce",
        "MachoBindObject",
        &[PyRep::Integer(i64::from(dest_sys_id)), PyRep::None],
    )
    .await
    .expect("beyonce.MachoBindObject");
    let beyonce_bid = eve_testkit::client_harness::extract_bound_id_from_wire_rep(&beyonce_bind)
        .expect("beyonce bound_id");
    ctx.dispatch_rpc(
        &mut sess,
        "beyonce",
        Some(beyonce_bid),
        "CmdGotoPoint",
        &[PyRep::Real(100.0), PyRep::Real(200.0), PyRep::Real(300.0)],
        &HashMap::new(),
        None,
    )
    .await
    .expect("bound CmdGotoPoint");
    assert!(!dest_handle.get_combat_state(ship_id).await.unwrap().unwrap().is_protected(), "Movement must break protection");

    // 4. Fleet join / position change triggers and blocking
    ctx.advance_secs(12);
    let fid = 987_654i64;
    ctx.db.with_mut_snapshot(|snap| {
        let mut member_details = HashMap::new();
        member_details.insert(1001i64, eve_db::FleetMemberRecord {
            character_id: 1001i64,
            role: eve_db::FleetRole::FleetCommander,
            wing_id: Some(1),
            squad_id: Some(1),
            takes_fleet_warp: true,
            accepts_regroup: true,
            accepts_conduit_jumps: true,
            job: 0,
            role_name: String::new(),
            join_time_unix: ctx.now_unix(),
        });
        let mut invites = std::collections::HashSet::new();
        invites.insert(char_id);
        snap.fleets.insert(fid, eve_db::FleetRecord {
            fleet_id: fid,
            boss_id: 1001i64,
            members: vec![1001i64],
            wings: vec![1],
            squads: vec![1],
            free_move: true,
            member_details,
            invites,
            ..Default::default()
        });
    });

    let join_res = rpc(&ctx, &mut sess, "fleetObjectHandler", "AcceptInvite", &[PyRep::Integer(fid)])
        .await
        .expect("AcceptInvite");
    assert!(matches!(join_res, PyRep::KeyVal(_) | PyRep::Dict(_)));
    let fl_timer = get_session_change_timer(&ctx, char_id).expect("fleet timer");
    assert_eq!(fl_timer.reason, "fleet_change");

    // Position change while active timer is running is rejected
    let move_blocked = rpc(
        &ctx,
        &mut sess,
        "fleetObjectHandler",
        "MoveMember",
        &[PyRep::Integer(char_id), PyRep::Integer(1), PyRep::Integer(1), PyRep::Integer(4)],
    )
    .await;
    assert_eq!(move_blocked.unwrap_err().code, "SessionChangeTimerActive");

    // After 10s timer expires, position change succeeds
    ctx.advance_secs(12);
    let move_ok = rpc(
        &ctx,
        &mut sess,
        "fleetObjectHandler",
        "MoveMember",
        &[PyRep::Integer(char_id), PyRep::Integer(1), PyRep::Integer(1), PyRep::Integer(4)],
    )
    .await
    .expect("MoveMember");
    assert!(matches!(move_ok, PyRep::KeyVal(_)));

    // 5. Ship board / eject / leave triggers and blocking
    ctx.advance_secs(12);
    ctx.sync_session(&mut sess);
    let board_ship_id = 100_000_001i64;
    ctx.db.with_mut_snapshot(|snap| {
        let sk = snap.skills.entry(char_id).or_default();
        sk.insert(20533, eve_db::TrainedSkillRecord { type_id: 20533, level: 5, skill_points: 256_000.0 });
        sk.insert(3327, eve_db::TrainedSkillRecord { type_id: 3327, level: 5, skill_points: 256_000.0 });
        sk.insert(24311, eve_db::TrainedSkillRecord { type_id: 24311, level: 5, skill_points: 256_000.0 });
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.clone_grade = 2;
        }
    });

    let board_ok = rpc(&ctx, &mut sess, "ship", "Board", &[PyRep::Integer(board_ship_id)])
        .await
        .expect("Board");
    let PyRep::Tuple(ship_state) = board_ok else {
        panic!("Expected 4-tuple shipState from ship.Board, got {board_ok:?}");
    };
    assert_eq!(ship_state.len(), 4);
    assert!(ship_state.iter().all(|p| matches!(p, PyRep::Dict(_))));
    assert_eq!(sess.ship_id, Some(board_ship_id));
    let board_timer = get_session_change_timer(&ctx, char_id).expect("board timer");
    assert_eq!(board_timer.reason, "board_or_eject");

    // Immediate Eject while timer active is rejected
    let eject_blocked = rpc(&ctx, &mut sess, "ship", "Eject", &[]).await;
    assert_eq!(eject_blocked.unwrap_err().code, "SessionChangeTimerActive");

    // After 10s timer expires, Eject succeeds
    ctx.advance_secs(12);
    let eject_ok = rpc(&ctx, &mut sess, "ship", "Eject", &[]).await.expect("Eject");
    assert!(matches!(eject_ok, PyRep::KeyVal(_)));
    let eject_timer = get_session_change_timer(&ctx, char_id).expect("eject timer");
    assert_eq!(eject_timer.reason, "board_or_eject");

    // 6. Corp create, SetAccountKey, and expulsion triggers and blocks session changes
    ctx.advance_secs(12);
    ctx.sync_session(&mut sess);
    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(char_id).or_default().insert(
            3363, // Corporation Management
            eve_db::TrainedSkillRecord { type_id: 3363, level: 5, skill_points: 256_000.0 },
        );
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.balance.0 += 100_000_000_00;
        }
    });

    let prev_station = sess.station_id;
    let prev_sys = sess.solar_system_id.unwrap_or(sys_id);
    let dock_st = prev_station.unwrap_or(60_003_760);
    ctx.db.with_mut_snapshot(|snap| {
        let active_ship = snap.characters.get(&char_id).map(|ch| ch.active_ship_id).unwrap_or(0);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(dock_st);
        }
        if active_ship > 0 {
            if let Some(ship) = snap.items.get_mut(&active_ship) {
                ship.location_id = dock_st;
                ship.flag = eve_db::InventoryFlag::Hangar;
            }
        }
    });
    ctx.sync_session(&mut sess);
    let add_corp_res = rpc(
        &ctx,
        &mut sess,
        "corpRegistry",
        "AddCorporation",
        &[PyRep::String("Destiny Alpha Corp".into()), PyRep::String("DALPH".into()), PyRep::Real(0.05)],
    )
    .await
    .expect("AddCorporation");
    ctx.db.with_mut_snapshot(|snap| {
        let active_ship = snap.characters.get(&char_id).map(|ch| ch.active_ship_id).unwrap_or(0);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = prev_station;
        }
        if active_ship > 0 {
            if let Some(ship) = snap.items.get_mut(&active_ship) {
                ship.location_id = prev_station.unwrap_or(i64::from(prev_sys));
                ship.flag = eve_db::InventoryFlag::None;
            }
        }
    });
    ctx.sync_session(&mut sess);
    let new_corp_id = match &add_corp_res {
        PyRep::KeyVal(kv) => kv.get("corporationID").and_then(|v| v.as_i64()).unwrap(),
        _ => panic!("Expected KeyVal from AddCorporation"),
    };
    assert_eq!(sess.corporation_id, Some(new_corp_id));
    crate::common::assert_it_legal_fixture(
        &ctx,
        "session_timer_after_add_corp",
        &sess,
        true,
        eve_db::corp_roles::ROLE_DIRECTOR,
    );
    let corp_timer = get_session_change_timer(&ctx, char_id).expect("corp_change timer");
    assert_eq!(corp_timer.reason, "corp_change");

    // Session change while 10s corp_change timer active is rejected with SessionChangeInProgress
    let corp_blocked = rpc(&ctx, &mut sess, "corpRegistry", "SetAccountKey", &[PyRep::Integer(1004)]).await;
    let err = corp_blocked.unwrap_err();
    assert_eq!(err.code, "SessionChangeInProgress");
    assert!(err.message.contains("corp_change"));

    // Advance clock past timer: SetAccountKey succeeds and sets set_account_key timer
    ctx.advance_secs(12);
    let sak_ok = rpc(&ctx, &mut sess, "corpRegistry", "SetAccountKey", &[PyRep::Integer(1004)]).await;
    assert!(sak_ok.is_ok(), "SetAccountKey must succeed after timer expiry");
    let sak_timer = get_session_change_timer(&ctx, char_id).expect("set_account_key timer");
    assert_eq!(sak_timer.reason, "set_account_key");

    // Immediate subsequent SetAccountKey rejected while set_account_key timer active
    let sak_blocked = rpc(&ctx, &mut sess, "corpRegistry", "SetAccountKey", &[PyRep::Integer(1000)]).await;
    let err2 = sak_blocked.unwrap_err();
    assert_eq!(err2.code, "SessionChangeInProgress");
    assert!(err2.message.contains("set_account_key"));

    // Corp expulsion sets timer on expelled member
    ctx.advance_secs(12);
    let expelled_char_id = 90_000_002i64;
    let mut expelled_sess = crate::common::station_pilot_session(
        &ctx,
        8883,
        expelled_char_id,
        Some(new_corp_id),
        60_003_760,
        false,
    );
    crate::common::assert_it_legal_fixture(&ctx, "session_timer_before_kick", &expelled_sess, true, 0);
    let kick_ok = rpc(&ctx, &mut sess, "corpRegistry", "KickOutMember", &[PyRep::Integer(expelled_char_id)]).await;
    assert!(kick_ok.is_ok(), "KickOutMember must succeed");
    let kick_timer = get_session_change_timer(&ctx, expelled_char_id).expect("kick timer");
    assert_eq!(kick_timer.reason, "corp_change");

    ctx.sync_session(&mut expelled_sess);
    crate::common::assert_it_legal_fixture(&ctx, "session_timer_after_kick", &expelled_sess, false, 0);
    let kick_member_blocked = rpc(
        &ctx,
        &mut expelled_sess,
        "corpRegistry",
        "AddCorporation",
        &[PyRep::String("Blocked Corp".into()), PyRep::String("BLK".into()), PyRep::Real(0.05)],
    )
    .await;
    let err3 = kick_member_blocked.unwrap_err();
    assert_eq!(err3.code, "SessionChangeInProgress");
    assert!(err3.message.contains("corp_change"));

    // 7. Ship loss and podding death pipeline triggers session-change timer and blocks session changes
    ctx.advance_secs(12);
    let victim_char_id = 90_000_002i64;
    let victim_ship_id = 100_000_090i64;
    let victim_corp_id = 98_000_250i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&victim_char_id) {
            ch.active_ship_id = victim_ship_id;
        }
        snap.items.insert(victim_ship_id, eve_db::InventoryItemRecord {
            item_id: victim_ship_id, type_id: 587, owner_id: victim_char_id, location_id: sys_id as i64,
            quantity: 1, singleton: true, version: 1, ..Default::default()
        });
    });

    let mut victim_sess = crate::common::ensure_legal_test_pilot(
        &ctx,
        9901,
        &eve_testkit::legal_fixture::LegalTestPilotSpec {
            char_id: victim_char_id,
            corporation_id: Some(victim_corp_id),
            is_ceo: true,
            corp_roles: eve_db::corp_roles::ROLE_DIRECTOR,
            location: eve_testkit::legal_fixture::PilotLocationSpec::InSpace { solar_system_id: sys_id },
            ship_type_id: Some(587),
            ..Default::default()
        },
    );
    crate::common::assert_it_legal_fixture(
        &ctx,
        "session_timer_victim_before_death",
        &victim_sess,
        true,
        eve_db::corp_roles::ROLE_DIRECTOR,
    );

    // Ship destruction triggers "ship_loss" timer
    let ship_death = execute_death_pipeline(&ctx, sys_id, victim_char_id, victim_ship_id, char_id, DVec3::ZERO, 42)
        .await
        .expect("ship death pipeline");
    let victim_pod_id = ship_death.ejected_capsule_id.expect("ejected capsule");

    let ship_timer = get_session_change_timer(&ctx, victim_char_id).expect("ship_loss timer");
    assert_eq!(ship_timer.reason, "ship_loss");
    assert_eq!(ship_timer.expires_unix, ctx.now_unix() + 10);

    // Victim calling session change during 10s ship_loss timer is rejected with SessionChangeInProgress
    ctx.sync_session(&mut victim_sess);
    let ship_blocked = rpc(&ctx, &mut victim_sess, "corpRegistry", "SetAccountKey", &[PyRep::Integer(1001)]).await;
    let err4 = ship_blocked.unwrap_err();
    assert_eq!(err4.code, "SessionChangeInProgress");
    assert!(err4.message.contains("ship_loss"));

    // Advance clock past ship_loss timer
    ctx.advance_secs(12);

    // Pod destruction triggers "podding" timer
    let _ = execute_death_pipeline(&ctx, sys_id, victim_char_id, victim_pod_id, char_id, DVec3::ZERO, 43)
        .await
        .expect("pod death pipeline");

    let pod_timer = get_session_change_timer(&ctx, victim_char_id).expect("podding timer");
    assert_eq!(pod_timer.reason, "podding");
    assert_eq!(pod_timer.expires_unix, ctx.now_unix() + 10);

    // Victim calling session change during 10s podding timer is rejected with SessionChangeInProgress
    ctx.sync_session(&mut victim_sess);
    let pod_blocked = rpc(&ctx, &mut victim_sess, "corpRegistry", "SetAccountKey", &[PyRep::Integer(1001)]).await;
    let err5 = pod_blocked.unwrap_err();
    assert_eq!(err5.code, "SessionChangeInProgress");
    assert!(err5.message.contains("podding"));

    // Advance clock past podding timer: session change succeeds
    ctx.advance_secs(12);
    let post_pod_ok = rpc(&ctx, &mut victim_sess, "corpRegistry", "SetAccountKey", &[PyRep::Integer(1001)]).await;
    assert!(post_pod_ok.is_ok(), "SetAccountKey must succeed after podding timer expiry");
}

#[tokio::test]
async fn dock_undock_restores_only_shield_and_cap() {
    // parity: feat:navigation.dock-station, feat:navigation.undock
    eve_testkit::attest(&["feat:navigation.dock-station", "feat:navigation.undock"]);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let char_id = 90_000_001i64;
    let ship_id = 100_000_250i64;
    let mod_id = 100_000_251i64;
    let sys_id = 30_000_142u32;
    let station_id = 60_003_760i64;
    let st_pos = ctx.sde.stations.get(&station_id).map(|s| s.position).unwrap_or(DVec3::ZERO);

    let mut dyn_mod = HashMap::new();
    dyn_mod.insert(eve_sde::attr_ids::DAMAGE, 12.5);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(
            ship_id,
            eve_db::InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: eve_db::InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_id,
            eve_db::InventoryItemRecord {
                item_id: mod_id,
                type_id: 486,
                owner_id: char_id,
                location_id: ship_id,
                flag: eve_db::InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                dynamic_attributes: dyn_mod,
                ..Default::default()
            },
        );
    });
    ctx.invalidate_ship_fitting(ship_id);

    let mut sess = crate::common::space_pilot_session(&ctx, 9915, char_id, None, sys_id, Some(587), false);
    crate::common::assert_it_legal_fixture(&ctx, "dock_undock_in_space", &sess, false, 0);

    let sys = ctx.systems.get_or_spawn(sys_id);
    let mut cs = ctx.build_ship_combat_state(char_id, ship_id, 587);
    let max_shield = cs.max_shield_hp;
    let max_armor = cs.max_armor_hp;
    let max_hull = cs.max_structure_hp;
    let damaged_shield = (max_shield * 0.25).max(1.0);
    let damaged_armor = (max_armor * 0.40).max(1.0);
    let damaged_hull = (max_hull * 0.55).max(1.0);
    let drained_cap = (cs.max_capacitor * 0.20).max(1.0);
    cs.shield_hp = damaged_shield;
    cs.armor_hp = damaged_armor;
    cs.structure_hp = damaged_hull;
    cs.capacitor = drained_cap;

    let _ = sys
        .spawn_ball_with_combat(
            Ball {
                id: ship_id,
                type_id: 587,
                position: st_pos + DVec3::new(100.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 350.0,
                inertia: 2.5,
                mass: 1_200_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            cs,
        )
        .await
        .expect("spawn damaged ship near station");

    // 1. Dock: shield and capacitor restore to full, while armor/hull/module damage persist
    rpc(&ctx, &mut sess, "stationSvc", "Dock", &[PyRep::Integer(station_id)])
        .await
        .expect("Dock must succeed");

    let docked_cond = ctx.db.with_snapshot(|s| {
        (
            eve_server::sp6_lifecycle::read_ship_condition_in_snap(s, ship_id).expect("persisted condition"),
            s.items[&mod_id].dynamic_attributes.get(&eve_sde::attr_ids::DAMAGE).copied().unwrap_or(0.0),
        )
    });
    assert!((docked_cond.0.shield_hp - max_shield).abs() < 1e-6, "dock must restore shield to max");
    assert!(docked_cond.0.shield_hp > damaged_shield, "shield must not retain pre-dock damage");
    assert!(docked_cond.0.capacitor.is_none(), "dock must reset capacitor deficit (None = full)");
    assert!((docked_cond.0.armor_hp - damaged_armor).abs() < 1e-6, "dock must preserve armor damage");
    assert!((docked_cond.0.hull_hp - damaged_hull).abs() < 1e-6, "dock must preserve hull damage");
    assert!((docked_cond.1 - 12.5).abs() < 1e-6, "dock must preserve module overheat damage");

    // 2. Undock after session change timer -> live ship has full shield + cap, persisted armor/hull/module damage
    ctx.advance_secs(12);
    rpc(&ctx, &mut sess, "stationSvc", "Undock", &[])
        .await
        .expect("Undock must succeed");

    let undock_cs = sys.get_combat_state(ship_id).await.unwrap().expect("undocked CombatState");
    assert!((undock_cs.shield_hp - undock_cs.max_shield_hp).abs() < 1e-6, "undock shield must be full");
    assert!((undock_cs.capacitor - undock_cs.max_capacitor).abs() < 1e-6, "undock capacitor must be full");
    assert!((undock_cs.armor_hp - damaged_armor).abs() < 1e-6, "armor damage must persist across undock");
    assert!(undock_cs.armor_hp < undock_cs.max_armor_hp);
    assert!((undock_cs.structure_hp - damaged_hull).abs() < 1e-6, "hull damage must persist across undock");
    assert!(undock_cs.structure_hp < undock_cs.max_structure_hp);

    let fit = ctx.fit(char_id, ship_id).expect("fit after undock");
    assert!(
        (fit.modules[&mod_id].damage_hp - 12.5).abs() < 1e-6,
        "module damage must persist across dock and undock"
    );
}
