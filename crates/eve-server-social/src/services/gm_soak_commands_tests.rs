//! Unit tests for `gm_soak_commands` (`#1088`).

use super::super::npc_runtime_test_helpers::{
    get_gm_deadwarp, get_gm_logi_soak, seed_gm_deadwarp, seed_gm_logi_soak,
};
use super::*;
use eve_db::WorldRepository;
use eve_destiny::{Ball, SlimItemMeta};
use eve_sde::{InvType, RaceInfo, SdeRegistry, TypeMaterialEntry};
use std::sync::Arc;

async fn handle_gm_soak_slash_cmd(
    ctx: &ServerContext,
    session: &SessionState,
    cid: i64,
    cmd: &str,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let inv = crate::router::slash_registry::parse_slash_invocation(cmd)?;
    let mut sess = session.clone();
    sess.character_id = Some(cid);
    crate::router::slash_registry::dispatch_registered_for_test(ctx, &mut sess, &inv).await
}

fn make_test_inv_type(
    type_id: u32,
    group_id: u32,
    category_id: u32,
    name: &str,
    mass: f64,
    volume: f64,
    capacity: f64,
    radius: f64,
    base_price: f64,
    race_id: Option<u32>,
    faction_id: Option<u32>,
) -> InvType {
    InvType {
        type_id,
        group_id,
        category_id,
        name: name.into(),
        mass,
        volume,
        capacity,
        radius,
        base_price,
        published: true,
        portion_size: 1,
        market_group_id: None,
        race_id,
        faction_id,
        variation_parent_type_id: None,
        description_id: None,
        icon_id: None,
        graphic_id: None,
        sound_id: None,
        meta_group_id: None,
        meta_level: Some(0),
        tech_level: Some(1),
        default_effect_id: None,
        description: String::new(),
        effect_ids: Vec::new(),
        default_attributes: HashMap::new(),
    }
}

fn make_test_ctx() -> (ServerContext, i64) {
    let mut sde = SdeRegistry::with_canonical_seed();
    sde.types.entry(29_768).or_insert_with(|| {
        make_test_inv_type(
            29_768,
            673,
            11,
            "Independent Osprey",
            11_000_000.0,
            100_000.0,
            400.0,
            120.0,
            0.0,
            Some(1),
            Some(500_021),
        )
    });
    sde.types.entry(587).or_insert_with(|| {
        make_test_inv_type(
            587,
            25,
            6,
            "Rifter",
            1_067_000.0,
            27_289.0,
            135.0,
            42.0,
            0.0,
            Some(2),
            None,
        )
    });
    sde.types.entry(34).or_insert_with(|| {
        make_test_inv_type(
            34,
            18,
            4,
            "Tritanium",
            0.0,
            0.01,
            0.0,
            0.0,
            5.0,
            None,
            None,
        )
    });
    sde.type_materials.insert(
        587,
        vec![TypeMaterialEntry {
            material_type_id: 34,
            quantity: 20_000,
        }],
    );
    sde.races.entry(1).or_insert(RaceInfo {
        race_id: 1,
        name: "Caldari".into(),
        corvette_type_id: Some(601),
        starter_skills: HashMap::from([(3300, 3), (3327, 2)]),
        description: String::new(),
    });
    let repo = Arc::new(WorldRepository::with_demo_seed());
    let cid = 90_000_001_i64;
    repo.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&cid) {
            ch.race_id = 1;
        }
    });
    (
        ServerContext::with_sde_and_repository(Arc::new(sde), repo)
            .with_service_layer_bundle(crate::service_layer_bundle()),
        cid,
    )
}

#[test]
fn test_deterministic_soak_seed_ring_and_deadwarp_anchor() {
    let s1 = deterministic_logi_soak_seed(30_000_142, 90_000_001, 100_001, 5);
    let s2 = deterministic_logi_soak_seed(30_000_142, 90_000_001, 100_001, 5);
    let s3 = deterministic_logi_soak_seed(30_000_142, 90_000_001, 100_001, 6);
    assert_eq!(s1, s2);
    assert_ne!(s1, s3);

    let center = DVec3::new(1_000.0, 2_000.0, 3_000.0);
    let ring_a = ring_positions_around(center, 4, SOAK_LOGI_ORBIT_RANGE_M, s1);
    let ring_b = ring_positions_around(center, 4, SOAK_LOGI_ORBIT_RANGE_M, s1);
    assert_eq!(ring_a, ring_b);
    assert_eq!(ring_a.len(), 4);
    for p in &ring_a {
        let horiz = DVec3::new(p.x - center.x, 0.0, p.z - center.z).length();
        assert!((horiz - SOAK_LOGI_ORBIT_RANGE_M).abs() < 1e-3);
        assert!((p.y - center.y).abs() <= 500.0);
    }

    let anchor_a = deterministic_deadwarp_anchor(center, 30_000_142, 100_001);
    let anchor_b = deterministic_deadwarp_anchor(center, 30_000_142, 100_001);
    assert_eq!(anchor_a, anchor_b);
    let dist_au = anchor_a.distance(center) / crate::services::space_destiny::AU_IN_METERS;
    assert!((dist_au - DEADWARP_DISTANCE_AU).abs() < 1e-6);
}

#[test]
fn test_derive_sde_wreck_loot_is_deterministic_and_uses_sde_materials() {
    let (ctx, _) = make_test_ctx();
    let loot_a = derive_sde_wreck_loot(&ctx.sde, 587, DEFAULT_WRECK_TYPE_ID, 42);
    let loot_b = derive_sde_wreck_loot(&ctx.sde, 587, DEFAULT_WRECK_TYPE_ID, 42);
    assert_eq!(loot_a, loot_b);
    assert!(
        loot_a.iter().any(|&(tid, qty)| tid == 34 && qty >= 1),
        "expected Tritanium derived from SDE type_materials: {loot_a:?}"
    );
}

#[tokio::test]
async fn test_gm_soak_argument_validation_and_session_dump() {
    let (ctx, cid) = make_test_ctx();
    let mut sess = SessionState::new(777_001);
    sess.user_id = Some(1);
    sess.character_id = Some(cid);
    sess.solar_system_id = Some(30_000_142);

    assert!(matches!(
        handle_gm_soak_slash_cmd(&ctx, &sess, cid, "/soak").await,
        Some(Err(e)) if e.code == "InvalidArguments"
    ));
    assert!(matches!(
        handle_gm_soak_slash_cmd(&ctx, &sess, cid, "/soak logi 0").await,
        Some(Err(e)) if e.code == "InvalidArguments"
    ));
    assert!(matches!(
        handle_gm_soak_slash_cmd(&ctx, &sess, cid, "/soak logi 99").await,
        Some(Err(e)) if e.code == "InvalidArguments"
    ));
    assert!(matches!(
        handle_gm_soak_slash_cmd(&ctx, &sess, cid, "/deadwarp bogus").await,
        Some(Err(e)) if e.code == "InvalidArguments"
    ));
    assert!(matches!(
        handle_gm_soak_slash_cmd(&ctx, &sess, cid, "/sysjunkclear extra").await,
        Some(Err(e)) if e.code == "InvalidArguments"
    ));
    assert!(matches!(
        handle_gm_soak_slash_cmd(&ctx, &sess, cid, "/spawnwreck").await,
        Some(Err(e)) if e.code == "InvalidArguments"
    ));
    assert!(matches!(
        handle_gm_soak_slash_cmd(&ctx, &sess, cid, "/spawnwreck 99999999").await,
        Some(Err(e)) if e.code == "TypeNotFound"
    ));
    assert!(matches!(
        handle_session_cmd(&ctx, &sess, cid, "/session status"),
        Err(e) if e.code == "InvalidArguments"
    ));

    let dump = handle_session_cmd(&ctx, &sess, cid, "/session").expect("/session dump");
    assert!(dump.dict_get("sessionDict").is_some());
    assert!(dump.dict_get("wireState").is_some());
    assert!(dump.dict_get("entries").is_some());
    assert!(dump.dict_get("destinyStamps").is_some());

    let back = handle_gm_soak_slash_cmd(&ctx, &sess, cid, "/backintime")
        .await
        .expect("matched")
        .expect("/backintime");
    assert_eq!(back.dict_get("queueLength").and_then(|v| v.as_i64()), Some(0));
    ctx.db.with_snapshot(|snap| {
        let sk = snap.skills.get(&cid).expect("starter skills");
        let race_starter = &ctx.sde.races.get(&1).expect("Caldari race").starter_skills;
        let expected_count = race_starter.values().filter(|&&lvl| lvl > 0).count();
        assert!(expected_count > 0);
        assert_eq!(sk.len(), expected_count);
        for (&tid, &lvl) in race_starter {
            if lvl > 0 {
                assert_eq!(sk.get(&tid).map(|s| s.level), Some(lvl));
            }
        }
        assert!(snap.skill_queues.get(&cid).is_none_or(|q| q.is_empty()));
    });
}

fn make_test_ball(id: i64, type_id: u32, position: DVec3) -> Ball {
    Ball {
        id,
        type_id,
        position,
        velocity: DVec3::ZERO,
        max_velocity: 200.0,
        inertia: 1.0,
        mass: 1_000_000.0,
        radius: 120.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    }
}

fn unwrap_destiny_action(entry: &PyRep) -> &PyRep {
    let PyRep::Tuple(stamp_and_action) = entry else {
        panic!("expected (stamp, action) tuple, got {entry:?}");
    };
    assert_eq!(stamp_and_action.len(), 2);
    &stamp_and_action[1]
}

fn assert_on_special_fx_wire_tuple(
    encoded: &PyRep,
    expected_ship_id: i64,
    expected_mod_id: i64,
    expected_mod_type_id: u32,
    expected_target_id: i64,
    expected_guid: &str,
    expected_active: i64,
) {
    let PyRep::Tuple(outer) = encoded else {
        panic!("expected outer Destiny OnSpecialFX tuple, got {encoded:?}");
    };
    assert_eq!(outer.len(), 2);
    assert_eq!(outer[0].as_str(), Some("OnSpecialFX"));
    let PyRep::Tuple(args) = &outer[1] else {
        panic!("expected 14-arg OnSpecialFX tuple, got {:?}", outer[1]);
    };
    assert_eq!(args.len(), 14, "V24 OnSpecialFX requires 14 args: {args:?}");
    assert_eq!(args[0].as_i64(), Some(expected_ship_id), "shipID");
    assert_eq!(args[1].as_i64(), Some(expected_mod_id), "moduleID");
    assert_ne!(args[1].as_i64(), Some(expected_target_id), "moduleID must not equal target_ship_id");
    assert_eq!(
        args[2].as_i64(),
        Some(i64::from(expected_mod_type_id)),
        "moduleTypeID"
    );
    assert_eq!(args[3].as_i64(), Some(expected_target_id), "targetID");
    assert_eq!(args[4], PyRep::None, "otherTypeID");
    assert_eq!(args[5].as_str(), Some(expected_guid), "guid");
    assert_eq!(args[6].as_bool(), Some(false), "isOffensive");
    assert_eq!(args[7].as_i64(), Some(expected_active), "start");
    assert_eq!(args[8].as_i64(), Some(expected_active), "active");
    assert_eq!(args[9].as_f64(), Some(2_000.0), "duration");
    assert_eq!(args[10].as_i64(), Some(0), "repeat");
}

#[test]
fn test_logi_soak_fx_helpers_and_destiny_wire_encoding() {
    let (ctx, _) = make_test_ctx();
    let shield_tid = pick_logi_soak_module_type_id(&ctx.sde, "effects.ShieldTransfer");
    let armor_tid = pick_logi_soak_module_type_id(&ctx.sde, "effects.RemoteArmourRepair");
    assert_eq!(shield_tid, DEFAULT_LOGI_SOAK_SHIELD_MOD_TYPE_ID);
    assert_eq!(armor_tid, DEFAULT_LOGI_SOAK_ARMOR_MOD_TYPE_ID);
    assert_eq!(ctx.sde.types.get(&shield_tid).map(|t| t.group_id), Some(41));
    assert_eq!(ctx.sde.types.get(&armor_tid).map(|t| t.group_id), Some(325));

    let empty_sde = eve_sde::SdeRegistry::default();
    assert_eq!(
        pick_logi_soak_module_type_id(&empty_sde, "effects.ShieldTransfer"),
        DEFAULT_LOGI_SOAK_SHIELD_MOD_TYPE_ID
    );
    assert_eq!(
        pick_logi_soak_module_type_id(&empty_sde, "effects.RemoteArmourRepair"),
        DEFAULT_LOGI_SOAK_ARMOR_MOD_TYPE_ID
    );

    let npc_id = 900_000_001_i64;
    let target_ship_id = 100_000_001_i64;
    let mod_s0 = logi_soak_synthetic_module_id(npc_id, 0, 0);
    let mod_a0 = logi_soak_synthetic_module_id(npc_id, 1, 0);
    let mod_s1 = logi_soak_synthetic_module_id(npc_id, 0, 1);
    let mod_other = logi_soak_synthetic_module_id(npc_id + 1, 0, 0);
    assert_ne!(mod_s0, target_ship_id);
    assert_ne!(mod_s0, npc_id);
    assert_ne!(mod_s0, GM_LOGI_SOAK_DBUFF_SOURCE_ID);
    assert_eq!(mod_s0, logi_soak_synthetic_module_id(npc_id, 0, 0));
    let distinct: std::collections::HashSet<i64> = [mod_s0, mod_a0, mod_s1, mod_other].into();
    assert_eq!(distinct.len(), 4);

    let mut bp = eve_destiny::Ballpark::new(30_000_142);
    bp.add_ball(make_test_ball(target_ship_id, 587, DVec3::ZERO));
    bp.add_ball(make_test_ball(npc_id, 29_768, DVec3::new(5_000.0, 0.0, 0.0)));
    bp.pending_events.clear();

    let mod_type_ids = logi_soak_fx_module_type_ids(&ctx.sde);
    emit_logi_soak_fx_for_npc(&mut bp, mod_type_ids, npc_id, target_ship_id, 2_000.0, 0, true);
    assert_eq!(bp.pending_events.len(), 2);

    for (idx, (guid, expected_tid, expected_mod)) in [
        ("effects.ShieldTransfer", shield_tid, mod_s0),
        ("effects.RemoteArmourRepair", armor_tid, mod_a0),
    ]
    .into_iter()
    .enumerate()
    {
        let encoded = eve_destiny::wire::encode_destiny_event(10, &bp.pending_events[idx], Some(&bp));
        assert_on_special_fx_wire_tuple(
            unwrap_destiny_action(&encoded),
            npc_id,
            expected_mod,
            expected_tid,
            target_ship_id,
            guid,
            1,
        );
    }

    bp.pending_events.clear();
    emit_logi_soak_fx_for_npc(&mut bp, mod_type_ids, npc_id, target_ship_id, 2_000.0, 0, false);
    assert_eq!(bp.pending_events.len(), 2);
    for (idx, (guid, expected_tid, expected_mod)) in [
        ("effects.ShieldTransfer", shield_tid, mod_s0),
        ("effects.RemoteArmourRepair", armor_tid, mod_a0),
    ]
    .into_iter()
    .enumerate()
    {
        let encoded = eve_destiny::wire::encode_destiny_event(11, &bp.pending_events[idx], Some(&bp));
        assert_on_special_fx_wire_tuple(
            unwrap_destiny_action(&encoded),
            npc_id,
            expected_mod,
            expected_tid,
            target_ship_id,
            guid,
            0,
        );
    }

    assert!(bp.remove_ball(npc_id).is_some());
    assert!(bp.special_fx_meta.is_empty());
}

#[tokio::test]
async fn test_stop_logi_soak_flushes_stop_fx_before_remove_ball() {
    let (ctx, cid) = make_test_ctx();
    let sys_id = 30_000_142_u32;
    let target_ship_id = 100_000_055_i64;
    let npc_id = 900_000_055_i64;

    let sys = ctx.systems.get_or_spawn(sys_id);
    let target_ball = make_test_ball(target_ship_id, 587, DVec3::ZERO);
    let npc_ball = make_test_ball(npc_id, 29_768, DVec3::new(12_000.0, 0.0, 0.0));
    sys.test_with_ballpark_mut_async(move |bp| {
        bp.add_ball(target_ball);
        bp.add_ball(npc_ball);
        bp.register_observer(target_ship_id);
        let _ = bp.drain_observer_events(target_ship_id);
    })
    .await;
    let mut rx = sys.subscribe();

    seed_gm_logi_soak(
        &ctx,
        sys_id,
        GmLogiSoakState {
            soak_id: 0,
            solar_system_id: sys_id,
            target_char_id: cid,
            target_ship_id,
            npc_type_id: 29_768,
            npc_ids: vec![npc_id],
            seed: 1,
            cycle_count: 1,
            cycle_interval_ticks: SOAK_LOGI_CYCLE_INTERVAL_TICKS,
            last_cycle_tick: 5,
            started_unix: 100,
            last_cycle_unix: 102,
            total_shield_repaired: 450.0,
            total_armor_repaired: 450.0,
        },
    );

    let stopped = stop_logi_soak_in_system(&ctx, sys_id)
        .await
        .expect("stopped logi soak");
    assert_eq!(stopped.npc_ids, vec![npc_id]);

    let first_bcast = rx.try_recv().expect("expected flushed stop-FX TickBroadcast");
    let updates = first_bcast
        .observer_updates_pyrep
        .get(&target_ship_id)
        .expect("target observer stop FX updates");
    let PyRep::List(entries) = updates else {
        panic!("expected DoDestinyUpdate list, got {updates:?}");
    };
    assert_eq!(entries.len(), 2, "expected ShieldTransfer + RemoteArmourRepair stop FX: {entries:?}");

    let shield_mod = logi_soak_synthetic_module_id(npc_id, 0, 0);
    let armor_mod = logi_soak_synthetic_module_id(npc_id, 1, 0);
    let mut seen_guids = Vec::new();
    for entry in entries {
        let action = unwrap_destiny_action(entry);
        let PyRep::Tuple(outer) = action else {
            panic!("expected action tuple: {action:?}");
        };
        if outer[0].as_str() == Some("OnSpecialFX") {
            let PyRep::Tuple(args) = &outer[1] else {
                panic!("expected 14-arg tuple");
            };
            let guid = args[5].as_str().expect("guid").to_string();
            let (expected_mod, expected_tid) = if guid == "effects.ShieldTransfer" {
                (shield_mod, DEFAULT_LOGI_SOAK_SHIELD_MOD_TYPE_ID)
            } else {
                (armor_mod, DEFAULT_LOGI_SOAK_ARMOR_MOD_TYPE_ID)
            };
            assert_on_special_fx_wire_tuple(
                action,
                npc_id,
                expected_mod,
                expected_tid,
                target_ship_id,
                &guid,
                0,
            );
            seen_guids.push(guid);
        }
    }
    assert_eq!(
        seen_guids,
        vec![
            "effects.ShieldTransfer".to_string(),
            "effects.RemoteArmourRepair".to_string()
        ]
    );

    let (has_npc, fx_empty) = sys
        .test_with_ballpark_async(move |bp| {
            (bp.balls.contains_key(&npc_id), bp.special_fx_meta.is_empty())
        })
        .await;
    assert!(!has_npc);
    assert!(fx_empty);
}

#[tokio::test]
async fn test_session_dump_rpc_history_offsets_unaffected_by_virtual_clock_advance() {
    let (ctx, cid) = make_test_ctx();
    let mut sess = SessionState::new(777_002);
    sess.user_id = Some(1);
    sess.character_id = Some(cid);
    sess.solar_system_id = Some(30_000_142);

    ctx.flight_recorder.record(
        sess.session_id,
        "charMgr",
        None,
        "GetPublicInfo",
        &[],
        &HashMap::new(),
        std::time::Duration::from_micros(250),
        "ok",
    );

    // Advance the virtual server clock by 24 hours; FlightRecorder timestamps and `/session`
    // relative `offsetMs` remain in the same host wall clock domain.
    ctx.advance_secs(86_400);

    let dump = handle_session_cmd(&ctx, &sess, cid, "/session").expect("/session dump");
    assert_eq!(
        dump.dict_get("rpcHistoryCount").and_then(|v| v.as_i64()),
        Some(1)
    );
    let Some(PyRep::List(hist)) = dump.dict_get("rpcHistory") else {
        panic!("expected rpcHistory list");
    };
    assert_eq!(hist.len(), 1);
    let offset_ms = hist[0]
        .dict_get("offsetMs")
        .and_then(|v| v.as_i64())
        .expect("offsetMs integer");
    assert!(
        (-60_000..=0).contains(&offset_ms),
        "expected host-wall relative offsetMs in [-60_000, 0], got {offset_ms}"
    );
}

#[tokio::test]
async fn bf01_gm_soak_commands_reject_active_upwell_structure_control() {
    let (ctx, cid) = make_test_ctx();
    let st_id = 1_000_000_009_001_i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&cid) {
            ch.station_id = None;
            ch.structure_id = Some(st_id);
            ch.solar_system_id = 30_000_142;
            ch.active_ship_id = st_id;
        }
    });
    let mut sess = SessionState::new(777_003);
    sess.user_id = Some(1);
    sess.character_id = Some(cid);
    sess.solar_system_id = Some(30_000_142);
    sess.structure_id = Some(st_id);
    sess.ship_id = Some(st_id);

    for cmd in ["/deadwarp", "/soak logi 1", "/spawnwreck 587"] {
        let err = handle_gm_soak_slash_cmd(&ctx, &sess, cid, cmd)
            .await
            .expect("matched")
            .unwrap_err();
        assert_eq!(err.code, "MustBeInSpace", "{cmd}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_deadwarp_return_warp_uses_system_actor_and_updates_warp_state() {
    let (ctx, cid) = make_test_ctx();
    let sys_id = 30_000_142_u32;
    let ship_id = 880_777_001_i64;
    let origin = DVec3::ZERO;
    let anchor = DVec3::new(300_000_000.0, 0.0, 0.0);

    let sys = ctx.systems.get_or_spawn(sys_id);
    sys.spawn_ball_with_meta(
        Ball {
            id: ship_id,
            type_id: 587,
            position: anchor,
            velocity: DVec3::ZERO,
            max_velocity: 350.0,
            inertia: 2.0,
            mass: 1_000_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
        eve_destiny::CombatState::default(),
        SlimItemMeta {
            group_id: 25,
            category_id: 6,
            owner_id: cid,
            char_id: Some(cid),
            ..Default::default()
        },
    )
    .await
    .expect("spawn deadwarp ship");

    let now_unix = ctx.now_unix();
    seed_gm_deadwarp(
        &ctx,
        ship_id,
        GmDeadwarpState {
            deadwarp_id: 0,
            char_id: cid,
            solar_system_id: sys_id,
            ship_id,
            origin_pos: origin.to_array(),
            anchor_pos: anchor.to_array(),
            warp_speed_au_s: 3.0,
            phase: DeadwarpPhase::AtAnchorDelay,
            started_unix: now_unix.saturating_sub(10),
            reached_anchor_unix: Some(now_unix),
        },
    );

    step_gm_soak_and_deadwarp_for_system(&ctx, sys_id);

    assert!(matches!(
        sys.view().movement_mode(ship_id),
        Some(MovementMode::Warp { .. })
    ));
    assert_eq!(
        sys.warp_provenance(ship_id),
        Some(crate::system_actor::WarpProvenance::PlayerOrFleetWarp)
    );
    assert_eq!(
        get_gm_deadwarp(&ctx, ship_id).map(|s| s.phase),
        Some(DeadwarpPhase::Returning)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3s2b_deadwarp_status_and_stop_work_across_systems_without_waking_cold_systems() {
    let (ctx, cid) = make_test_ctx();
    let tracked_sys = 30_000_142_u32;
    let caller_sys = 30_000_144_u32;
    let other_cold_sys = 30_000_145_u32;
    let tracked_ship = 880_777_101_i64;
    let caller_other_ship = 880_777_999_i64;
    let origin = DVec3::ZERO;
    let anchor = DVec3::new(300_000_000.0, 0.0, 0.0);

    let tracked_handle = ctx
        .systems
        .wake_for_gm_command_async(tracked_sys, "test_g3s2b_cross_sys_deadwarp")
        .await
        .expect("wake tracked_sys");
    tracked_handle
        .spawn_ball_with_meta(
            Ball {
                id: tracked_ship,
                type_id: 587,
                position: DVec3::new(10_000.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 350.0,
                inertia: 2.0,
                mass: 1_000_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: MovementMode::new_warp(DVec3::new(10_000.0, 0.0, 0.0), anchor, 3.0),
            },
            eve_destiny::CombatState::default(),
            SlimItemMeta {
                group_id: 25,
                category_id: 6,
                owner_id: cid,
                char_id: Some(cid),
                ..Default::default()
            },
        )
        .await
        .expect("spawn tracked deadwarp ship");
    seed_gm_deadwarp(
        &ctx,
        tracked_ship,
        GmDeadwarpState {
            deadwarp_id: 0,
            char_id: cid,
            solar_system_id: tracked_sys,
            ship_id: tracked_ship,
            origin_pos: origin.to_array(),
            anchor_pos: anchor.to_array(),
            warp_speed_au_s: 3.0,
            phase: DeadwarpPhase::Outbound,
            started_unix: ctx.now_unix(),
            reached_anchor_unix: None,
        },
    );

    // Caller's character and session now reference a different ship & system (`caller_sys`),
    // while `caller_sys` and `other_cold_sys` remain completely cold.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&cid) {
            ch.solar_system_id = caller_sys;
            ch.active_ship_id = caller_other_ship;
        }
    });
    let mut sess = SessionState::new(777_091);
    sess.user_id = Some(1);
    sess.character_id = Some(cid);
    sess.solar_system_id = Some(caller_sys);
    sess.ship_id = Some(caller_other_ship);

    assert!(!ctx.systems.is_system_loaded(caller_sys));
    assert!(!ctx.systems.is_system_loaded(other_cold_sys));

    let status = handle_gm_soak_slash_cmd(&ctx, &sess, cid, "/deadwarp status")
        .await
        .expect("matched")
        .expect("/deadwarp status must succeed across systems");
    assert_eq!(status.dict_get("active"), Some(&PyRep::Bool(true)));
    assert_eq!(
        status.dict_get("solarSystemID"),
        Some(&PyRep::Integer(i64::from(tracked_sys)))
    );
    assert_eq!(status.dict_get("shipID"), Some(&PyRep::Integer(tracked_ship)));
    assert!(!ctx.systems.is_system_loaded(caller_sys));
    assert!(!ctx.systems.is_system_loaded(other_cold_sys));
    assert!(ctx.systems.get_handle(caller_sys).is_none());
    assert!(ctx.systems.get_handle(other_cold_sys).is_none());

    let stop = handle_gm_soak_slash_cmd(&ctx, &sess, cid, "/deadwarp stop")
        .await
        .expect("matched")
        .expect("/deadwarp stop must succeed across systems");
    assert_eq!(stop.dict_get("stopped"), Some(&PyRep::Bool(true)));
    assert_eq!(
        stop.dict_get("solarSystemID"),
        Some(&PyRep::Integer(i64::from(tracked_sys)))
    );
    assert_eq!(stop.dict_get("shipID"), Some(&PyRep::Integer(tracked_ship)));
    assert!(get_gm_deadwarp(&ctx, tracked_ship).is_none());
    assert!(tracked_handle.view().gm_deadwarps.is_empty());
    assert!(!ctx.systems.is_system_loaded(caller_sys));
    assert!(!ctx.systems.is_system_loaded(other_cold_sys));
    assert!(ctx.systems.get_handle(caller_sys).is_none());
    assert!(ctx.systems.get_handle(other_cold_sys).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3s2b_r5_concurrent_stop_during_step_does_not_resurrect_soak_or_deadwarp() {
    let (ctx, cid) = make_test_ctx();
    let sys_id = 30_000_142_u32;
    let soak_ship_id = 100_000_071_i64;
    let npc_id = 900_000_071_i64;
    let dw_ship_id = 880_777_202_i64;
    let origin = DVec3::ZERO;
    let anchor = DVec3::new(300_000_000.0, 0.0, 0.0);

    let sys = ctx
        .systems
        .wake_for_gm_command_async(sys_id, "test_g3s2b_r5")
        .await
        .expect("wake sys_id");
    let target_ball = make_test_ball(soak_ship_id, 587, DVec3::ZERO);
    let npc_ball = make_test_ball(npc_id, 29_768, DVec3::new(5_000.0, 0.0, 0.0));
    sys.test_with_ballpark_mut_async(move |bp| {
        bp.add_ball(target_ball);
        bp.add_ball(npc_ball);
        bp.register_observer(soak_ship_id);
        let _ = bp.drain_observer_events(soak_ship_id);
    })
    .await;

    let now_unix = ctx.now_unix();
    seed_gm_logi_soak(
        &ctx,
        sys_id,
        GmLogiSoakState {
            soak_id: 0,
            solar_system_id: sys_id,
            target_char_id: cid,
            target_ship_id: soak_ship_id,
            npc_type_id: 29_768,
            npc_ids: vec![npc_id],
            seed: 42,
            cycle_count: 0,
            cycle_interval_ticks: 2,
            last_cycle_tick: 0,
            started_unix: now_unix,
            last_cycle_unix: now_unix,
            total_shield_repaired: 0.0,
            total_armor_repaired: 0.0,
        },
    );

    // Part A: Pause `step_logi_soak_for_system_with_hook` immediately after reading `SystemView`
    // (before any actor command), stop `/soak logi` concurrently, resume, and verify neither
    // soak state, DB dbuffs, Ballpark wire dbuffs/events, nor `special_fx_meta` is written.
    {
        let (paused_tx, paused_rx) = std::sync::mpsc::channel::<()>();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel::<()>();
        let ctx_step = ctx.clone();
        let step_task = tokio::task::spawn_blocking(move || {
            step_logi_soak_for_system_with_hook(&ctx_step, sys_id, move || {
                let _ = paused_tx.send(());
                let _ = resume_rx.recv();
            });
        });
        tokio::task::spawn_blocking(move || paused_rx.recv().unwrap())
            .await
            .unwrap();

        let stopped = stop_logi_soak_in_system(&ctx, sys_id).await;
        assert!(stopped.is_some(), "logi soak must be active before hook release");
        assert!(get_gm_logi_soak(&ctx, sys_id).is_none());
        assert!(sys.view().gm_logi_soak.is_none());

        // Drain observer events produced by stop cleanup so post-resume checks isolate the
        // stale `StepLogiSoakCycle` attempt.
        sys.test_with_ballpark_mut_async(move |bp| {
            bp.pending_events.clear();
            let _ = bp.drain_observer_events(soak_ship_id);
        })
        .await;

        resume_tx.send(()).unwrap();
        step_task.await.unwrap();

        assert!(
            get_gm_logi_soak(&ctx, sys_id).is_none(),
            "R5: soak step must not resurrect stopped /soak logi"
        );
        assert!(sys.view().gm_logi_soak.is_none());
        assert!(ctx
            .scanners_superweapons
            .with_ship_dbuffs_mut(|dbuffs| !dbuffs.contains_key(&soak_ship_id)));

        let (fx_meta_empty, has_wire_dbuff_or_fx) = sys
            .test_with_ballpark_mut_async(move |bp| {
                let has_pending = bp.pending_events.iter().any(|ev| {
                    matches!(
                        ev,
                        eve_destiny::DestinyEvent::OnDbuffUpdated { ball_id, dbuffs }
                            if *ball_id == soak_ship_id && !dbuffs.is_empty()
                    ) || matches!(
                        ev,
                        eve_destiny::DestinyEvent::OnSpecialFX {
                            ball_id,
                            is_active: true,
                            ..
                        } if *ball_id == npc_id
                    )
                });
                let has_obs = bp.drain_observer_events(soak_ship_id).iter().any(|ev| {
                    matches!(
                        ev,
                        eve_destiny::DestinyEvent::OnDbuffUpdated { ball_id, dbuffs }
                            if *ball_id == soak_ship_id && !dbuffs.is_empty()
                    ) || matches!(
                        ev,
                        eve_destiny::DestinyEvent::OnSpecialFX {
                            ball_id,
                            is_active: true,
                            ..
                        } if *ball_id == npc_id
                    )
                });
                (bp.special_fx_meta.is_empty(), has_pending || has_obs)
            })
            .await;
        assert!(fx_meta_empty, "R5: stopped soak must leave special_fx_meta empty");
        assert!(
            !has_wire_dbuff_or_fx,
            "R5: stopped soak must not emit Ballpark wire dbuffs or active OnSpecialFX"
        );

        // Also verify `step_logi_soak_cycle_sync` skips `emit_logi_soak_fx_for_npc` for any
        // `eligible_npcs` entry missing from `Ballpark.balls`.
        let ghost_npc_id = 900_999_071_i64;
        let fresh_soak_id = sys
            .set_gm_logi_soak(GmLogiSoakState {
                soak_id: 0,
                solar_system_id: sys_id,
                target_char_id: cid,
                target_ship_id: soak_ship_id,
                npc_type_id: 29_768,
                npc_ids: vec![ghost_npc_id],
                seed: 99,
                cycle_count: 0,
                cycle_interval_ticks: 2,
                last_cycle_tick: 0,
                started_unix: now_unix,
                last_cycle_unix: 0,
                total_shield_repaired: 0.0,
                total_armor_repaired: 0.0,
            })
            .await
            .expect("fresh soak_id");
        assert!(sys
            .step_logi_soak_cycle_sync(crate::system_actor::LogiSoakCycleActorInput {
                expected_soak_id: fresh_soak_id,
                eligible_npcs: vec![ghost_npc_id],
                live_ids: vec![],
                target_ship_id: soak_ship_id,
                orbit_range_m: SOAK_LOGI_ORBIT_RANGE_M,
                shield_total: 100.0,
                armor_total: 100.0,
                mod_type_ids: logi_soak_fx_module_type_ids(&ctx.sde),
                fx_duration_ms: 2_000.0,
                fx_parity: 0,
                wire_dbuffs: vec![],
                cycle_tick: 2,
                cycle_unix: now_unix,
            })
            .expect("step_logi_soak_cycle_sync reply")
            .is_some());
        let ghost_fx_empty = sys
            .test_with_ballpark_async(move |bp| bp.special_fx_meta.is_empty())
            .await;
        assert!(ghost_fx_empty, "missing NPC ball must skip special_fx_meta insert");
        assert!(stop_logi_soak_in_system(&ctx, sys_id).await.is_some());
    }

    // Part B: Pause `step_deadwarps_for_system_with_hook` immediately after reading `SystemView`
    // (before any actor command), stop `/deadwarp` concurrently, resume, and verify the
    // deadwarp is not resurrected AND the ship stays stopped with no active warp tracking.
    {
        sys.spawn_ball_with_meta(
            Ball {
                id: dw_ship_id,
                type_id: 587,
                position: anchor,
                velocity: DVec3::ZERO,
                max_velocity: 350.0,
                inertia: 2.0,
                mass: 1_000_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            eve_destiny::CombatState::default(),
            SlimItemMeta {
                group_id: 25,
                category_id: 6,
                owner_id: cid,
                char_id: Some(cid),
                ..Default::default()
            },
        )
        .await
        .expect("spawn deadwarp ship");

        seed_gm_deadwarp(
            &ctx,
            dw_ship_id,
            GmDeadwarpState {
                deadwarp_id: 0,
                char_id: cid,
                solar_system_id: sys_id,
                ship_id: dw_ship_id,
                origin_pos: origin.to_array(),
                anchor_pos: anchor.to_array(),
                warp_speed_au_s: 3.0,
                phase: DeadwarpPhase::AtAnchorDelay,
                started_unix: now_unix.saturating_sub(10),
                reached_anchor_unix: Some(now_unix),
            },
        );

        let mut sess = SessionState::new(777_092);
        sess.user_id = Some(1);
        sess.character_id = Some(cid);
        sess.solar_system_id = Some(sys_id);
        sess.ship_id = Some(dw_ship_id);

        let (paused_tx, paused_rx) = std::sync::mpsc::channel::<()>();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel::<()>();
        let ctx_step = ctx.clone();
        let step_task = tokio::task::spawn_blocking(move || {
            step_deadwarps_for_system_with_hook(&ctx_step, sys_id, move || {
                let _ = paused_tx.send(());
                let _ = resume_rx.recv();
            });
        });
        tokio::task::spawn_blocking(move || paused_rx.recv().unwrap())
            .await
            .unwrap();

        let stop_res = handle_gm_soak_slash_cmd(&ctx, &sess, cid, "/deadwarp stop")
            .await
            .expect("matched")
            .expect("/deadwarp stop must succeed during step pause");
        assert_eq!(stop_res.dict_get("stopped"), Some(&PyRep::Bool(true)));
        assert!(get_gm_deadwarp(&ctx, dw_ship_id).is_none());
        assert!(sys.view().gm_deadwarps.is_empty());

        resume_tx.send(()).unwrap();
        step_task.await.unwrap();

        assert!(
            get_gm_deadwarp(&ctx, dw_ship_id).is_none(),
            "R5: deadwarp step must not resurrect stopped /deadwarp"
        );
        assert!(sys.view().gm_deadwarps.is_empty());
        assert!(
            matches!(sys.view().movement_mode(dw_ship_id), Some(MovementMode::Stop)),
            "R5: stopped deadwarp ship must stay in MovementMode::Stop"
        );
        assert!(
            !sys.is_active_warp(dw_ship_id) && sys.warp_provenance(dw_ship_id).is_none(),
            "R5: stopped deadwarp ship must have no active warp tracking"
        );

        // Replacement race: stopping and starting a new deadwarp during step pause assigns a new
        // `deadwarp_id` and prevents the stale step from launching return warp on the new entry.
        let new_dw_id = sys
            .insert_gm_deadwarp(
                dw_ship_id,
                GmDeadwarpState {
                    deadwarp_id: 0,
                    char_id: cid,
                    solar_system_id: sys_id,
                    ship_id: dw_ship_id,
                    origin_pos: origin.to_array(),
                    anchor_pos: anchor.to_array(),
                    warp_speed_au_s: 3.0,
                    phase: DeadwarpPhase::AtAnchorDelay,
                    started_unix: now_unix,
                    reached_anchor_unix: Some(now_unix),
                },
            )
            .await
            .expect("insert initial deadwarp for replacement race");

        let (paused_tx2, paused_rx2) = std::sync::mpsc::channel::<()>();
        let (resume_tx2, resume_rx2) = std::sync::mpsc::channel::<()>();
        let ctx_step2 = ctx.clone();
        let step_task2 = tokio::task::spawn_blocking(move || {
            step_deadwarps_for_system_with_hook(&ctx_step2, sys_id, move || {
                let _ = paused_tx2.send(());
                let _ = resume_rx2.recv();
            });
        });
        tokio::task::spawn_blocking(move || paused_rx2.recv().unwrap())
            .await
            .unwrap();

        assert!(sys.remove_gm_deadwarp(dw_ship_id, None).await.is_some());
        let replaced_dw_id = sys
            .insert_gm_deadwarp(
                dw_ship_id,
                GmDeadwarpState {
                    deadwarp_id: 0,
                    char_id: cid,
                    solar_system_id: sys_id,
                    ship_id: dw_ship_id,
                    origin_pos: origin.to_array(),
                    anchor_pos: anchor.to_array(),
                    warp_speed_au_s: 3.0,
                    phase: DeadwarpPhase::Outbound,
                    started_unix: now_unix + 1,
                    reached_anchor_unix: None,
                },
            )
            .await
            .expect("insert replacement deadwarp");
        assert!(replaced_dw_id > new_dw_id);

        resume_tx2.send(()).unwrap();
        step_task2.await.unwrap();

        let live_dw = get_gm_deadwarp(&ctx, dw_ship_id).expect("replacement deadwarp preserved");
        assert_eq!(live_dw.deadwarp_id, replaced_dw_id);
        assert_eq!(live_dw.phase, DeadwarpPhase::Outbound);
        assert!(matches!(sys.view().movement_mode(dw_ship_id), Some(MovementMode::Stop)));
    }
}

#[tokio::test]
async fn test_sysjunkclear_preserves_active_pve_site_objects_and_purges_junk() {
    let (mut ctx, cid) = make_test_ctx();
    let sys_id: u32 = 30_000_142;

    // Ensure SDE types for containers and wrecks exist in the unit-test SDE registry.
    let mut sde_mut = (*ctx.sde).clone();
    sde_mut.types.entry(23).or_insert_with(|| {
        make_test_inv_type(23, 12, 2, "Cargo Container", 100.0, 1_000.0, 27_500.0, 25.0, 0.0, None, None)
    });
    sde_mut.types.entry(3_293).or_insert_with(|| {
        make_test_inv_type(3_293, 12, 2, "Medium Standard Container", 100.0, 100.0, 1_000.0, 15.0, 0.0, None, None)
    });
    sde_mut.types.entry(26_557).or_insert_with(|| {
        make_test_inv_type(26_557, 186, 2, "Wreck", 100.0, 1_000.0, 5_000.0, 25.0, 0.0, None, None)
    });
    sde_mut.types.entry(81_438).or_insert_with(|| {
        make_test_inv_type(81_438, 186, 2, "Wreckage", 100.0, 1_000.0, 5_000.0, 60.0, 0.0, None, None)
    });
    ctx = ServerContext::with_sde_and_repository(Arc::new(sde_mut), Arc::clone(&ctx.db))
        .with_service_layer_bundle(crate::service_layer_bundle());

    let sys = ctx.systems.get_or_spawn(sys_id);
    let now = ctx.now_unix();
    let now_ft = ctx.now_blueos_filetime_ticks();

    let dungeon_relay_ball_id = 910_000_001_i64;
    let dungeon_strongbox_id = 910_000_002_i64;
    let dungeon_grace_can_id = 910_000_003_i64;
    let homefront_depot_id = 910_000_004_i64;
    let homefront_crate_id = 910_000_005_i64;
    let homefront_wreck_id = 910_000_006_i64;
    let exp_site_can_id = 910_000_007_i64;
    let active_spew_can_id = 910_000_008_i64;
    let scooped_spew_can_id = 910_000_009_i64;
    let seasonal_relay_id = 910_000_010_i64;
    let disposable_jetcan_id = 910_000_011_i64;
    let disposable_ball_only_jetcan_id = 910_000_012_i64;
    let disposable_wreck_id = 910_000_013_i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&cid) {
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
        }

        // 1a. Active Deadspace dungeon with ballpark-only Relay Beacon + itemized Strongbox.
        snap.dungeon_runtime.instances.insert(
            991_001,
            eve_db::DungeonRuntimeInstance {
                instance_id: 991_001,
                dungeon_id: 98,
                dungeon_name: "Guristas Scout Outpost".into(),
                solar_system_id: sys_id,
                rooms: vec![eve_db::DungeonRuntimeRoom {
                    room_index: 1,
                    room_id: 9801,
                    spawned: true,
                    objects: vec![
                        eve_db::DungeonRuntimeObject {
                            ball_id: dungeon_relay_ball_id,
                            type_id: 23,
                            name: "Deadspace Relay Beacon".into(),
                            is_container: false,
                            spawned: true,
                            destroyed: false,
                            ..Default::default()
                        },
                        eve_db::DungeonRuntimeObject {
                            ball_id: dungeon_strongbox_id,
                            type_id: 23,
                            name: "Overseer Strongbox".into(),
                            is_container: true,
                            spawned: true,
                            destroyed: false,
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
        // 1b. Completed (loot-grace, not despawned) dungeon container must also survive.
        snap.dungeon_runtime.instances.insert(
            991_002,
            eve_db::DungeonRuntimeInstance {
                instance_id: 991_002,
                dungeon_id: 99,
                dungeon_name: "Finished Site".into(),
                solar_system_id: sys_id,
                completed: true,
                despawned: false,
                rooms: vec![eve_db::DungeonRuntimeRoom {
                    room_index: 1,
                    room_id: 9901,
                    spawned: true,
                    objects: vec![eve_db::DungeonRuntimeObject {
                        ball_id: dungeon_grace_can_id,
                        type_id: 23,
                        name: "Grace Strongbox".into(),
                        is_container: true,
                        spawned: true,
                        destroyed: false,
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            },
        );

        // 2. Active Homefront Raid (depot + dropped crate) and SalvageResearch (wreck).
        snap.dungeon_runtime.homefront_runtimes.insert(
            992_001,
            eve_db::HomefrontRuntimeRecord {
                instance_id: 992_001,
                solar_system_id: sys_id,
                spawned_ball_ids: vec![homefront_depot_id, homefront_crate_id],
                progress: eve_db::HomefrontProgressRecord::Raid {
                    haulers_spawned: 1,
                    haulers_destroyed: 1,
                    haulers_escaped: 0,
                    active_hauler_ball_id: None,
                    active_hauler_tackled: false,
                    active_hauler_escape_at_sec: 0,
                    freighter_ball_id: 992_101,
                    delivery_depot_ball_id: homefront_depot_id,
                    dropped_crate_ball_ids: vec![homefront_crate_id],
                    dropped_crate_item_ids: Vec::new(),
                    cargo_dropped: 1,
                    cargo_delivered: 0,
                    required_deliveries: 4,
                },
                ..Default::default()
            },
        );
        snap.dungeon_runtime.homefront_runtimes.insert(
            992_002,
            eve_db::HomefrontRuntimeRecord {
                instance_id: 992_002,
                solar_system_id: sys_id,
                spawned_ball_ids: vec![homefront_wreck_id],
                progress: eve_db::HomefrontProgressRecord::SalvageResearch {
                    werpost_ball_id: 992_201,
                    wreck_ball_ids: vec![homefront_wreck_id],
                    wrecks_salvaged: 0,
                    total_wrecks: 1,
                    werpost_activated: false,
                },
                ..Default::default()
            },
        );

        // 3. Active Exploration site hackable container + active SpewedLootCan + scooped SpewedLootCan.
        let mut exp_reg = crate::services::pve_exploration::PveExplorationRegistry::default();
        exp_reg.sites_by_system.insert(
            sys_id,
            vec![crate::services::pve_exploration::PveSiteInstance {
                site_id: "DAT-TEST-1".into(),
                dungeon_id: 1133,
                dungeon_name: "Digital Plexus".into(),
                solar_system_id: sys_id,
                site_category: "Data".into(),
                hackable_can_ids: vec![exp_site_can_id],
                created_unix: now,
                lifetime_seconds: 86_400,
                ..Default::default()
            }],
        );
        exp_reg.spewed_cans.insert(
            active_spew_can_id,
            crate::services::pve_exploration::SpewedLootCan {
                can_item_id: active_spew_can_id,
                parent_container_id: exp_site_can_id,
                solar_system_id: sys_id,
                position: [1_000.0, 0.0, 0.0],
                loot_type_id: 34,
                loot_quantity: 10,
                spawned_at_sec: now,
                despawn_at_sec: now + 60,
                scooped: false,
            },
        );
        exp_reg.spewed_cans.insert(
            scooped_spew_can_id,
            crate::services::pve_exploration::SpewedLootCan {
                can_item_id: scooped_spew_can_id,
                parent_container_id: exp_site_can_id,
                solar_system_id: sys_id,
                position: [1_500.0, 0.0, 0.0],
                loot_type_id: 34,
                loot_quantity: 10,
                spawned_at_sec: now,
                despawn_at_sec: now + 60,
                scooped: true,
            },
        );
        snap.owner_notes.insert(
            crate::services::pve_exploration::PVE_EXPLORATION_NOTE_ID,
            eve_db::OwnerNoteRecord {
                note_id: crate::services::pve_exploration::PVE_EXPLORATION_NOTE_ID,
                character_id: -82,
                item_id: 0,
                label: "pve_exploration_registry".into(),
                note: serde_json::to_string(&exp_reg).unwrap(),
                timestamp_unix: now,
            },
        );

        // 4. Active Seasonal Event site relay (`type_id == 23` transient item + ballpark ball).
        snap.seasons_and_campaigns.season_configuration = Some(eve_db::SeasonConfig {
            season_id: 77,
            start_time_ft: now_ft - 10_000_000,
            end_time_ft: now_ft + 10_000_000_000,
            ..Default::default()
        });
        snap.cosmic_anomalies.entry(sys_id).or_default().push(
            eve_db::CosmicAnomalyRecord {
                anomaly_id: "dng-9010-5501".into(),
                solar_system_id: sys_id,
                anomaly_type: "SeasonalEventSite".into(),
                name: "Test Seasonal Site".into(),
                position: [5_000.0, 0.0, 0.0],
                signal_strength: 1.0,
                created_unix: now,
                lifetime_seconds: 86_400,
                cleared: false,
                ..Default::default()
            },
        );
        snap.pve_special_sites.seasonal_event_sites.entry(sys_id).or_default().push(
            eve_db::SeasonalEventSiteRecord {
                instance_id: 5501,
                season_id: 77,
                dungeon_id: 9010,
                dungeon_name: "Test Seasonal Site".into(),
                solar_system_id: sys_id,
                window_start_ft: now_ft - 10_000_000,
                window_end_ft: now_ft + 10_000_000_000,
                boss_npc_ball_id: 910_000_901,
                boss_type_id: 29_768,
                completed: false,
                ..Default::default()
            },
        );
        let seasonal_details = std::collections::BTreeMap::from([(
            5501_i64,
            crate::services::pve_special_sites_combat::SeasonalSiteDetails {
                instance_id: 5501,
                dungeon_id: 9010,
                dungeon_name: "Test Seasonal Site".into(),
                relay_ball_id: seasonal_relay_id,
                relay_type_id: 23,
                exploration_site_id: "SHK-9010-5501".into(),
                ..Default::default()
            },
        )]);
        crate::services::pve_special_sites_combat::save_seasonal_site_details_map(
            snap,
            &seasonal_details,
        );
        snap.insert_transient_item(eve_db::InventoryItemRecord {
            item_id: seasonal_relay_id,
            type_id: 23,
            owner_id: 1,
            location_id: i64::from(sys_id),
            flag: eve_db::InventoryFlag::None,
            quantity: 1,
            singleton: true,
            ..Default::default()
        });

        // Insert items + container_lifetimes entries for itemized protected objects and regular junk.
        for &(id, tid) in &[
            (dungeon_strongbox_id, 23_u32),
            (dungeon_grace_can_id, 23_u32),
            (homefront_depot_id, 23_u32),
            (homefront_crate_id, 23_u32),
            (homefront_wreck_id, 81_438_u32),
            (exp_site_can_id, 23_u32),
            (active_spew_can_id, 3_293_u32),
            (scooped_spew_can_id, 3_293_u32),
            (disposable_jetcan_id, 23_u32),
            (disposable_wreck_id, 26_557_u32),
        ] {
            snap.items.insert(
                id,
                eve_db::InventoryItemRecord {
                    item_id: id,
                    type_id: tid,
                    owner_id: cid,
                    location_id: i64::from(sys_id),
                    flag: eve_db::InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            snap.combat_crimewatch_state.as_inner_mut().container_lifetimes.insert(
                id,
                eve_db::PersistedContainerLifetimeEntry {
                    item_id: id,
                    solar_system_id: sys_id,
                    type_id: tid,
                    owner_id: cid,
                    created_unix: now,
                    lifetime_secs: 7_200,
                    is_abandoned: false,
                },
            );
        }
    });

    for &(id, tid, gid) in &[
        (dungeon_relay_ball_id, 23_u32, 12_u32),
        (dungeon_strongbox_id, 23, 12),
        (dungeon_grace_can_id, 23, 12),
        (homefront_depot_id, 23, 12),
        (homefront_crate_id, 23, 12),
        (homefront_wreck_id, 81_438, 186),
        (exp_site_can_id, 23, 12),
        (active_spew_can_id, 3_293, 12),
        (scooped_spew_can_id, 3_293, 12),
        (seasonal_relay_id, 23, 12),
        (disposable_jetcan_id, 23, 12),
        (disposable_ball_only_jetcan_id, 23, 12),
        (disposable_wreck_id, 26_557, 186),
    ] {
        sys.spawn_ball_with_meta(
            make_test_ball(id, tid, DVec3::new((id % 100) as f64 * 500.0, 0.0, 0.0)),
            eve_destiny::CombatState::default(),
            SlimItemMeta {
                group_id: gid,
                category_id: 2,
                owner_id: cid,
                ..Default::default()
            },
        )
        .await
        .expect("spawn ball");
    }

    let mut sess = SessionState::new(777_199);
    sess.user_id = Some(1);
    sess.character_id = Some(cid);
    sess.solar_system_id = Some(sys_id);

    let cleared = handle_gm_soak_slash_cmd(&ctx, &sess, cid, "/sysjunkclear")
        .await
        .expect("matched")
        .expect("/sysjunkclear");
    assert_eq!(cleared.dict_get("wrecksPurged").and_then(PyRep::as_i64), Some(1));
    assert_eq!(cleared.dict_get("jetcansPurged").and_then(PyRep::as_i64), Some(3));
    assert_eq!(cleared.dict_get("totalPurged").and_then(PyRep::as_i64), Some(4));

    let protected_ids = [
        dungeon_relay_ball_id,
        dungeon_strongbox_id,
        dungeon_grace_can_id,
        homefront_depot_id,
        homefront_crate_id,
        homefront_wreck_id,
        exp_site_can_id,
        active_spew_can_id,
        seasonal_relay_id,
    ];
    let purged_ids = [
        scooped_spew_can_id,
        disposable_jetcan_id,
        disposable_ball_only_jetcan_id,
        disposable_wreck_id,
    ];
    ctx.db.with_snapshot(|snap| {
        for &id in &[
            dungeon_strongbox_id,
            dungeon_grace_can_id,
            homefront_depot_id,
            homefront_crate_id,
            homefront_wreck_id,
            exp_site_can_id,
            active_spew_can_id,
        ] {
            assert!(snap.items.contains_key(&id), "protected PvE item {id} must survive");
        }
        for &id in &purged_ids {
            assert!(!snap.items.contains_key(&id), "junk item {id} must be purged");
        }
    });
    let ball_status = sys
        .test_with_ballpark_async(move |bp| {
            let kept = protected_ids
                .iter()
                .all(|id| bp.balls.contains_key(id));
            let removed = purged_ids
                .iter()
                .all(|id| !bp.balls.contains_key(id));
            (kept, removed)
        })
        .await;
    assert_eq!(ball_status, (true, true));

    // Once the PvE sites are finished/despawned/cleared/expired, /sysjunkclear can purge leftovers.
    ctx.db.with_mut_snapshot(|snap| {
        for inst in snap.dungeon_runtime.instances.values_mut() {
            inst.despawned = true;
        }
        for hf in snap.dungeon_runtime.homefront_runtimes.values_mut() {
            hf.completed = true;
        }
        if let Some(note) = snap
            .owner_notes
            .get_mut(&crate::services::pve_exploration::PVE_EXPLORATION_NOTE_ID)
        {
            let mut reg: crate::services::pve_exploration::PveExplorationRegistry =
                serde_json::from_str(&note.note).unwrap();
            for site in reg.sites_by_system.values_mut().flatten() {
                site.cleared = true;
            }
            for can in reg.spewed_cans.values_mut() {
                can.despawn_at_sec = now;
            }
            note.note = serde_json::to_string(&reg).unwrap();
        }
        if let Some(sites) = snap.pve_special_sites.seasonal_event_sites.get_mut(&sys_id) {
            for site in sites {
                site.completed = true;
            }
        }
    });

    let cleared_after = handle_gm_soak_slash_cmd(&ctx, &sess, cid, "/sysjunkclear")
        .await
        .expect("matched")
        .expect("/sysjunkclear after site completion");
    assert_eq!(cleared_after.dict_get("wrecksPurged").and_then(PyRep::as_i64), Some(1));
    assert_eq!(cleared_after.dict_get("jetcansPurged").and_then(PyRep::as_i64), Some(8));
    assert_eq!(cleared_after.dict_get("totalPurged").and_then(PyRep::as_i64), Some(9));
}

#[tokio::test]
async fn gm_soak_cold_and_stopped_system_return_promptly_without_spawning() {
    use crate::system_actor::SystemLifecycleState;

    let ctx = crate::test_helpers::test_ctx();
    let stopped_sys = 30_000_142_u32;
    let cold_sys = 30_000_144_u32;
    let _ = ctx.systems.get_or_spawn(stopped_sys);
    assert!(ctx.systems.stop_system(stopped_sys).await);
    for sys in [stopped_sys, cold_sys] {
        step_gm_soak_and_deadwarp_for_system(&ctx, sys);
        assert_eq!(ctx.systems.system_lifecycle_state(sys), SystemLifecycleState::Cold);
        assert!(ctx.systems.get_handle(sys).is_none());
        assert!(!ctx.systems.is_system_loaded(sys));
    }
}
