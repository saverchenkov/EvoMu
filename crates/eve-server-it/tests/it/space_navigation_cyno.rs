//! Integration tests for `S-2` (Carrier Fighter Squadrons & `fighterMgr`)
//! and `S-3` (Pharolux Cyno Beacon & `structureCynoBeaconMgr`).

use crate::common;

use eve_db::types::{InventoryFlag, InventoryItemRecord, UpwellStructureRecord};
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use eve_server::services::fighter_test_helpers;
use glam::DVec3;
use std::collections::HashMap;

#[tokio::test]
async fn test_s2_fighter_manager_load_launch_recall_movement_abilities_abandon() {
    // parity: plan:S-2
    // parity: feat:drones.fighter-load-tubes, feat:drones.fighter-launch-recall, feat:drones.fighter-movement, feat:drones.fighter-abilities, feat:drones.fighter-abandon, rpc:charUnboundMgr.SelectCharacterID, rpc:fighterMgr.CmdAbandonFighter, rpc:fighterMgr.CmdActivateAbilitySlots, rpc:fighterMgr.CmdDeactivateAbilitySlots, rpc:fighterMgr.ExecuteMovementCommandOnFighters, rpc:fighterMgr.GetFightersForShip, rpc:fighterMgr.LaunchFightersFromTubes, rpc:fighterMgr.LoadFightersToTube, rpc:fighterMgr.RecallFightersToTubes, rpc:fighterMgr.UnloadTubeToFighterBay
    eve_testkit::attest(&["plan:S-2", "feat:drones.fighter-load-tubes", "feat:drones.fighter-launch-recall", "feat:drones.fighter-movement", "feat:drones.fighter-abilities", "feat:drones.fighter-abandon"]);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let kw = HashMap::new();
    let mut sess = SessionState::new(2004);
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(90_000_001)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID");

    let ship_id = 100_000_001;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ship) = snap.items.get_mut(&ship_id) {
            ship.type_id = 23911; // Thanatos (Carrier with 4 fighter tubes)
        }
    });

    let fighter1_item_id = 70_000_001;
    let fighter2_item_id = 70_000_002;
    let fighter3_item_id = 70_000_003;
    ctx.db.with_mut_snapshot(|snap| {
        for (fid, ftype, qty) in [
            (fighter1_item_id, 23057, 15), // Dragonfly I (Light Fighter, max size 6)
            (fighter2_item_id, 23059, 6),  // Firbolg I (Light Fighter, max size 6)
            (fighter3_item_id, 40362, 3),  // Ametat I (Heavy Fighter with ability 7)
        ] {
            snap.items.insert(
                fid,
                InventoryItemRecord {
                    item_id: fid,
                    type_id: ftype,
                    owner_id: 90_000_001,
                    location_id: ship_id,
                    flag: InventoryFlag::FighterBay,
                    quantity: qty,
                    singleton: true,
                    version: 1,
                    dynamic_attributes: HashMap::new(),
                    source_mutaplasmid_id: None,
                    insured_payout_isk: 0.0,
                    is_blueprint_copy: false,
                    blueprint_runs_remaining: None,
                },
            );
        }
    });

    // 1. GetFightersForShip: verify 3-tuple `(fightersInTubes, fightersInSpace, abilityStates)`
    let list_res = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "GetFightersForShip",
            &[PyRep::Integer(ship_id)],
            &kw,
            None,
        )
        .await
        .expect("GetFightersForShip");
    let PyRep::Tuple(ftr_tuple) = list_res else {
        panic!("Expected 3-tuple from GetFightersForShip");
    };
    assert_eq!(ftr_tuple.len(), 3);
    assert_eq!(ftr_tuple[0], PyRep::List(Vec::new()));
    assert_eq!(ftr_tuple[1], PyRep::List(Vec::new()));
    assert_eq!(ftr_tuple[2], PyRep::Dict(Vec::new()));

    // 2. Load fighter tubes (feat:drones.fighter-load-tubes)
    let err_invalid_tube = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "LoadFightersToTube",
            &[PyRep::Integer(99), PyRep::Integer(fighter1_item_id)],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err_invalid_tube.code, "InvalidFighterTube");

    let load_res1 = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "LoadFightersToTube",
            &[PyRep::Integer(0), PyRep::Integer(fighter1_item_id)],
            &kw,
            None,
        )
        .await
        .expect("Load tube 0");
    let PyRep::KeyVal(kv1) = load_res1 else {
        panic!("Expected KeyVal from LoadFightersToTube");
    };
    assert_eq!(
        kv1.get("fighterID").unwrap().as_i64().unwrap(),
        fighter1_item_id
    );
    assert_eq!(
        ctx.db.with_snapshot(|snap| snap.items[&fighter1_item_id].quantity),
        6,
        "Must clamp loaded item quantity to max squadron size 6"
    );
    let remaining_in_bay: i32 = ctx.db.with_snapshot(|snap| {
        snap.items
            .values()
            .filter(|i| {
                i.location_id == ship_id
                    && i.flag == InventoryFlag::FighterBay
                    && i.type_id == 23057
                    && i.item_id != fighter1_item_id
            })
            .map(|i| i.quantity)
            .sum()
    });
    assert_eq!(
        remaining_in_bay, 9,
        "Excess fighters must remain in bay as split stack"
    );

    let err_already_loaded = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "LoadFightersToTube",
            &[PyRep::Integer(1), PyRep::Integer(fighter1_item_id)],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err_already_loaded.code, "FighterAlreadyLoaded");

    let load_res2 = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "LoadFightersToTube",
            &[PyRep::Integer(1), PyRep::Integer(fighter2_item_id)],
            &kw,
            None,
        )
        .await
        .expect("Load tube 1");
    assert!(matches!(load_res2, PyRep::KeyVal(_)));

    let load_res3 = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "LoadFightersToTube",
            &[PyRep::Integer(2), PyRep::Integer(fighter3_item_id)],
            &kw,
            None,
        )
        .await
        .expect("Load tube 2");
    assert!(matches!(load_res3, PyRep::KeyVal(_)));

    // 3. Undock and launch fighters into space (feat:drones.fighter-launch-recall)
    ctx.dispatch_rpc(&mut sess, "stationSvc", None, "Undock", &[], &kw, None)
        .await
        .expect("Undock");

    let err_empty_tube = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "LaunchFightersFromTubes",
            &[PyRep::List(vec![PyRep::Integer(3)])],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err_empty_tube.code, "EmptyFighterTube");

    let launch_res = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "LaunchFightersFromTubes",
            &[PyRep::List(vec![
                PyRep::Integer(0),
                PyRep::Integer(1),
                PyRep::Integer(2),
            ])],
            &kw,
            None,
        )
        .await
        .expect("Launch fighters");
    let PyRep::List(launched_balls) = launch_res else {
        panic!("Expected List from LaunchFightersFromTubes");
    };
    assert_eq!(launched_balls.len(), 3, "All 3 loaded tubes must launch");
    let f1_ball_id = launched_balls[0].as_i64().unwrap();
    let f2_ball_id = launched_balls[1].as_i64().unwrap();
    let f3_ball_id = launched_balls[2].as_i64().unwrap();

    let sys_id = 30_000_142;
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    assert!(
        sys_handle.get_ball_snapshot(f1_ball_id).await.unwrap().is_some(),
        "Fighter 1 must exist as ball in ballpark"
    );

    let err_already_launched = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "LaunchFightersFromTubes",
            &[PyRep::List(vec![PyRep::Integer(0)])],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err_already_launched.code, "FighterAlreadyLaunched");

    let err_unload_launched = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "UnloadTubeToFighterBay",
            &[PyRep::Integer(0)],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err_unload_launched.code, "FighterAlreadyLaunched");

    // 4. Fighter Movement (feat:drones.fighter-movement)
    let (_, f1_before_move) = sys_handle.get_ball_snapshot(f1_ball_id).await.unwrap().unwrap();
    let move_res = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "ExecuteMovementCommandOnFighters",
            &[
                PyRep::List(vec![PyRep::Integer(f1_ball_id)]),
                PyRep::String("GOTO_POINT".into()),
                PyRep::Real(10_000.0),
                PyRep::Real(0.0),
                PyRep::Real(0.0),
            ],
            &kw,
            None,
        )
        .await
        .expect("ExecuteMovementCommandOnFighters GOTO_POINT");
    assert!(matches!(move_res, PyRep::Bool(true)));

    let orbit_res = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "ExecuteMovementCommandOnFighters",
            &[
                PyRep::List(vec![PyRep::Integer(f2_ball_id)]),
                PyRep::String("ORBIT".into()),
                PyRep::Integer(ship_id),
                PyRep::Real(2_000.0),
            ],
            &kw,
            None,
        )
        .await
        .expect("ExecuteMovementCommandOnFighters ORBIT");
    assert!(matches!(orbit_res, PyRep::Bool(true)));

    for _ in 0..3 {
        sys_handle.step_manual(1.0).await.expect("step fighter movement");
    }
    let (_, f1_after_goto) = sys_handle.get_ball_snapshot(f1_ball_id).await.unwrap().unwrap();
    assert!(
        matches!(f1_after_goto.mode, MovementMode::GotoDirection { .. }),
        "GOTO_POINT must set fighter ball mode to GotoDirection"
    );
    assert!(
        f1_after_goto.position.x > f1_before_move.position.x + 100.0
            && f1_after_goto.velocity.x > 0.0,
        "GOTO_POINT(+X) must advance fighter ball position along +X across ticks"
    );

    let (_, f2_after_orbit) = sys_handle.get_ball_snapshot(f2_ball_id).await.unwrap().unwrap();
    assert_eq!(
        f2_after_orbit.mode,
        MovementMode::Orbit {
            target_id: ship_id,
            range: 2_000.0,
        },
        "ORBIT must set fighter ball mode to Orbit(ship_id, 2000.0)"
    );
    assert!(
        f2_after_orbit.velocity.length() > 0.0,
        "Orbiting fighter ball must have non-zero orbital velocity after ballpark ticks"
    );

    let (_, ship_ball_now) = sys_handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    let dist_f1_before_approach = f1_after_goto.position.distance(ship_ball_now.position);
    let approach_res = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "ExecuteMovementCommandOnFighters",
            &[
                PyRep::List(vec![PyRep::Integer(f1_ball_id)]),
                PyRep::String("APPROACH".into()),
                PyRep::Integer(ship_id),
                PyRep::Real(500.0),
            ],
            &kw,
            None,
        )
        .await
        .expect("ExecuteMovementCommandOnFighters APPROACH");
    assert!(matches!(approach_res, PyRep::Bool(true)));
    for _ in 0..3 {
        sys_handle.step_manual(1.0).await.expect("step fighter approach");
    }
    let (_, f1_after_approach) = sys_handle.get_ball_snapshot(f1_ball_id).await.unwrap().unwrap();
    assert_eq!(
        f1_after_approach.mode,
        MovementMode::Follow {
            target_id: ship_id,
            range: 500.0,
        },
        "APPROACH must set fighter ball mode to Follow(ship_id, 500.0)"
    );
    assert!(
        f1_after_approach.position.distance(ship_ball_now.position) < dist_f1_before_approach,
        "APPROACH must move fighter ball closer to target ship across ticks"
    );

    // Test MWD and MJD movement commands via ExecuteMovementCommandOnFighters (feat:drones.fighter-movement)
    let f2_base_vmax = f2_after_orbit.max_velocity;
    let mwd_cmd_res = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "ExecuteMovementCommandOnFighters",
            &[
                PyRep::List(vec![PyRep::Integer(f2_ball_id)]),
                PyRep::String("MWD".into()),
            ],
            &kw,
            None,
        )
        .await
        .expect("ExecuteMovementCommandOnFighters MWD");
    assert_eq!(mwd_cmd_res, PyRep::Bool(true));
    assert!(fighter_test_helpers::active_fighter(&ctx, f2_ball_id).unwrap().mwd_active);
    let (_, f2_after_mwd) = sys_handle.get_ball_snapshot(f2_ball_id).await.unwrap().unwrap();
    assert!(
        f2_after_mwd.max_velocity > f2_base_vmax * 4.0,
        "ExecuteMovementCommandOnFighters MWD must boost fighter max_velocity: {} vs {}",
        f2_after_mwd.max_velocity,
        f2_base_vmax
    );

    let (_, mut f3_before_mjd) = sys_handle.get_ball_snapshot(f3_ball_id).await.unwrap().unwrap();
    f3_before_mjd.mode = MovementMode::GotoDirection { direction: DVec3::X };
    let f3_start_pos = f3_before_mjd.position;
    sys_handle.spawn_ball(f3_before_mjd).await.unwrap();
    let mjd_cmd_res = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "ExecuteMovementCommandOnFighters",
            &[
                PyRep::List(vec![PyRep::Integer(f3_ball_id)]),
                PyRep::String("MJD".into()),
            ],
            &kw,
            None,
        )
        .await
        .expect("ExecuteMovementCommandOnFighters MJD");
    assert_eq!(mjd_cmd_res, PyRep::Bool(true));
    let (_, f3_after_mjd) = sys_handle.get_ball_snapshot(f3_ball_id).await.unwrap().unwrap();
    assert!(
        (f3_after_mjd.position.distance(f3_start_pos) - 100_000.0).abs() < 1.0,
        "ExecuteMovementCommandOnFighters MJD must jump Heavy Fighter 100,000 m along heading"
    );

    // 5. Fighter Abilities (feat:drones.fighter-abilities)
    let (_, f1_ball) = sys_handle
        .get_ball_snapshot(f1_ball_id)
        .await
        .unwrap()
        .unwrap();
    let dummy_target_id = 99_001;
    let dummy_ball = Ball {
        id: dummy_target_id,
        type_id: 282,
        position: f1_ball.position + DVec3::new(1_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 0.0,
        inertia: 1.0,
        mass: 1_000.0,
        radius: 10.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    let mut dummy_cs = ctx.build_type_combat_state(282);
    dummy_cs.max_shield_hp = 50_000.0;
    dummy_cs.shield_hp = 50_000.0;
    dummy_cs.max_armor_hp = 50_000.0;
    dummy_cs.armor_hp = 50_000.0;
    dummy_cs.max_structure_hp = 50_000.0;
    dummy_cs.structure_hp = 50_000.0;
    sys_handle
        .spawn_ball_with_combat(dummy_ball, dummy_cs)
        .await
        .expect("spawn dummy");
    sys_handle
        .add_target_lock(
            ship_id,
            eve_destiny::TargetLock {
                target_id: dummy_target_id,
                lock_time_ms: 1_000.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: Some(100_000.0),
            },
        )
        .await
        .expect("lock dummy target");

    let mut sess_other = SessionState::new(2005);
    sess_other.user_id = Some(1002);
    sess_other.character_id = Some(90_000_999);
    sess_other.solar_system_id = Some(sys_id);
    sess_other.ship_id = Some(100_000_999);
    let err_not_owned = ctx
        .dispatch_rpc(
            &mut sess_other,
            "fighterMgr",
            None,
            "CmdActivateAbilitySlots",
            &[
                PyRep::List(vec![PyRep::Integer(f1_ball_id)]),
                PyRep::Integer(0),
                PyRep::Integer(dummy_target_id),
            ],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err_not_owned.code, "FighterNotOwned");

    let far_target_id = 99_002;
    let far_ball = Ball {
        id: far_target_id,
        type_id: 282,
        position: f1_ball.position + DVec3::new(200_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 0.0,
        inertia: 1.0,
        mass: 1_000.0,
        radius: 10.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    sys_handle
        .spawn_ball_with_combat(far_ball, ctx.build_type_combat_state(282))
        .await
        .expect("spawn far dummy");
    sys_handle
        .add_target_lock(
            ship_id,
            eve_destiny::TargetLock {
                target_id: far_target_id,
                lock_time_ms: 1_000.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: Some(300_000.0),
            },
        )
        .await
        .expect("lock far dummy target");
    let err_out_of_range = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "CmdActivateAbilitySlots",
            &[
                PyRep::List(vec![PyRep::Integer(f1_ball_id)]),
                PyRep::Integer(0),
                PyRep::Integer(far_target_id),
            ],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err_out_of_range.code, "TargetOutOfRange");

    let sec_before_npc = ctx.db.with_snapshot(|s| s.characters[&90_000_001].security_status);
    let cs_before = sys_handle.get_combat_state(dummy_target_id).await.unwrap().unwrap();
    let ability_res = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "CmdActivateAbilitySlots",
            &[
                PyRep::List(vec![PyRep::Integer(f1_ball_id)]),
                PyRep::Integer(0),
                PyRep::Integer(dummy_target_id),
            ],
            &kw,
            None,
        )
        .await
        .expect("CmdActivateAbilitySlots Slot 0");
    assert!(matches!(ability_res, PyRep::KeyVal(_)));
    let cs_after = sys_handle.get_combat_state(dummy_target_id).await.unwrap().unwrap();
    assert!(
        cs_after.shield_hp < cs_before.shield_hp,
        "Fighter slot 0 attack must deal damage to target"
    );

    let now_npc = ctx.now_unix();
    {
        let cw = ctx.crimewatch.read().unwrap();
        let att_st = cw.states.get(&90_000_001).expect("attacker crimewatch state");
        assert!(att_st.is_weapon_timer_active(now_npc));
        assert!(!att_st.is_criminal(now_npc));
        assert!(!att_st.is_suspect(now_npc));
        assert!(att_st.pending_concord_arrival.is_none());
    }
    let sec_after_npc = ctx.db.with_snapshot(|s| s.characters[&90_000_001].security_status);
    assert_eq!(sec_after_npc, sec_before_npc);

    let err_cooldown = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "CmdActivateAbilitySlots",
            &[
                PyRep::List(vec![PyRep::Integer(f1_ball_id)]),
                PyRep::Integer(0),
                PyRep::Integer(dummy_target_id),
            ],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err_cooldown.code, "AbilityOnCooldown");

    let (_, f1_before_mwd_ab) = sys_handle.get_ball_snapshot(f1_ball_id).await.unwrap().unwrap();
    let f1_base_vmax = f1_before_mwd_ab.max_velocity;
    let mwd_res = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "CmdActivateAbilitySlots",
            &[PyRep::List(vec![PyRep::Integer(f1_ball_id)]), PyRep::Integer(1)],
            &kw,
            None,
        )
        .await
        .expect("CmdActivateAbilitySlots Slot 1 MWD");
    assert!(matches!(mwd_res, PyRep::KeyVal(_)));
    assert!(fighter_test_helpers::active_fighter(&ctx, f1_ball_id).unwrap().mwd_active);
    let (_, f1_with_mwd_ab) = sys_handle.get_ball_snapshot(f1_ball_id).await.unwrap().unwrap();
    assert!(f1_with_mwd_ab.max_velocity > f1_base_vmax * 4.0);

    let deact_mwd_res = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "CmdDeactivateAbilitySlots",
            &[PyRep::List(vec![PyRep::Integer(f1_ball_id)]), PyRep::Integer(1)],
            &kw,
            None,
        )
        .await
        .expect("CmdDeactivateAbilitySlots Slot 1 MWD");
    let PyRep::KeyVal(deact_kv) = deact_mwd_res else {
        panic!("Expected KeyVal from CmdDeactivateAbilitySlots");
    };
    assert_eq!(deact_kv.get("deactivated"), Some(&PyRep::Bool(true)));
    assert!(!fighter_test_helpers::active_fighter(&ctx, f1_ball_id).unwrap().mwd_active);
    let (_, f1_after_deact_mwd) = sys_handle.get_ball_snapshot(f1_ball_id).await.unwrap().unwrap();
    assert!((f1_after_deact_mwd.max_velocity - f1_base_vmax).abs() < 1e-3);

    let cs_before_salvo = sys_handle.get_combat_state(dummy_target_id).await.unwrap().unwrap();
    let salvo_res = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "CmdActivateAbilitySlots",
            &[
                PyRep::List(vec![PyRep::Integer(f1_ball_id)]),
                PyRep::Integer(2),
                PyRep::Integer(dummy_target_id),
            ],
            &kw,
            None,
        )
        .await
        .expect("CmdActivateAbilitySlots Slot 2 Micromissile Salvo");
    let PyRep::KeyVal(salvo_kv) = salvo_res else {
        panic!("Expected KeyVal from Slot 2 Micromissile Salvo");
    };
    let salvo_charges = salvo_kv.get("chargeCount").unwrap().as_i64().unwrap();
    let salvo_rem = salvo_kv.get("remainingCharges").unwrap().as_i64().unwrap();
    assert!(salvo_charges > 0 && salvo_rem == salvo_charges - 1);
    let cs_after_salvo = sys_handle.get_combat_state(dummy_target_id).await.unwrap().unwrap();
    assert!(cs_after_salvo.shield_hp < cs_before_salvo.shield_hp);

    for (idx, (sup_type_id, expected_ability_id)) in
        [(40345_u32, 12_i64), (40346_u32, 10_i64), (40347_u32, 2_i64)]
            .into_iter()
            .enumerate()
    {
        let sup_ball_id = 98_500 + idx as i64;
        let sup_item_id = 70_500 + idx as i64;
        sys_handle
            .spawn_ball_with_combat(
                Ball {
                    id: sup_ball_id,
                    type_id: sup_type_id,
                    position: f1_ball.position + DVec3::new(500.0, 0.0, 0.0),
                    velocity: DVec3::ZERO,
                    max_velocity: 2_500.0,
                    inertia: 0.5,
                    mass: 20_000.0,
                    radius: 20.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                },
                ctx.build_type_combat_state(sup_type_id),
            )
            .await
            .expect("spawn support fighter ball");
        fighter_test_helpers::insert_active_fighter(
            &ctx,
            sup_ball_id,
            eve_server::router::ActiveFighterSquadron {
                ball_id: sup_ball_id,
                item_id: sup_item_id,
                type_id: sup_type_id,
                owner_char_id: 90_000_001,
                parent_ship_id: ship_id,
                tube_index: 3,
                squadron_size: 3,
                target_id: None,
                is_abandoned: false,
                mwd_active: false,
            },
        );
        if expected_ability_id == 12 {
            sys_handle
                .add_target_lock(
                    dummy_target_id,
                    eve_destiny::TargetLock {
                        target_id: ship_id,
                        lock_time_ms: 1_000.0,
                        remaining_lock_ms: 0.0,
                        locked: true,
                        max_range_m: Some(50_000.0),
                    },
                )
                .await
                .unwrap();
        } else if expected_ability_id == 2 {
            let _ = sys_handle.set_speed_fraction(dummy_target_id, 1.0).await;
        }
        let sup_res = ctx
            .dispatch_rpc(
                &mut sess,
                "fighterMgr",
                None,
                "CmdActivateAbilitySlots",
                &[
                    PyRep::List(vec![PyRep::Integer(sup_ball_id)]),
                    PyRep::Integer(0),
                    PyRep::Integer(dummy_target_id),
                ],
                &kw,
                None,
            )
            .await
            .expect("CmdActivateAbilitySlots support fighter EWAR");
        let PyRep::KeyVal(sup_kv) = sup_res else {
            panic!("Expected KeyVal from support fighter ability");
        };
        assert_eq!(
            sup_kv.get("abilityID").unwrap().as_i64().unwrap(),
            expected_ability_id
        );
        if expected_ability_id == 12 {
            assert!(
                sys_handle.get_target_locks(dummy_target_id).await.unwrap().is_empty(),
                "Scarab I ECM ability (12) must break target locks on dummy_target_id"
            );
        } else if expected_ability_id == 10 {
            let scram_cs = sys_handle.get_combat_state(dummy_target_id).await.unwrap().unwrap();
            assert!(
                scram_cs.warp_scramble_strength >= 3,
                "Siren I Warp Disruption ability (10) must apply warp scramble points"
            );
        } else if expected_ability_id == 2 {
            let (_, webbed_b) = sys_handle.get_ball_snapshot(dummy_target_id).await.unwrap().unwrap();
            assert!(
                webbed_b.speed_fraction < 1.0,
                "Dromi I Web ability (2) must reduce target speed_fraction"
            );
        }
        fighter_test_helpers::remove_active_fighter(&ctx, sup_ball_id);
        let _ = sys_handle.remove_ball(sup_ball_id).await;
    }

    let err_highsec = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "CmdActivateAbilitySlots",
            &[PyRep::List(vec![PyRep::Integer(f3_ball_id)]), PyRep::Integer(2)],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err_highsec.code, "AbilityDisallowedInHighSec");

    let f3_sq = fighter_test_helpers::active_fighter(&ctx, f3_ball_id).expect("f3 active");
    let lowsec_sys = 30_000_012;
    let lowsec_handle = ctx.systems.get_or_spawn(lowsec_sys);
    let (_, f3_ball) = sys_handle
        .get_ball_snapshot(f3_ball_id)
        .await
        .unwrap()
        .unwrap();
    let _ = lowsec_handle
        .spawn_ball_with_combat(f3_ball.clone(), ctx.build_type_combat_state(40362))
        .await;
    fighter_test_helpers::insert_active_fighter_in_system(&ctx, lowsec_sys, f3_ball_id, f3_sq.clone());
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&90_000_001).unwrap().solar_system_id = lowsec_sys;
    });
    sess.solar_system_id = Some(lowsec_sys);
    let err_lowsec = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "CmdActivateAbilitySlots",
            &[PyRep::List(vec![PyRep::Integer(f3_ball_id)]), PyRep::Integer(2)],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err_lowsec.code, "AbilityDisallowedInLowSec");

    let nullsec_sys = 30_002_904;
    let nullsec_handle = ctx.systems.get_or_spawn(nullsec_sys);
    let _ = nullsec_handle
        .spawn_ball_with_combat(f3_ball.clone(), ctx.build_type_combat_state(40362))
        .await;
    fighter_test_helpers::insert_active_fighter_in_system(&ctx, nullsec_sys, f3_ball_id, f3_sq);
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&90_000_001).unwrap().solar_system_id = nullsec_sys;
    });
    sess.solar_system_id = Some(nullsec_sys);
    let bomb_res = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "CmdActivateAbilitySlots",
            &[PyRep::List(vec![PyRep::Integer(f3_ball_id)]), PyRep::Integer(2)],
            &kw,
            None,
        )
        .await
        .expect("Ametat I Slot 2 Bomb must succeed in null-sec");
    let PyRep::KeyVal(bomb_kv) = bomb_res else {
        panic!("Expected KeyVal from Ametat I Slot 2 Bomb");
    };
    assert_eq!(bomb_kv.get("abilityID").unwrap().as_i64().unwrap(), 7);
    let bomb_charges = bomb_kv.get("chargeCount").unwrap().as_i64().unwrap();
    let bomb_rem = bomb_kv.get("remainingCharges").unwrap().as_i64().unwrap();
    assert!(bomb_charges > 0 && bomb_rem == bomb_charges - 1);

    // Exhaust remaining bomb charges and verify OutOfCharges
    for _ in 0..bomb_rem {
        ctx.advance_secs(120);
        ctx.dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "CmdActivateAbilitySlots",
            &[PyRep::List(vec![PyRep::Integer(f3_ball_id)]), PyRep::Integer(2)],
            &kw,
            None,
        )
        .await
        .expect("Consume remaining bomb charge");
    }
    ctx.advance_secs(120);
    let err_empty_bomb = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "CmdActivateAbilitySlots",
            &[PyRep::List(vec![PyRep::Integer(f3_ball_id)]), PyRep::Integer(2)],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err_empty_bomb.code, "OutOfCharges");

    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&90_000_001).unwrap().solar_system_id = sys_id;
    });
    sess.solar_system_id = Some(sys_id);

    let victim_char_id = 90_000_002;
    let victim_ship_id = 100_000_002;
    ctx.db.with_mut_snapshot(|snap| {
        let mut vic_ch = snap.characters[&90_000_001].clone();
        vic_ch.character_id = victim_char_id;
        vic_ch.name = "Victim Pilot".to_string();
        vic_ch.security_status = 5.0;
        vic_ch.active_ship_id = victim_ship_id;
        snap.characters.insert(victim_char_id, vic_ch);
        snap.items.insert(
            victim_ship_id,
            InventoryItemRecord {
                item_id: victim_ship_id,
                type_id: 587,
                owner_id: victim_char_id,
                location_id: 60003760,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                dynamic_attributes: HashMap::new(),
                source_mutaplasmid_id: None,
                insured_payout_isk: 0.0,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
            },
        );
    });
    let (_, f2_ball) = sys_handle
        .get_ball_snapshot(f2_ball_id)
        .await
        .unwrap()
        .unwrap();
    let victim_ball = Ball {
        id: victim_ship_id,
        type_id: 587,
        position: f2_ball.position + DVec3::new(1_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 0.0,
        inertia: 1.0,
        mass: 1_000.0,
        radius: 30.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    sys_handle
        .spawn_ball_with_combat(victim_ball, ctx.build_type_combat_state(587))
        .await
        .expect("spawn victim ship");
    sys_handle
        .add_target_lock(
            ship_id,
            eve_destiny::TargetLock {
                target_id: victim_ship_id,
                lock_time_ms: 1_000.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: Some(100_000.0),
            },
        )
        .await
        .expect("lock victim ship");

    let sec_before = ctx.db.with_snapshot(|s| s.characters[&90_000_001].security_status);
    let pvp_res = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "CmdActivateAbilitySlots",
            &[
                PyRep::List(vec![PyRep::Integer(f2_ball_id)]),
                PyRep::Integer(0),
                PyRep::Integer(victim_ship_id),
            ],
            &kw,
            None,
        )
        .await
        .expect("CmdActivateAbilitySlots Slot 0 PvP attack");
    assert!(matches!(pvp_res, PyRep::KeyVal(_)));

    let now = ctx.now_unix();
    {
        let cw = ctx.crimewatch.read().unwrap();
        let att_st = cw.states.get(&90_000_001).expect("attacker crimewatch state");
        assert!(att_st.is_weapon_timer_active(now));
        assert!(att_st.is_criminal(now));
        assert!(att_st.pending_concord_arrival.is_some());
        assert!(
            cw.aggression_mgr
                .is_aggressor_against(90_000_001, victim_char_id, now)
        );
    }
    let sec_after = ctx.db.with_snapshot(|s| s.characters[&90_000_001].security_status);
    assert!(sec_after < sec_before);

    // 6. Abandon fighters (feat:drones.fighter-abandon)
    let abandon_res = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "CmdAbandonFighter",
            &[PyRep::Integer(f1_ball_id)],
            &kw,
            None,
        )
        .await
        .expect("CmdAbandonFighter");
    let PyRep::List(ab_list) = abandon_res else {
        panic!("Expected List from CmdAbandonFighter");
    };
    assert!(!ab_list.is_empty());
    assert!(fighter_test_helpers::active_fighter(&ctx, f1_ball_id).unwrap().is_abandoned);

    let err_load_abandoned = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "LoadFightersToTube",
            &[PyRep::Integer(0), PyRep::Integer(fighter1_item_id)],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err_load_abandoned.code, "ItemNotInFighterBay");

    // 7. Recall fighters (feat:drones.fighter-launch-recall)
    let err_recall_oor = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "RecallFightersToTubes",
            &[PyRep::List(vec![
                PyRep::Integer(f2_ball_id),
                PyRep::Integer(f3_ball_id),
            ])],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err_recall_oor.code, "FighterOutOfRange");

    let (_, ship_recall_ball) = sys_handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    let recall_pos =
        ship_recall_ball.position + DVec3::new(ship_recall_ball.radius + 500.0, 0.0, 0.0);
    let _ = sys_handle.set_ball_position(f2_ball_id, recall_pos).await;
    let _ = sys_handle.set_ball_position(f3_ball_id, recall_pos).await;

    let recall_res = ctx
        .dispatch_rpc(
            &mut sess,
            "fighterMgr",
            None,
            "RecallFightersToTubes",
            &[PyRep::List(vec![
                PyRep::Integer(f2_ball_id),
                PyRep::Integer(f3_ball_id),
            ])],
            &kw,
            None,
        )
        .await
        .expect("RecallFightersToTubes");
    let PyRep::List(rec_list) = recall_res else {
        panic!("Expected List from RecallFightersToTubes");
    };
    assert_eq!(rec_list.len(), 2);
    assert!(sys_handle.get_ball_snapshot(f2_ball_id).await.unwrap().is_none());
    assert!(fighter_test_helpers::has_fighter_tube_load(&ctx, ship_id, 1));
    assert!(fighter_test_helpers::has_fighter_tube_load(&ctx, ship_id, 2));
}

#[tokio::test]
async fn test_s3_pharolux_cyno_beacon_jump_bridge_and_group_jump() {
    // parity: plan:S-3
    // parity: feat:navigation.pharolux-beacon, rpc:charUnboundMgr.SelectCharacterID, rpc:structureCynoBeaconMgr.CmdBridgeToStructureBeacon, rpc:structureCynoBeaconMgr.CmdGroupJumpToStructureBeacon, rpc:structureCynoBeaconMgr.CmdJumpToStructureBeacon
    eve_testkit::attest(&["plan:S-3", "feat:navigation.pharolux-beacon"]);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let kw = HashMap::new();
    let mut sess = SessionState::new(2005);
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(90_000_001)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID");

    let ship_id = 100_000_001;
    let pilot_corp_id = sess.corporation_id.unwrap();
    let dest_sys_id = 30_000_204;
    let beacon_struct_id = 1_040_000_000_200_i64;
    let beacon_pos = DVec3::new(450_000.0, 0.0, 0.0);

    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            beacon_struct_id,
            UpwellStructureRecord {
                structure_id: beacon_struct_id,
                type_id: 35840, // Pharolux Cyno Beacon
                solar_system_id: dest_sys_id,
                owner_corp_id: pilot_corp_id,
                name: "Ohkunen Pharolux Beacon".into(),
                position: beacon_pos.to_array(),
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 50,
                shield_hp: 50_000.0,
                armor_hp: 50_000.0,
                hull_hp: 50_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0, self_destruct_at_unix: None,
            },
        );
        snap.items.insert(
            88_000_001,
            InventoryItemRecord {
                item_id: 88_000_001,
                type_id: 16274, // Helium Isotopes
                owner_id: 90_000_001,
                location_id: ship_id,
                flag: InventoryFlag::SpecializedFuelBay,
                quantity: 20_000,
                singleton: false,
                version: 1,
                dynamic_attributes: HashMap::new(),
                source_mutaplasmid_id: None,
                insured_payout_isk: 0.0,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
            },
        );
    });

    // Jump drives are SDE-driven: make the hull a real Archon (canJump, Helium Isotopes, 3.5 LY base range)
    // and train Jump Drive Calibration V so Ohkunen (4.80 LY) is in range.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ship) = snap.items.get_mut(&ship_id) {
            ship.type_id = 23757;
        }
        snap.skills.entry(90_000_001).or_default().insert(
            21611,
            eve_db::TrainedSkillRecord {
                type_id: 21611,
                level: 5,
                skill_points: 256_000.0,
            },
        );
    });
    ctx.invalidate_ship_fitting(ship_id);

    let fleet_beacons = ctx
        .dispatch_rpc(
            &mut sess,
            "structureCynoBeaconMgr",
            None,
            "GetMyAccessibleOnlineCynoBeaconStructures",
            &[],
            &kw,
            None,
        )
        .await
        .expect("GetMyAccessibleOnlineCynoBeaconStructures");
    let PyRep::List(blist) = fleet_beacons else {
        panic!("Expected List from GetMyAccessibleOnlineCynoBeaconStructures");
    };
    assert!(blist.iter().any(|b| {
        matches!(b, PyRep::KeyVal(d) if d.get("structureID").and_then(|v| v.as_i64()) == Some(beacon_struct_id))
    }));

    ctx.dispatch_rpc(&mut sess, "stationSvc", None, "Undock", &[], &kw, None)
        .await
        .expect("Undock");

    ctx.advance_secs(12);
    let jump_res = ctx
        .dispatch_rpc(
            &mut sess,
            "structureCynoBeaconMgr",
            None,
            "CmdJumpToStructureBeacon",
            &[
                PyRep::Integer(dest_sys_id as i64),
                PyRep::Integer(beacon_struct_id),
            ],
            &kw,
            None,
        )
        .await
        .expect("CmdJumpToStructureBeacon");
    let PyRep::KeyVal(jkv) = jump_res else {
        panic!("Expected KeyVal from CmdJumpToStructureBeacon");
    };
    assert_eq!(
        jkv.get("solarSystemID").unwrap().as_i64().unwrap(),
        dest_sys_id as i64
    );
    assert!(jkv.get("jumpFatigueMinutes").unwrap().as_f64().unwrap() > 0.0);
    assert!(jkv.get("jumpCooldownMinutes").unwrap().as_f64().unwrap() > 0.0);
    assert_eq!(sess.solar_system_id, Some(dest_sys_id));

    let dest_handle = ctx.systems.get_or_spawn(dest_sys_id);
    let (_, dest_ball) = dest_handle
        .get_ball_snapshot(ship_id)
        .await
        .unwrap()
        .expect("Ship spawned in destination system");
    assert!(dest_ball.position.distance(beacon_pos) <= 10_000.0);

    let rem_fuel = ctx.db.with_snapshot(|snap| {
        snap.items.get(&88_000_001).map(|i| i.quantity).unwrap_or(0)
    });
    assert!(rem_fuel < 10_000);

    // Re-position Archon back to origin Jita for Conduit Group Jump (`CmdGroupJumpToStructureBeacon`),
    // then deploy an Erebus Titan with Jump Portal Generator I for `CmdBridgeToStructureBeacon`.
    ctx.advance_secs(600);
    let wingman_id = 90_000_002i64;
    let wingman_ship_id = 100_000_002i64;
    let jita_handle = ctx.systems.get_or_spawn(30_000_142);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.solar_system_id = 30_000_142;
            ch.jump_cooldown_until_unix = 0;
            ch.jump_fatigue_until_unix = 0;
            ch.jump_fatigue_minutes = 0.0;
        }
        if let Some(ship) = snap.items.get_mut(&ship_id) {
            ship.location_id = 30_000_142;
        }
        if let Some(fuel) = snap.items.get_mut(&88_000_001) {
            fuel.quantity = 50_000;
        }
        let mut wing = snap.characters.get(&90_000_001).cloned().unwrap();
        wing.character_id = wingman_id;
        wing.solar_system_id = 30_000_142;
        wing.active_ship_id = wingman_ship_id;
        snap.characters.insert(wingman_id, wing);
        snap.items.insert(
            wingman_ship_id,
            InventoryItemRecord {
                item_id: wingman_ship_id,
                type_id: 587, // Rifter passenger
                owner_id: wingman_id,
                location_id: 30_000_142,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.fleets.insert(
            910_001,
            eve_db::types::FleetRecord {
                fleet_id: 910_001,
                boss_id: 90_000_001,
                members: vec![90_000_001, wingman_id],
                wings: vec![],
                squads: vec![],
                free_move: true,
                is_registered: false,
                member_details: [(
                    wingman_id,
                    eve_db::types::FleetMemberRecord {
                        character_id: wingman_id,
                        role: eve_db::types::FleetRole::SquadMember,
                        wing_id: None,
                        squad_id: None,
                        takes_fleet_warp: true,
                        accepts_regroup: true,
                        accepts_conduit_jumps: true,
                        job: 0,
                        role_name: String::new(),
                        join_time_unix: 0,
                    },
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            },
        );
    });
    sess.solar_system_id = Some(30_000_142);
    let _ = jita_handle
        .spawn_ball(eve_destiny::Ball {
            id: ship_id,
            type_id: 23757,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 80.0,
            inertia: 0.04,
            mass: 1_230_000_000.0,
            radius: 1_600.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await;
    let _ = jita_handle
        .spawn_ball(eve_destiny::Ball {
            id: wingman_ship_id,
            type_id: 587,
            position: DVec3::new(1_500.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1_000_000.0,
            radius: 30.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await;

    let group_res = ctx
        .dispatch_rpc(
            &mut sess,
            "structureCynoBeaconMgr",
            None,
            "CmdGroupJumpToStructureBeacon",
            &[
                PyRep::Integer(dest_sys_id as i64),
                PyRep::Integer(beacon_struct_id),
            ],
            &kw,
            None,
        )
        .await
        .expect("CmdGroupJumpToStructureBeacon");
    let PyRep::KeyVal(g_kv) = group_res else {
        panic!("Expected KeyVal from CmdGroupJumpToStructureBeacon");
    };
    assert_eq!(g_kv.get("groupJumpActive").unwrap(), &PyRep::Bool(true));
    assert_eq!(g_kv.get("jumpedCount").unwrap(), &PyRep::Integer(2));
    assert_eq!(sess.solar_system_id, Some(dest_sys_id));
    assert_eq!(
        ctx.db.with_snapshot(|s| s.characters.get(&wingman_id).map(|c| c.solar_system_id)),
        Some(dest_sys_id),
        "Conduit jump to Pharolux must relocate eligible fleetmates too"
    );

    // Bridge to Pharolux using an Erebus (671) fitted with Jump Portal Generator I (23953) & Strontium (16275).
    ctx.advance_secs(600);
    let titan_ship_id = 100_000_003i64;
    let portal_mod_id = 100_000_004i64;
    let stront_id = 88_000_002i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.solar_system_id = 30_000_142;
            ch.active_ship_id = titan_ship_id;
            ch.jump_cooldown_until_unix = 0;
            ch.jump_fatigue_until_unix = 0;
            ch.jump_fatigue_minutes = 0.0;
        }
        snap.items.insert(
            titan_ship_id,
            InventoryItemRecord {
                item_id: titan_ship_id,
                type_id: 671,
                owner_id: 90_000_001,
                location_id: 30_000_142,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            portal_mod_id,
            InventoryItemRecord {
                item_id: portal_mod_id,
                type_id: 23953,
                owner_id: 90_000_001,
                location_id: titan_ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            stront_id,
            InventoryItemRecord {
                item_id: stront_id,
                type_id: 16275,
                owner_id: 90_000_001,
                location_id: titan_ship_id,
                flag: InventoryFlag::SpecializedFuelBay,
                quantity: 10_000,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    ctx.invalidate_ship_fitting(titan_ship_id);
    sess.solar_system_id = Some(30_000_142);
    sess.ship_id = Some(titan_ship_id);
    let _ = jita_handle
        .spawn_ball(eve_destiny::Ball {
            id: titan_ship_id,
            type_id: 671,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 70.0,
            inertia: 0.037,
            mass: 2_400_000_000.0,
            radius: 3_000.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await;

    let bridge_res = ctx
        .dispatch_rpc(
            &mut sess,
            "structureCynoBeaconMgr",
            None,
            "CmdBridgeToStructureBeacon",
            &[
                PyRep::Integer(dest_sys_id as i64),
                PyRep::Integer(beacon_struct_id),
            ],
            &kw,
            None,
        )
        .await
        .expect("CmdBridgeToStructureBeacon");
    let PyRep::KeyVal(b_kv) = bridge_res else {
        panic!("Expected KeyVal from CmdBridgeToStructureBeacon");
    };
    assert_eq!(b_kv.get("bridgeActive").unwrap(), &PyRep::Bool(true));
    let portal_ball_id = b_kv.get("portalBallID").and_then(|v| v.as_i64()).expect("portalBallID");
    assert!(jita_handle.get_ball_snapshot(portal_ball_id).await.unwrap().is_some(), "Portal ball must spawn in origin system");
    let rem_stront = ctx.db.with_snapshot(|s| s.items.get(&stront_id).map(|i| i.quantity).unwrap_or(0));
    assert!(rem_stront < 10_000, "Pharolux bridge must deduct Strontium Clathrates");
    ctx.advance_secs(600);
    sess.ship_id = Some(ship_id);
    sess.solar_system_id = Some(dest_sys_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.active_ship_id = ship_id;
            ch.solar_system_id = dest_sys_id;
            ch.jump_cooldown_until_unix = 0;
            ch.jump_fatigue_until_unix = 0;
            ch.jump_fatigue_minutes = 0.0;
        }
    });

    let highsec_beacon_id = 1_040_000_000_201_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            highsec_beacon_id,
            UpwellStructureRecord {
                structure_id: highsec_beacon_id,
                type_id: 35840,
                solar_system_id: 30000142,
                owner_corp_id: pilot_corp_id,
                name: "Jita HighSec Beacon".into(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 50,
                shield_hp: 50_000.0,
                armor_hp: 50_000.0,
                hull_hp: 50_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0, self_destruct_at_unix: None,
            },
        );
    });

    let hs_err = ctx
        .dispatch_rpc(
            &mut sess,
            "structureCynoBeaconMgr",
            None,
            "CmdJumpToStructureBeacon",
            &[
                PyRep::Integer(30000142),
                PyRep::Integer(highsec_beacon_id),
            ],
            &kw,
            None,
        )
        .await;
    // The capital's own SDE `disallowInHighSec` refusal fires before the beacon-side high-sec rule.
    assert!(matches!(
        hs_err.unwrap_err().code.as_str(),
        "CannotJumpToHighSecBeacon" | "JumpDriveHighSecForbidden"
    ));
}
