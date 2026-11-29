use super::*;
use crate::system_actor::{AsteroidState, DEFAULT_DOWNTIME_UTC_SECS_OF_DAY};
use eve_db::ServerClock;
use eve_destiny::{Ball, Ballpark, DestinyEvent, MovementMode, SlimItemMeta};
use eve_sde::{InvType, SdeRegistry, SolarSystem, StargateJump, StationInfo};
use glam::DVec3;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

fn make_inv_type(type_id: u32, group_id: u32, category_id: u32, radius: f64, mass: f64, volume: f64) -> InvType {
    InvType {
        type_id,
        group_id,
        category_id,
        name: format!("Type-{type_id}"),
        mass,
        volume,
        capacity: 0.0,
        portion_size: 1,
        radius,
        base_price: 100.0,
        published: true,
        market_group_id: None,
        race_id: None,
        faction_id: None,
        variation_parent_type_id: None,
        description_id: None,
        icon_id: None,
        graphic_id: None,
        sound_id: None,
        meta_group_id: None,
        meta_level: None,
        tech_level: Some(1),
        default_effect_id: None,
        description: String::new(),
        effect_ids: Vec::new(),
        default_attributes: HashMap::new(),
    }
}

fn make_test_belt_sde() -> Arc<SdeRegistry> {
    let mut sde = SdeRegistry::with_canonical_seed();
    sde.types.insert(6, make_inv_type(6, 6, 2, 50_000.0, 1.0e20, 1.0e12));
    sde.types.insert(15, make_inv_type(15, 9, 3, 1_500.0, 1.0e12, 1.0e9));
    sde.types.insert(16, make_inv_type(16, 10, 2, 12_000.0, 1.0e12, 1.0e9));
    sde.types.insert(1529, make_inv_type(1529, 15, 3, 25_000.0, 1.0e15, 1.0e12));
    sde.types.insert(1230, make_inv_type(1230, 462, 25, 250.0, 1.0e6, 0.1)); // Veldspar
    sde.types.insert(16264, make_inv_type(16264, 465, 25, 450.0, 1.0e6, 1_000.0)); // Blue Ice (group 465)

    let station_info = StationInfo {
        station_id: 60_999_001,
        solar_system_id: 30_009_999,
        constellation_id: 20_009_999,
        region_id: 10_009_999,
        station_type_id: 1529,
        name: "TestSystem IV - Caldari Navy Assembly Plant".into(),
        position: DVec3::new(3.0e9, 1.0e8, -2.0e9),
        owner_corporation_id: 1_000_009,
        owner_faction_id: Some(500_001),
        operation_id: 1,
        reprocessing_efficiency: 0.5,
        reprocessing_stations_take: 0.05,
        is_conquerable: false,
        orbit_id: None,
        has_clone_bay: true,
    };
    sde.stations.insert(60_999_001, station_info.clone());
    sde.solar_systems.insert(
        30_009_999,
        SolarSystem {
            solar_system_id: 30_009_999,
            constellation_id: 20_009_999,
            region_id: 10_009_999,
            name: "TestSystem".into(),
            security_status: 0.75,
            radius: 1.0e12,
            galactic_pos_ly: [0.0, 0.0, 0.0],
            planet_ids: vec![40_999_001],
            stations: vec![station_info],
            wormhole_class_id: None,
        },
    );
    sde.jumps.insert(
        50_999_001,
        StargateJump {
            stargate_id: 50_999_001,
            from_solar_system_id: 30_009_999,
            to_solar_system_id: 30_000_142,
            destination_stargate_id: 50_000_001,
            position: DVec3::new(-2.0e9, 0.0, 1.0e9),
        },
    );
    Arc::new(sde)
}

#[test]
fn populate_celestials_belts_and_slim_meta_cover_all_entity_categories() {
    let sde = make_test_belt_sde();
    let sde_opt = Some(sde.clone());
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let db_opt = Some(db);
    let mut bp = Ballpark::new(30_009_999);
    let mut asteroids = HashMap::new();
    let mut templates = HashMap::new();

    populate_system_celestials(&mut bp, 30_009_999, &sde);
    assert_eq!(bp.constellation_id, 20_009_999);
    assert!(bp.balls.contains_key(&50_999_001));
    assert!(bp.balls.contains_key(&60_999_001));
    assert_eq!(
        bp.ball_slim_meta.get(&50_999_001).and_then(|m| m.jump_target),
        Some((50_000_001, 30_000_142))
    );

    // Also populate Jita (30_000_142) if SDE has belts to exercise real belt ore spawning
    let spawned = populate_asteroid_belt_entities(&mut bp, 30_000_142, &sde);
    let populated = reconcile_spawned_belt_asteroids(
        &mut bp,
        30_000_142,
        spawned,
        &mut asteroids,
        &mut templates,
        &db_opt,
        86_400,
        DEFAULT_DOWNTIME_UTC_SECS_OF_DAY,
    );
    assert_eq!(populated.len(), asteroids.len());

    // Add dynamic balls across ship (6), drone (18), wreck (22), container (23), deployable (49)
    let dynamic_specs = [7001i64, 7002i64, 7003i64, 7004i64, 7005i64];
    for (idx, bid) in dynamic_specs.into_iter().enumerate() {
        let cat = [6u32, 18, 22, 23, 49][idx];
        bp.add_ball(Ball {
            id: bid,
            type_id: 587,
            position: DVec3::new(bid as f64, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 2.0,
            mass: 1.0e6,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        });
        bp.ball_slim_meta.insert(
            bid,
            SlimItemMeta {
                group_id: 25,
                category_id: cat,
                owner_id: 90_000_001,
                char_id: (cat == 6).then_some(90_000_001),
                corp_id: 98_000_001,
                alliance_id: 99_000_001,
                security_status: 2.5,
                ..Default::default()
            },
        );
    }

    // Remove metadata on 7001 then call ensure_default_slim_meta to verify default insertion
    bp.ball_slim_meta.remove(&7001);
    let b7001 = bp.balls[&7001].clone();
    ensure_default_slim_meta(&mut bp, &b7001, &sde_opt);
    assert!(bp.ball_slim_meta.contains_key(&7001));

    let broadcast = build_tick_broadcast(
        30_009_999,
        &mut bp,
        vec![DestinyEvent::RemoveBall { ball_id: 7002 }],
    );
    assert_eq!(broadcast.solar_system_id, 30_009_999);
    assert_eq!(broadcast.events.len(), 6);
}

#[test]
fn mining_waste_depletion_respawn_and_downtime_belt_restore_work_end_to_end() {
    let sde = make_test_belt_sde();
    let sde_opt = Some(sde);
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let db_opt = Some(db.clone());
    let rng = crate::rng::MechanicRng::seeded(7);
    let interval_atomic = AtomicU64::new(86_400);
    let downtime_atomic = AtomicU64::new(DEFAULT_DOWNTIME_UTC_SECS_OF_DAY);

    let mut bp = Ballpark::new(30_009_999);
    let mut asteroids = HashMap::new();
    let mut templates = HashMap::new();

    // Two regular belt asteroids (belt 40_999_002) and one ice-belt asteroid (group 465, belt 40_999_003)
    for (ast_id, belt_id, type_id, units) in [
        (8001i64, 40_999_002i64, 1230u32, 100u64),
        (8002i64, 40_999_002i64, 1230u32, 50u64),
        (8003i64, 40_999_003i64, 16264u32, 40u64),
    ] {
        let ast = AsteroidState {
            asteroid_id: ast_id,
            belt_id,
            type_id,
            initial_units: units,
            remaining_units: units,
            unit_volume: 10.0,
            depleted: false,
            respawn_at_tick: None,
        };
        let ball = Ball {
            id: ast_id,
            type_id,
            position: DVec3::new(ast_id as f64 * 100.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1.0e8,
            radius: 250.0,
            speed_fraction: 0.0,
            mode: MovementMode::Rigid,
        };
        bp.add_ball(ball.clone());
        ensure_default_slim_meta(&mut bp, &ball, &sde_opt);
        asteroids.insert(ast_id, ast.clone());
        templates.insert(ast_id, (ast, ball));
    }

    // 1. Mine 8001 with 100% waste probability: 30 mined + 30 wasted = 40 remaining
    let r1 = handle_mine_asteroid(
        30_009_999,
        8001,
        30,
        1.0,
        true,
        &mut bp,
        &mut asteroids,
        &rng,
        &db_opt,
        &interval_atomic,
        &downtime_atomic,
    )
    .expect("first mine succeeds");
    assert_eq!(r1.mined_units, 30);
    assert_eq!(r1.wasted_units, 30);
    assert_eq!(r1.remaining_units, 40);
    assert!(!r1.depleted);

    // 2. Deplete 8001; belt is NOT yet fully depleted because 8002 still has 50 units
    let r2 = handle_mine_asteroid(
        30_009_999,
        8001,
        40,
        0.0,
        true,
        &mut bp,
        &mut asteroids,
        &rng,
        &db_opt,
        &interval_atomic,
        &downtime_atomic,
    )
    .expect("deplete 8001 succeeds");
    assert!(r2.depleted);
    assert!(!bp.balls.contains_key(&8001));
    assert!(asteroids[&8001].respawn_at_tick.is_none());

    // 3. Mining an already-depleted asteroid returns Err
    assert!(handle_mine_asteroid(
        30_009_999,
        8001,
        10,
        0.0,
        true,
        &mut bp,
        &mut asteroids,
        &rng,
        &db_opt,
        &interval_atomic,
        &downtime_atomic,
    )
    .is_err());

    // 4. Mining nonexistent asteroid returns Err
    assert!(handle_mine_asteroid(
        30_009_999,
        999_999,
        10,
        0.0,
        true,
        &mut bp,
        &mut asteroids,
        &rng,
        &db_opt,
        &interval_atomic,
        &downtime_atomic,
    )
    .is_err());

    // 5. Deplete 8002 -> entire belt 40_999_002 is now depleted and schedules respawn_at_tick
    let r3 = handle_mine_asteroid(
        30_009_999,
        8002,
        100,
        0.0,
        true,
        &mut bp,
        &mut asteroids,
        &rng,
        &db_opt,
        &interval_atomic,
        &downtime_atomic,
    )
    .expect("deplete 8002 succeeds");
    assert_eq!(r3.mined_units, 50);
    assert!(r3.depleted);
    assert!(asteroids[&8001].respawn_at_tick.is_some());
    assert!(asteroids[&8002].respawn_at_tick.is_some());

    // 6. Partially mine ice block 8003 so downtime restores all 3 (both belt rocks + ice block)
    let _ = handle_mine_asteroid(
        30_009_999,
        8003,
        15,
        0.0,
        true,
        &mut bp,
        &mut asteroids,
        &rng,
        &db_opt,
        &interval_atomic,
        &downtime_atomic,
    )
    .expect("partial ice mine succeeds");

    let restored = respawn_depleted_belts_on_downtime_inner(
        &mut bp,
        &mut asteroids,
        &templates,
        &sde_opt,
        &db_opt,
    );
    assert_eq!(restored, 3);
    assert_eq!(asteroids[&8001].remaining_units, 100);
    assert_eq!(asteroids[&8002].remaining_units, 50);
    assert_eq!(asteroids[&8003].remaining_units, 40);

    // 7. Also test time-driven respawn_due_asteroids when entire belt (8001 + 8002) is depleted & due
    for ast_id in [8001i64, 8002i64] {
        asteroids.get_mut(&ast_id).unwrap().remaining_units = 0;
        asteroids.get_mut(&ast_id).unwrap().depleted = true;
        asteroids.get_mut(&ast_id).unwrap().respawn_at_tick = Some(1);
        let _ = bp.remove_ball(ast_id);
    }
    let due_count = respawn_due_asteroids(&mut bp, &mut asteroids, &templates, &sde_opt, &db_opt);
    assert_eq!(due_count.len(), 2);
    assert_eq!(asteroids[&8001].remaining_units, 100);
    assert_eq!(asteroids[&8002].remaining_units, 50);
}

#[test]
fn sync_player_slim_items_updates_corp_alliance_and_security_status() {
    let db = Arc::new(eve_db::WorldRepository::with_demo_seed());
    let char_id = db
        .with_snapshot(|snap| snap.characters.keys().next().copied())
        .expect("demo seed has a character");
    let (corp_id, alliance_id, sec) = db
        .get_character(char_id)
        .map(|c| (c.corporation_id, c.alliance_id.unwrap_or(0), c.security_status))
        .expect("character lookup");

    let mut bp = Ballpark::new(30_000_142);
    bp.add_ball(Ball {
        id: 10_001,
        type_id: 587,
        position: DVec3::ZERO,
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 1.0,
        mass: 1_000_000.0,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    });
    let mut initial_events = BTreeMap::new();
    initial_events.insert(10_001i64, Vec::new());
    bp.observer_events = initial_events;
    bp.ball_slim_meta.insert(
        10_001,
        SlimItemMeta {
            category_id: 6,
            group_id: 25,
            char_id: Some(char_id),
            owner_id: char_id,
            corp_id: corp_id + 999,
            alliance_id,
            security_status: sec + 1.0,
            ..Default::default()
        },
    );

    sync_player_slim_items(&mut bp, &Some(db));
    let updated = bp.ball_slim_meta.get(&10_001).expect("slim meta present");
    assert_eq!(updated.corp_id, corp_id);
    assert!((updated.security_status - sec).abs() < 1e-6);
}

#[test]
fn asteroid_depletion_and_downtime_restore_preserve_lod0_hibernation_and_notify_observers() {
    let sde = make_test_belt_sde();
    let sde_opt = Some(sde.clone());
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let db_opt = Some(db);
    let rng = crate::rng::MechanicRng::seeded(11);
    let interval_atomic = AtomicU64::new(86_400);
    let downtime_atomic = AtomicU64::new(DEFAULT_DOWNTIME_UTC_SECS_OF_DAY);

    let mut bp = Ballpark::new(30_009_999);
    populate_system_celestials(&mut bp, 30_009_999, &sde);
    assert!(!bp.has_dynamic_balls());

    let mut asteroids = HashMap::new();
    let mut templates = HashMap::new();
    let ast_id = 750_999_001i64;
    let belt_id = 40_999_050i64;
    let ast = AsteroidState {
        asteroid_id: ast_id,
        belt_id,
        type_id: 1230,
        initial_units: 50,
        remaining_units: 50,
        unit_volume: 0.1,
        depleted: false,
        respawn_at_tick: None,
    };
    let ast_ball = Ball {
        id: ast_id,
        type_id: 1230,
        position: DVec3::new(5_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 0.0,
        inertia: 0.0,
        mass: 1.0e8,
        radius: 200.0,
        speed_fraction: 0.0,
        mode: MovementMode::Rigid,
    };
    bp.add_static_ball_with_meta(
        ast_ball.clone(),
        SlimItemMeta {
            group_id: 462,
            category_id: 25,
            owner_id: 1,
            name: Some("Veldspar".into()),
            ..Default::default()
        },
    );
    asteroids.insert(ast_id, ast.clone());
    templates.insert(ast_id, (ast, ast_ball));

    // Populated static asteroid keeps `has_dynamic_balls() == false` so empty systems hibernate at LOD 0.
    assert!(!bp.has_dynamic_balls());
    assert!(bp.is_static_ball(ast_id));

    // Spawn a live miner ship on grid; depleting the static asteroid must emit `RemoveBall` to the miner,
    // and downtime belt restoration must emit `AddBalls2` with `MovementMode::Rigid`.
    let miner_id = 91_001i64;
    bp.add_ball(Ball {
        id: miner_id,
        type_id: 32_880,
        position: DVec3::new(4_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 180.0,
        inertia: 3.0,
        mass: 4_000_000.0,
        radius: 80.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    });
    assert!(bp.has_dynamic_balls());
    bp.drain_all_observer_events();

    let res = handle_mine_asteroid(
        30_009_999,
        ast_id,
        50,
        0.0,
        true,
        &mut bp,
        &mut asteroids,
        &rng,
        &db_opt,
        &interval_atomic,
        &downtime_atomic,
    )
    .expect("deplete asteroid");
    assert!(res.depleted);
    assert!(!bp.balls.contains_key(&ast_id));
    let deplete_evs = bp.drain_observer_events(miner_id);
    assert!(deplete_evs
        .iter()
        .any(|e| matches!(e, DestinyEvent::RemoveBalls { ball_ids } if ball_ids == &[ast_id])));

    let restored = respawn_depleted_belts_on_downtime_inner(
        &mut bp,
        &mut asteroids,
        &templates,
        &sde_opt,
        &db_opt,
    );
    assert_eq!(restored, 1);
    assert_eq!(bp.balls[&ast_id].mode, MovementMode::Rigid);
    assert!(bp.is_static_ball(ast_id));
    let respawn_evs = bp.drain_observer_events(miner_id);
    assert!(respawn_evs.iter().any(|e| {
        matches!(
            e,
            DestinyEvent::AddBalls2 { balls }
                if balls.iter().any(|b| b.id == ast_id && b.mode == MovementMode::Rigid)
        )
    }));

    // Removing the miner returns the system to `has_dynamic_balls() == false` (LOD 0 hibernation).
    bp.remove_ball(miner_id);
    assert!(!bp.has_dynamic_balls());

    // Stationary helper pins wrecks/jetcans/deployables while leaving mobile ships/drones free.
    let wreck_ball = Ball {
        id: 92_001,
        type_id: 26_557,
        position: DVec3::ZERO,
        velocity: DVec3::ZERO,
        max_velocity: 0.0,
        inertia: 1.0,
        mass: 10_000.0,
        radius: 50.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    assert!(should_pin_stationary_ball(&wreck_ball, None));
    assert!(should_pin_stationary_ball(
        &wreck_ball,
        Some(&SlimItemMeta {
            category_id: 22,
            ..Default::default()
        })
    ));
    let ship_ball = Ball {
        max_velocity: 300.0,
        type_id: 587,
        ..wreck_ball.clone()
    };
    assert!(!should_pin_stationary_ball(&ship_ball, None));
    assert!(!should_pin_stationary_ball(
        &ship_ball,
        Some(&SlimItemMeta {
            category_id: 6,
            ..Default::default()
        })
    ));
}

#[test]
fn stargate_slim_items_emit_faction_ids_in_empire_and_none_in_nullsec() {
    use eve_destiny::wire::slim_item_dict;
    use eve_proto::PyRep;

    let sde = SdeRegistry::with_canonical_seed();

    let extract_owner = |dict: &PyRep, key: &str| -> PyRep {
        let PyRep::Dict(entries) = dict else {
            panic!("expected SlimItem Dict, got {dict:?}");
        };
        entries
            .iter()
            .find(|(k, _)| matches!(k, PyRep::String(s) if s == key))
            .map(|(_, v)| v.clone())
            .expect("missing slim key")
    };

    // 1. Jita (30000142) stargates carry empire faction IDs (> 1) on originSystemOwnerID & destinationSystemOwnerID
    let mut jita_bp = Ballpark::new(30_000_142);
    populate_system_celestials(&mut jita_bp, 30_000_142, &sde);
    let jita_gates: Vec<_> = jita_bp
        .balls
        .values()
        .filter(|b| jita_bp.ball_group_id(b.id) == Some(10))
        .collect();
    assert!(!jita_gates.is_empty(), "Jita must have stargates");
    for gate in jita_gates {
        let meta = jita_bp.ball_slim_meta(gate.id).expect("gate meta");
        let slim = slim_item_dict(gate, meta);
        let orig = extract_owner(&slim, "originSystemOwnerID");
        let dest = extract_owner(&slim, "destinationSystemOwnerID");
        assert!(
            matches!(orig, PyRep::Integer(id) if id > 500_000),
            "Jita stargate originSystemOwnerID must be real faction (> 500000), got {orig:?}"
        );
        assert!(
            matches!(dest, PyRep::Integer(id) if id > 500_000),
            "Jita->empire stargate destinationSystemOwnerID must be real faction (> 500000), got {dest:?}"
        );
    }

    // 2. Nullsec OEG-K9 (30000439) has no NPC faction -> both keys must be PyRep::None, never Integer(1)
    let mut null_bp = Ballpark::new(30_000_439);
    populate_system_celestials(&mut null_bp, 30_000_439, &sde);
    let null_gates: Vec<_> = null_bp
        .balls
        .values()
        .filter(|b| null_bp.ball_group_id(b.id) == Some(10))
        .collect();
    assert!(!null_gates.is_empty(), "OEG-K9 must have stargates");
    for gate in null_gates {
        let meta = null_bp.ball_slim_meta(gate.id).expect("null gate meta");
        let slim = slim_item_dict(gate, meta);
        assert_eq!(
            extract_owner(&slim, "originSystemOwnerID"),
            PyRep::None,
            "nullsec stargate originSystemOwnerID must be None, never Integer(1)"
        );
        assert_eq!(
            extract_owner(&slim, "destinationSystemOwnerID"),
            PyRep::None,
            "nullsec stargate destinationSystemOwnerID must be None, never Integer(1)"
        );
    }
}

#[tokio::test]
async fn step_manual_and_fast_forward_preserve_pending_set_state_observer_queue() {
    let reg = crate::system_actor::SystemRegistry::new();
    let sys = reg.get_or_spawn(30_000_142);

    let ship_init = 200_092_496i64;
    let ship_ready = 200_092_497i64;
    for (id, x) in [(ship_init, 0.0), (ship_ready, 1_500.0)] {
        sys.spawn_ball(Ball {
            id,
            type_id: 587,
            position: DVec3::new(x, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 2.0,
            mass: 1_000_000.0,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await
        .unwrap();
    }

    // Drain initial spawn events on both ships, then queue SetState on `ship_init`
    // while queuing a normal movement event on `ship_ready`.
    let _ = sys.drain_observer_updates(ship_init).await.unwrap();
    let _ = sys.drain_observer_updates(ship_ready).await.unwrap();
    sys.push_set_state(ship_init).await.unwrap();
    sys.set_movement_mode(
        ship_init,
        MovementMode::GotoDirection {
            direction: DVec3::X,
        },
    )
    .await
    .unwrap();
    sys.set_speed_fraction(ship_init, 1.0).await.unwrap();

    // 1. 1 Hz StepManual must drain `ship_ready`'s peer events into TickBroadcast
    //    WITHOUT stealing `ship_init`'s pending SetState queue (#802).
    let bcast = sys.step_manual(1.0).await.unwrap();
    assert!(
        !bcast.observer_events.contains_key(&ship_init),
        "build_tick_broadcast must not steal observer queue containing pending SetState"
    );
    assert!(
        bcast.observer_events.contains_key(&ship_ready),
        "ready peer without SetState must still be drained on 1 Hz tick"
    );

    // 2. fast_forward_clock must also preserve `ship_init`'s SetState at index 0.
    sys.fast_forward_clock(ship_init, 8).await.unwrap();

    let (_tick, init_evs, _pyrep) = sys.drain_observer_updates(ship_init).await.unwrap();
    assert!(
        matches!(
            init_evs.first(),
            Some(DestinyEvent::SetState {
                observer_ball_id
            }) if *observer_ball_id == ship_init
        ),
        "SetState must remain at index 0 after StepManual + fast_forward_clock, got {init_evs:?}"
    );
}

#[test]
fn build_tick_broadcast_skips_empty_and_set_state_observers_and_drains_ready() {
    let mut bp = Ballpark::new(30_000_142);
    bp.current_tick = 42;
    bp.observer_events.insert(101, Vec::new());
    bp.observer_events.insert(
        102,
        vec![
            DestinyEvent::SetState {
                observer_ball_id: 102,
            },
            DestinyEvent::Stop { ball_id: 102 },
        ],
    );
    bp.observer_events
        .insert(103, vec![DestinyEvent::Stop { ball_id: 103 }]);
    bp.observer_events
        .insert(104, vec![DestinyEvent::Stop { ball_id: 104 }]);
    bp.pending_handoff_observers.insert(104);

    let bcast = build_tick_broadcast(30_000_142, &mut bp, Vec::new());
    assert_eq!(bcast.tick, 42);
    assert!(!bcast.observer_events.contains_key(&101));
    assert!(!bcast.observer_events.contains_key(&102));
    assert_eq!(bp.observer_events.get(&102).map(Vec::len), Some(2));
    assert!(!bcast.observer_events.contains_key(&104));
    assert_eq!(bp.observer_events.get(&104).map(Vec::len), Some(1));
    assert_eq!(bcast.observer_events.get(&103).map(Vec::len), Some(1));
    assert!(bcast.observer_updates_pyrep.contains_key(&103));
    assert_eq!(bp.drain_observer_events(104).len(), 1);
    assert!(!bp.pending_handoff_observers.contains(&104));
}

#[test]
fn belt_asteroid_base_id_restore_and_reconcile_spawned_belt_asteroids() {
    // 1. `belt_asteroid_base_id` three-branch solar_system_id mapping
    assert_eq!(belt_asteroid_base_id(30_000_144), 750_000_000);
    assert_eq!(belt_asteroid_base_id(30_000_142), 750_000_000 + 142 * 6_000);
    assert_eq!(belt_asteroid_base_id(31_000_005), 750_000_000 + 5_605 * 6_000);

    // 2. `restore_asteroid_from_template` resets remaining_units/depleted/respawn_at_tick and respawns ball
    let mut bp = Ballpark::new(30_000_142);
    let mut asteroids = HashMap::new();
    let orig_ast = AsteroidState {
        asteroid_id: 750_852_001,
        belt_id: 40_009_087,
        type_id: 1230,
        initial_units: 20_000,
        remaining_units: 0,
        unit_volume: 0.1,
        depleted: true,
        respawn_at_tick: Some(500),
    };
    let orig_ball = Ball {
        id: 750_852_001,
        type_id: 1230,
        position: DVec3::new(1_000.0, 2_000.0, 3_000.0),
        velocity: DVec3::ZERO,
        max_velocity: 0.0,
        inertia: 1.0,
        mass: 1.0e9,
        radius: 120.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    restore_asteroid_from_template(
        750_852_001,
        &orig_ast,
        &orig_ball,
        &mut bp,
        &mut asteroids,
        &None,
    );
    let restored = &asteroids[&750_852_001];
    assert_eq!(restored.remaining_units, 20_000);
    assert!(!restored.depleted);
    assert_eq!(restored.respawn_at_tick, None);
    assert!(bp.balls.contains_key(&750_852_001));

    // 3. `reconcile_spawned_belt_asteroids` reconciles DB quantities (depleted <= 0 vs partial > 0 vs newly seeded)
    let db = Arc::new(eve_db::WorldRepository::with_demo_seed());
    let ast1 = AsteroidState {
        asteroid_id: 750_852_010,
        belt_id: 40_009_087,
        type_id: 1230,
        initial_units: 10_000,
        remaining_units: 10_000,
        unit_volume: 0.1,
        depleted: false,
        respawn_at_tick: None,
    };
    let ast2 = AsteroidState {
        asteroid_id: 750_852_011,
        belt_id: 40_009_087,
        type_id: 1230,
        initial_units: 10_000,
        remaining_units: 10_000,
        unit_volume: 0.1,
        depleted: false,
        respawn_at_tick: None,
    };
    bp.add_static_ball_with_meta(
        Ball {
            id: 750_852_010,
            type_id: 1230,
            position: DVec3::new(100.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1.0e8,
            radius: 80.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
        SlimItemMeta::default(),
    );
    bp.add_static_ball_with_meta(
        Ball {
            id: 750_852_011,
            type_id: 1230,
            position: DVec3::new(200.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1.0e8,
            radius: 80.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
        SlimItemMeta::default(),
    );
    db.with_mut_snapshot(|snap| {
        snap.asteroids.insert(
            750_852_010,
            eve_db::AsteroidRecord {
                asteroid_id: 750_852_010,
                solar_system_id: 30_000_142,
                belt_id: 40_009_087,
                type_id: 1230,
                position: (100.0, 0.0, 0.0),
                quantity: 0,
                initial_quantity: 10_000,
                radius: 80.0,
            },
        );
        snap.asteroids.insert(
            750_852_011,
            eve_db::AsteroidRecord {
                asteroid_id: 750_852_011,
                solar_system_id: 30_000_142,
                belt_id: 40_009_087,
                type_id: 1230,
                position: (200.0, 0.0, 0.0),
                quantity: 4_321,
                initial_quantity: 10_000,
                radius: 80.0,
            },
        );
    });
    let mut templates = HashMap::new();
    let out = reconcile_spawned_belt_asteroids(
        &mut bp,
        30_000_142,
        vec![ast1, ast2],
        &mut asteroids,
        &mut templates,
        &Some(db),
        14_400,
        39_600,
    );
    assert_eq!(out.len(), 2);
    assert!(asteroids[&750_852_010].depleted);
    assert!(!bp.balls.contains_key(&750_852_010));
    assert_eq!(asteroids[&750_852_011].remaining_units, 4_321);
    assert!(bp.balls.contains_key(&750_852_011));
}

#[test]
fn build_tick_broadcast_evicts_dead_queues_and_matches_direct_encode() {
    let mut bp = Ballpark::new(30_000_142);
    bp.current_tick = 77;
    let shared_evs = vec![
        DestinyEvent::GotoDirection {
            ball_id: 201,
            direction: [1.0, 0.0, 0.0],
        },
        DestinyEvent::SetBallPosition {
            ball_id: 201,
            position: [125.0, -40.0, 12.5],
        },
    ];
    for id in [201_i64, 202, 203] {
        bp.add_ball(Ball {
            id,
            type_id: 587,
            position: DVec3::new(id as f64 * 100.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 3.0,
            mass: 1_000_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        });
    }
    bp.drain_all_observer_events();

    // Observers 201 & 202 share identical queue; 203 shares event 0 + has an extra event;
    // 999 is a dead ball not in `bp.balls` whose queue must be evicted after draining.
    bp.observer_events.insert(201, shared_evs.clone());
    bp.observer_events.insert(202, shared_evs.clone());
    bp.observer_events.insert(
        203,
        vec![shared_evs[0].clone(), DestinyEvent::Stop { ball_id: 203 }],
    );
    bp.observer_events
        .insert(999, vec![DestinyEvent::Stop { ball_id: 999 }]);

    let expected_201 = eve_destiny::wire::encode_destiny_updates(77, &shared_evs, Some(&bp));
    let expected_203 = eve_destiny::wire::encode_destiny_updates(
        77,
        &[shared_evs[0].clone(), DestinyEvent::Stop { ball_id: 203 }],
        Some(&bp),
    );

    let bcast = build_tick_broadcast(30_000_142, &mut bp, Vec::new());
    assert_eq!(bcast.observer_updates_pyrep.get(&201), Some(&expected_201));
    assert_eq!(bcast.observer_updates_pyrep.get(&202), Some(&expected_201));
    assert_eq!(bcast.observer_updates_pyrep.get(&203), Some(&expected_203));
    assert!(bcast.observer_events.contains_key(&999));
    assert!(
        !bp.observer_events.contains_key(&999),
        "dead ball observer queue must be evicted after one broadcast drain"
    );
    assert!(bp.observer_events.contains_key(&201));
}

#[test]
fn build_tick_broadcast_normal_tick_applies_canonical_omission_rules() {
    let mut bp = Ballpark::new(30_000_142);
    bp.current_tick = 88;
    let added_ball = Ball {
        id: 304,
        type_id: 587,
        position: DVec3::new(30_400.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 3.0,
        mass: 1_000_000.0,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    for id in [301_i64, 302, 303] {
        bp.add_ball(Ball {
            id,
            ..added_ball.clone()
        });
    }
    bp.add_ball(added_ball.clone());
    bp.drain_all_observer_events();

    let mixed_evs = vec![
        DestinyEvent::TargetLockFailed {
            source_id: 301,
            target_id: 303,
        },
        DestinyEvent::AddBalls2 {
            balls: vec![added_ball],
        },
        DestinyEvent::OnSlimItemChange { ball_id: 304 },
        DestinyEvent::OnSlimItemChange { ball_id: 303 },
    ];
    let lock_only_evs = vec![DestinyEvent::TargetLockFailed {
        source_id: 302,
        target_id: 303,
    }];

    // Observers 301 & 303 share identical filtered batches (`batch_cache` miss + hit);
    // 302 receives only `TargetLockFailed`, which must encode to an empty `PyRep::List`.
    bp.observer_events.insert(301, mixed_evs.clone());
    bp.observer_events.insert(303, mixed_evs.clone());
    bp.observer_events.insert(302, lock_only_evs.clone());

    let expected_mixed = eve_destiny::wire::encode_destiny_updates(88, &mixed_evs, Some(&bp));
    let expected_lock_only =
        eve_destiny::wire::encode_destiny_updates(88, &lock_only_evs, Some(&bp));

    let bcast = build_tick_broadcast(30_000_142, &mut bp, Vec::new());
    let mixed_updates = bcast
        .observer_updates_pyrep
        .get(&301)
        .expect("observer 301 batch");
    assert_eq!(mixed_updates, &expected_mixed);
    assert_eq!(bcast.observer_updates_pyrep.get(&303), Some(&expected_mixed));
    if let PyRep::List(items) = mixed_updates {
        assert_eq!(
            items.len(),
            2,
            "must keep AddBalls2 and unrelated OnSlimItemChange(303)"
        );
    } else {
        panic!("expected PyRep::List, got {mixed_updates:?}");
    }
    assert_eq!(
        bcast.observer_updates_pyrep.get(&302),
        Some(&expected_lock_only)
    );
    assert_eq!(
        bcast.observer_updates_pyrep.get(&302),
        Some(&PyRep::List(Vec::new()))
    );
}

#[test]
fn jita_to_perimeter_gate_points_toward_perimeter_within_one_degree() {
    let ctx = crate::router::ServerContext::new();
    let jita_id = 30_000_142_u32;
    let perimeter_id = 30_000_144_u32;

    let mut bp = Ballpark::new(jita_id);
    populate_system_celestials(&mut bp, jita_id, &ctx.sde);

    let (gate_id, gate_meta) = bp
        .ball_slim_meta
        .iter()
        .find(|(_, m)| {
            m.group_id == 10
                && matches!(m.jump_target, Some((_, dest_sys)) if dest_sys == perimeter_id)
        })
        .map(|(&id, m)| (id, m.clone()))
        .expect("Jita must contain stargate to Perimeter");

    let dun_rot = gate_meta
        .dun_rotation
        .unwrap_or_else(|| panic!("stargate {gate_id} must compute dun_rotation toward Perimeter"));
    let fwd = stargate_forward_vector_from_dun_rotation(dun_rot);

    let jita_pos = DVec3::from_array(ctx.sde.solar_systems[&jita_id].galactic_pos_ly);
    let perimeter_pos = DVec3::from_array(ctx.sde.solar_systems[&perimeter_id].galactic_pos_ly);
    let expected_dir = (perimeter_pos - jita_pos).normalize();

    let dot = fwd.dot(expected_dir).clamp(-1.0, 1.0);
    let angle_deg = dot.acos().to_degrees();
    assert!(
        angle_deg < 1.0,
        "Jita->Perimeter gate {gate_id} forward {fwd:?} deviated {angle_deg:.6} deg from {expected_dir:?}"
    );

    // Degenerate zero-delta orientation degrades safely to None rather than NaN.
    assert_eq!(compute_stargate_dun_rotation(jita_id, jita_id, &ctx.sde), None);
}

#[test]
fn fx_floor_keeps_uniform_batch_stamp_for_mixed_and_standalone_damage_state() {
    let mut bp = Ballpark::new(30_000_142);
    bp.current_tick = 10;
    let obs_id = 201_i64;
    let fx_ev = DestinyEvent::OnSpecialFX {
        ball_id: obs_id,
        module_id: Some(9001),
        guid: "effects.DoomsdayBeam".to_string(),
        is_active: true,
    };
    let dmg_ev = DestinyEvent::OnDamageStateChange {
        ball_id: obs_id,
        shield_ratio: 1.0,
        armor_ratio: 1.0,
        structure_ratio: 1.0,
    };

    // 1. Mixed (OnSpecialFX + OnDamageStateChange) at tick 10 with fx_floor=15 must encode ALL
    //    updates uniformly at stamp 15 (single stamp per notification).
    let last_fx = std::sync::atomic::AtomicU64::new(0);
    let mixed = encode_destiny_updates_with_fx_floor(
        10,
        15,
        &[fx_ev, dmg_ev.clone()],
        Some(&bp),
        Some(&last_fx),
    );
    assert_eq!(last_fx.load(std::sync::atomic::Ordering::Acquire), 15);
    let PyRep::List(items) = &mixed else {
        panic!("expected PyRep::List, got {mixed:?}");
    };
    assert_eq!(items.len(), 2);
    for entry in items {
        let parsed = crate::sequencer_invariants::parse_destiny_entry(entry);
        assert_eq!(parsed.map(|(st, _, _)| st), Some(Some(15)));
    }

    // 2. Standalone non-FX OnDamageStateChange in `build_tick_broadcast_with_fx_floor` when
    //    fx_floor (15) > current_tick (11) must also clamp up to 15 while keeping `bcast.tick == 11`.
    bp.current_tick = 11;
    bp.balls.insert(
        obs_id,
        Ball {
            id: obs_id,
            type_id: 11567,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 3.0,
            mass: 1_000_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
    );
    bp.observer_events.insert(obs_id, vec![dmg_ev]);
    let bcast = build_tick_broadcast_with_fx_floor(
        30_000_142,
        &mut bp,
        Vec::new(),
        15,
        None,
        Some(&last_fx),
    );
    assert_eq!(bcast.tick, 11);
    let PyRep::List(obs_items) = bcast
        .observer_updates_pyrep
        .get(&obs_id)
        .expect("observer_updates_pyrep present")
    else {
        panic!("expected PyRep::List");
    };
    assert_eq!(obs_items.len(), 1);
    assert_eq!(
        crate::sequencer_invariants::parse_destiny_entry(&obs_items[0]).map(|(s, a, _)| (s, a)),
        Some((Some(15), "OnDamageStateChange"))
    );
}

#[test]
fn belt_asteroid_seeding_uses_portion_aligned_units_finite_mass_and_belt_coordinates() {
    let mut sde = (*make_test_belt_sde()).clone();
    let test_sys = 30_999_142_u32;
    sde.solar_systems.insert(
        test_sys,
        SolarSystem {
            solar_system_id: test_sys,
            constellation_id: 20_999_001,
            region_id: 10_000_002,
            name: "BeltTestSys".into(),
            security_status: 1.0,
            radius: 1.0e12,
            galactic_pos_ly: [0.0; 3],
            planet_ids: Vec::new(),
            stations: Vec::new(),
            wormhole_class_id: None,
        },
    );

    // Scordite (0.15 m3, portion 100, sentinel mass 1e35) & Mercoxit (40.0 m3, portion 100)
    // plus asteroid belt counts on synthetic belt celestial 40_000_001.
    let mut scord = make_inv_type(1228, 460, 25, 1.0, 1.0e35, 0.15);
    scord.portion_size = 100;
    sde.types.insert(1228, scord);
    let mut merc = make_inv_type(11396, 468, 25, 1.0, 1.0e35, 40.0);
    merc.portion_size = 100;
    sde.types.insert(11396, merc);
    let mut veld = make_inv_type(1230, 462, 25, 1.0, 4_000.0, 0.1);
    veld.portion_size = 100;
    sde.types.insert(1230, veld);

    let belt_pos = DVec3::new(1.2e9, -3.4e8, 5.6e8);
    sde.insert_celestial(eve_sde::CelestialInfo {
        celestial_id: 40_000_001,
        solar_system_id: test_sys,
        type_id: 15,
        group_id: 9,
        name: "BeltTestSys I - Asteroid Belt 1".into(),
        radius: 1_500.0,
        position: belt_pos,
        orbit_id: None,
        orbit_index: None,
        celestial_index: Some(1),
    });
    let mut counts = HashMap::new();
    counts.insert(1230, 3);
    counts.insert(1228, 2);
    counts.insert(11396, 1);
    std::sync::Arc::make_mut(&mut sde.asteroid_counts_by_belt).insert(40_000_001, counts);
    let sde = Arc::new(sde);

    // Call standalone without populate_system_celestials -> belt celestial ball + 6 rocks spawn at belt_pos
    let mut bp = Ballpark::new(test_sys);
    let states = populate_asteroid_belt_entities(&mut bp, test_sys, &sde);
    assert_eq!(states.len(), 6);
    let belt_ball = bp.balls.get(&40_000_001).expect("belt celestial ball added");
    assert_eq!(belt_ball.position, belt_pos);
    assert_eq!(bp.ball_slim_meta.get(&40_000_001).map(|m| m.group_id), Some(9));

    let mut volumes_m3 = Vec::new();
    for st in &states {
        let portion = sde.types[&st.type_id].portion_size.max(1);
        assert_eq!(st.initial_units % portion, 0, "portion-size aligned units");
        let ball = bp.balls.get(&st.asteroid_id).expect("asteroid ball in ballpark");
        assert!(ball.radius >= 60.0 && ball.radius <= 2_500.0);
        assert!(ball.mass >= 1.0e6 && ball.mass < 1.0e20, "finite rock mass, never 1e35 sentinel");
        let dist = ball.position.distance(belt_pos);
        assert!(dist >= 100.0 && dist <= 9_000.0, "asteroid placed around SDE belt coordinates");
        volumes_m3.push((st.initial_units as f64) * st.unit_volume);
    }
    let min_v = volumes_m3.iter().copied().fold(f64::INFINITY, f64::min);
    let max_v = volumes_m3.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    assert!(max_v > min_v, "deterministic rock volumes must vary across rocks");
}

#[test]
fn belt_respawn_due_persists_across_reloads_and_downtime_clears_entry() {
    let sde_opt = Some(make_test_belt_sde());
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let clock = Arc::new(eve_db::clock::VirtualServerClock::with_fixed_base(
        1_760_000_000,
    ));
    db.set_clock(clock.clone());
    let db_opt = Some(db.clone());
    let rng = crate::rng::MechanicRng::seeded(11);
    let interval_atomic = AtomicU64::new(86_400);
    let downtime_atomic = AtomicU64::new(DEFAULT_DOWNTIME_UTC_SECS_OF_DAY);
    let belt_id = 40_999_100_i64;

    let seed_pair = || {
        let mut bp = Ballpark::new(30_009_999);
        let mut states = Vec::new();
        let mut asteroids = HashMap::new();
        let mut templates = HashMap::new();
        for (aid, x) in [(8101_i64, 100.0_f64), (8102_i64, 250.0_f64)] {
            let ast = AsteroidState {
                asteroid_id: aid,
                belt_id,
                type_id: 1230,
                initial_units: 100,
                remaining_units: 100,
                unit_volume: 0.1,
                depleted: false,
                respawn_at_tick: None,
            };
            let ball = Ball {
                id: aid,
                type_id: 1230,
                position: DVec3::new(x, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 1.0,
                mass: 1.0e8,
                radius: 80.0,
                speed_fraction: 0.0,
                mode: MovementMode::Rigid,
            };
            bp.add_ball(ball.clone());
            ensure_default_slim_meta(&mut bp, &ball, &sde_opt);
            asteroids.insert(aid, ast.clone());
            templates.insert(aid, (ast.clone(), ball));
            states.push(ast);
        }
        (bp, states, asteroids, templates)
    };

    // 1. Deplete belt via handle_mine_asteroid -> persists `belt_respawn_due_unix` in DB.
    let (mut bp1, states1, _, mut templates1) = seed_pair();
    let mut asteroids1 = HashMap::new();
    let _ = reconcile_spawned_belt_asteroids(
        &mut bp1,
        30_009_999,
        states1,
        &mut asteroids1,
        &mut templates1,
        &db_opt,
        86_400,
        DEFAULT_DOWNTIME_UTC_SECS_OF_DAY,
    );
    for aid in [8101_i64, 8102_i64] {
        let ext = handle_mine_asteroid(
            30_009_999,
            aid,
            100,
            0.0,
            true,
            &mut bp1,
            &mut asteroids1,
            &rng,
            &db_opt,
            &interval_atomic,
            &downtime_atomic,
        )
        .expect("mine to zero");
        assert!(ext.depleted);
    }
    let persisted_due = db
        .with_snapshot(|s| s.mining_and_ess_state.belt_respawn_due_unix.get(&belt_id).copied())
        .expect("empty belt must persist respawn due timestamp");
    assert!(persisted_due > clock.now_unix_secs());

    // 2. Simulate actor reload/restart BEFORE downtime -> stays empty and preserves `persisted_due`!
    clock.advance_secs(60);
    let (mut bp2, states2, mut asteroids2, mut templates2) = seed_pair();
    let _ = reconcile_spawned_belt_asteroids(
        &mut bp2,
        30_009_999,
        states2,
        &mut asteroids2,
        &mut templates2,
        &db_opt,
        86_400,
        DEFAULT_DOWNTIME_UTC_SECS_OF_DAY,
    );
    assert!(asteroids2[&8101].depleted);
    assert_eq!(asteroids2[&8101].respawn_at_tick, Some(persisted_due));
    assert!(!bp2.balls.contains_key(&8101));
    assert_eq!(
        db.with_snapshot(|s| s.mining_and_ess_state.belt_respawn_due_unix.get(&belt_id).copied()),
        Some(persisted_due)
    );

    // 3. Simulate restart AFTER downtime (`now_unix >= persisted_due`) -> immediately restores belt and clears DB entry!
    let jump = persisted_due.saturating_sub(clock.now_unix_secs()) + 1;
    clock.advance_secs(jump);
    let (mut bp3, states3, mut asteroids3, mut templates3) = seed_pair();
    let out3 = reconcile_spawned_belt_asteroids(
        &mut bp3,
        30_009_999,
        states3,
        &mut asteroids3,
        &mut templates3,
        &db_opt,
        86_400,
        DEFAULT_DOWNTIME_UTC_SECS_OF_DAY,
    );
    assert_eq!(out3.len(), 2);
    assert_eq!(asteroids3[&8101].remaining_units, 100);
    assert!(!asteroids3[&8101].depleted);
    assert_eq!(asteroids3[&8101].respawn_at_tick, None);
    assert!(bp3.balls.contains_key(&8101));
    assert!(bp3.balls.contains_key(&8102));
    db.with_snapshot(|s| {
        assert_eq!(s.asteroids[&8101].quantity, 100);
        assert_eq!(s.asteroids[&8102].quantity, 100);
        assert!(!s.mining_and_ess_state.belt_respawn_due_unix.contains_key(&belt_id));
    });

    // 4. Deplete again, then trigger downtime helper -> clears `belt_respawn_due_unix` as well.
    for aid in [8101_i64, 8102_i64] {
        handle_mine_asteroid(
            30_009_999,
            aid,
            100,
            0.0,
            true,
            &mut bp3,
            &mut asteroids3,
            &rng,
            &db_opt,
            &interval_atomic,
            &downtime_atomic,
        )
        .expect("mine again");
    }
    assert!(db.with_snapshot(|s| s
        .mining_and_ess_state
        .belt_respawn_due_unix
        .contains_key(&belt_id)));
    let restored = respawn_depleted_belts_on_downtime_inner(
        &mut bp3,
        &mut asteroids3,
        &templates3,
        &sde_opt,
        &db_opt,
    );
    assert_eq!(restored, 2);
    assert!(!db.with_snapshot(|s| s
        .mining_and_ess_state
        .belt_respawn_due_unix
        .contains_key(&belt_id)));
}

#[allow(clippy::too_many_arguments)]
pub(in crate::system_actor) fn reconcile_spawned_belt_asteroids(
    ballpark: &mut Ballpark,
    solar_system_id: SolarSystemId,
    spawned: Vec<AsteroidState>,
    asteroids: &mut HashMap<BallId, AsteroidState>,
    asteroid_templates: &mut HashMap<BallId, (AsteroidState, Ball)>,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    belt_interval_secs: u64,
    downtime_utc_secs: u64,
) -> Vec<AsteroidState> {
    let mut ops = crate::system_actor::post_unlock::PostUnlockOps::default();
    let populated = reconcile_spawned_belt_asteroids_collecting(
        ballpark,
        solar_system_id,
        spawned,
        asteroids,
        asteroid_templates,
        db_opt,
        belt_interval_secs,
        downtime_utc_secs,
        &mut ops,
    );
    if !ops.is_empty() {
        let _ = crate::system_actor::post_unlock::execute_post_unlock_ops(
            db_opt.as_ref(),
            None,
            ops,
            None,
            None,
        );
    }
    populated
}

pub(in crate::system_actor) fn respawn_due_asteroids(
    ballpark: &mut Ballpark,
    asteroids: &mut HashMap<BallId, AsteroidState>,
    asteroid_templates: &HashMap<BallId, (AsteroidState, Ball)>,
    sde_opt: &Option<Arc<SdeRegistry>>,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
) -> Vec<BallId> {
    let mut ops = crate::system_actor::post_unlock::PostUnlockOps::default();
    let respawned = respawn_due_asteroids_collecting(
        ballpark,
        asteroids,
        asteroid_templates,
        sde_opt,
        db_opt,
        &mut ops,
    );
    if !ops.is_empty() {
        let _ = crate::system_actor::post_unlock::execute_post_unlock_ops(
            db_opt.as_ref(),
            None,
            ops,
            None,
            None,
        );
    }
    respawned
}

pub(crate) fn respawn_depleted_belts_on_downtime_inner(
    ballpark: &mut Ballpark,
    asteroids: &mut HashMap<BallId, AsteroidState>,
    asteroid_templates: &HashMap<BallId, (AsteroidState, Ball)>,
    sde_opt: &Option<Arc<SdeRegistry>>,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
) -> usize {
    let mut ops = crate::system_actor::post_unlock::PostUnlockOps::default();
    let count = respawn_depleted_belts_on_downtime_inner_collecting(
        ballpark,
        asteroids,
        asteroid_templates,
        sde_opt,
        db_opt,
        &mut ops,
    );
    if !ops.is_empty() {
        let _ = crate::system_actor::post_unlock::execute_post_unlock_ops(
            db_opt.as_ref(),
            None,
            ops,
            None,
            None,
        );
    }
    count
}

#[allow(clippy::too_many_arguments)]
pub(in crate::system_actor) fn handle_mine_asteroid(
    solar_system_id: SolarSystemId,
    asteroid_id: BallId,
    requested_units: u64,
    waste_probability: f64,
    persist_db: bool,
    ballpark: &mut Ballpark,
    asteroids: &mut HashMap<BallId, AsteroidState>,
    mechanic_rng: &crate::rng::MechanicRng,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    belt_interval_atomic: &std::sync::atomic::AtomicU64,
    downtime_utc_atomic: &std::sync::atomic::AtomicU64,
) -> Result<MiningExtractionResult, String> {
    let mut ops = crate::system_actor::post_unlock::PostUnlockOps::default();
    let res = handle_mine_asteroid_collecting(
        solar_system_id,
        asteroid_id,
        requested_units,
        waste_probability,
        persist_db,
        ballpark,
        asteroids,
        mechanic_rng,
        db_opt,
        belt_interval_atomic,
        downtime_utc_atomic,
        &mut ops,
    );
    if res.is_ok() && !ops.is_empty() {
        let _ = crate::system_actor::post_unlock::execute_post_unlock_ops(
            db_opt.as_ref(),
            None,
            ops,
            None,
            None,
        );
    }
    res
}

#[test]
fn non_belt_dungeon_ore_and_ice_asteroids_never_respawn_on_timer_or_downtime() {
    let sde = make_test_belt_sde();
    let sde_opt = Some(sde);
    let clock = Arc::new(eve_db::clock::VirtualServerClock::with_fixed_base(1_800_000_000));
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    db.set_clock(clock.clone());
    let db_opt = Some(db);
    let rng = crate::rng::MechanicRng::seeded(19);
    let interval_atomic = AtomicU64::new(3_600);
    let downtime_atomic = AtomicU64::new(DEFAULT_DOWNTIME_UTC_SECS_OF_DAY);

    let mut bp = Ballpark::new(30_009_999);
    let mut asteroids = HashMap::new();
    let mut templates = HashMap::new();

    // Seed:
    // - 9001: non-belt dungeon ore (belt_id = 0, Veldspar)
    // - 9002: non-belt dungeon ice (belt_id = 0, Blue Ice group 465)
    // - 9003: real belt ore (belt_id = 40_999_002, Veldspar) as control
    let initial_specs = [
        (9001i64, 0i64, 1230u32, 60u64),
        (9002i64, 0i64, 16264u32, 30u64),
        (9003i64, 40_999_002i64, 1230u32, 50u64),
    ];
    let mut reconcile_states = Vec::new();
    for (ast_id, belt_id, type_id, units) in initial_specs {
        let ast = AsteroidState {
            asteroid_id: ast_id,
            belt_id,
            type_id,
            initial_units: units,
            remaining_units: units,
            unit_volume: 10.0,
            depleted: false,
            respawn_at_tick: None,
        };
        let ball = Ball {
            id: ast_id,
            type_id,
            position: DVec3::new(ast_id as f64 * 100.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1.0e8,
            radius: 250.0,
            speed_fraction: 0.0,
            mode: MovementMode::Rigid,
        };
        bp.add_ball(ball.clone());
        ensure_default_slim_meta(&mut bp, &ball, &sde_opt);
        asteroids.insert(ast_id, ast.clone());
        // Simulate reconcile_spawned_belt_asteroids seeing all three; only belt_id > 0 enters templates.
        reconcile_states.push(ast);
    }

    reconcile_spawned_belt_asteroids(
        &mut bp,
        30_009_999,
        reconcile_states,
        &mut asteroids,
        &mut templates,
        &db_opt,
        3_600,
        DEFAULT_DOWNTIME_UTC_SECS_OF_DAY,
    );
    assert!(!templates.contains_key(&9001));
    assert!(!templates.contains_key(&9002));
    assert!(templates.contains_key(&9003));

    // Also test direct stale template entries (`belt_id <= 0` even if present in `templates`) are ignored at downtime.
    let mut poison_templates = templates.clone();
    for &id in &[9001i64, 9002i64] {
        let ball = bp.balls[&id].clone();
        poison_templates.insert(id, (asteroids[&id].clone(), ball));
    }

    for (ast_id, qty) in [(9001i64, 60u64), (9002i64, 30u64), (9003i64, 50u64)] {
        let res = handle_mine_asteroid(
            30_009_999,
            ast_id,
            qty,
            0.0,
            true,
            &mut bp,
            &mut asteroids,
            &rng,
            &db_opt,
            &interval_atomic,
            &downtime_atomic,
        )
        .expect("mine to depletion");
        assert!(res.depleted);
    }
    assert!(asteroids[&9001].respawn_at_tick.is_none());
    assert!(asteroids[&9002].respawn_at_tick.is_none());
    assert!(asteroids[&9003].respawn_at_tick.is_some());

    clock.advance_secs(4_000);
    let timer_respawned = respawn_due_asteroids(&mut bp, &mut asteroids, &poison_templates, &sde_opt, &db_opt);
    assert_eq!(timer_respawned, vec![9003]);
    assert!(asteroids[&9001].depleted && asteroids[&9001].remaining_units == 0);
    assert!(asteroids[&9002].depleted && asteroids[&9002].remaining_units == 0);
    assert!(!bp.balls.contains_key(&9001));
    assert!(!bp.balls.contains_key(&9002));

    // Re-mine 9003 partial/full? Wait: leave 9003 intact so downtime ONLY evaluates 9001/9002 ice+ore guards.
    let downtime_count =
        respawn_depleted_belts_on_downtime_inner(&mut bp, &mut asteroids, &poison_templates, &sde_opt, &db_opt);
    assert_eq!(downtime_count, 0, "belt_id == 0 ore and ice must never respawn at downtime");
    assert!(asteroids[&9001].depleted && !bp.balls.contains_key(&9001));
    assert!(asteroids[&9002].depleted && !bp.balls.contains_key(&9002));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turret_depletion_belt_and_ice_respawn_on_timer_and_downtime_while_non_belt_evicts() {
    use crate::router::ServerContext;
    use crate::services::mining_cycle::{self, MiningStopReason};
    use crate::system_actor::SessionArrivalWakeReason;
    use eve_db::{
        AsteroidRecord, InventoryFlag, InventoryItemRecord, TrainedSkillRecord, WorldRepository,
    };
    use eve_destiny::{CombatState, TargetLock};
    use eve_sde::DogmaEffectType;

    const ATTR_CAPACITOR_NEED: u16 = 6;
    const ATTR_CAPACITY: u16 = 38;
    const ATTR_MAX_RANGE: u16 = 54;
    const ATTR_DURATION: u16 = 73;
    const ATTR_MINING_AMOUNT: u16 = 77;
    const ATTR_REQUIRED_SKILL_1: u16 = 182;
    const ATTR_GENERAL_MINING_HOLD: u16 = 1556;

    let mut sde = make_test_belt_sde();
    {
        let sde_mut = Arc::get_mut(&mut sde).expect("unique SDE Arc");
        sde_mut.effects.insert(
            101,
            DogmaEffectType {
                effect_id: 101,
                name: "miningLaser".into(),
                effect_category: 1,
                is_offensive: false,
                is_assistance: false,
                ..Default::default()
            },
        );
        sde_mut.types.insert(3386, make_inv_type(3386, 255, 16, 0.0, 0.0, 0.01));
        sde_mut.types.insert(16281, make_inv_type(16281, 255, 16, 0.0, 0.0, 0.01));
        sde_mut
            .types
            .get_mut(&1230)
            .unwrap()
            .default_attributes
            .insert(ATTR_REQUIRED_SKILL_1, 3386.0);
        sde_mut
            .types
            .get_mut(&16_264)
            .unwrap()
            .default_attributes
            .insert(ATTR_REQUIRED_SKILL_1, 16281.0);

        let mut miner = make_inv_type(483, 54, 7, 1.0, 1.0, 5.0);
        miner.default_effect_id = Some(101);
        miner.effect_ids = vec![101, 12, 16];
        miner.default_attributes = HashMap::from([
            (ATTR_CAPACITOR_NEED, 10.0),
            (ATTR_MAX_RANGE, 10_000.0),
            (ATTR_DURATION, 10_000.0),
            (ATTR_MINING_AMOUNT, 100.0),
            (ATTR_REQUIRED_SKILL_1, 3386.0),
        ]);
        sde_mut.types.insert(483, miner);

        let mut ice_harvester = make_inv_type(16_278, 54, 7, 1.0, 1.0, 5.0);
        ice_harvester.default_effect_id = Some(101);
        ice_harvester.effect_ids = vec![101, 12, 16];
        ice_harvester.default_attributes = HashMap::from([
            (ATTR_CAPACITOR_NEED, 10.0),
            (ATTR_MAX_RANGE, 10_000.0),
            (ATTR_DURATION, 10_000.0),
            (ATTR_MINING_AMOUNT, 2_000.0),
            (ATTR_REQUIRED_SKILL_1, 16281.0),
        ]);
        sde_mut.types.insert(16_278, ice_harvester);

        let mut venture = make_inv_type(32_880, 1283, 6, 40.0, 1.0e6, 2_900.0);
        venture.capacity = 500.0;
        venture.default_attributes = HashMap::from([
            (ATTR_CAPACITY, 500.0),
            (ATTR_GENERAL_MINING_HOLD, 50_000.0),
            (12, 3.0),
            (13, 3.0),
            (14, 3.0),
            (482, 500.0),
        ]);
        sde_mut.types.insert(32_880, venture);
    }

    let sys_id = 30_009_999u32;
    let char_id = 91_000_001i64;
    let mod_ore_id = 910_101i64;
    let mod_ice_id = 910_102i64;
    let ast_ore_id = 910_001i64;
    let ast_ice_id = 910_002i64;
    let ast_dungeon_id = 910_003i64;

    let repo = Arc::new(WorldRepository::new_empty());
    repo.provision_gm_account("belt_miner", "pw", char_id, "belt_miner");
    let (uid, ship_id) = repo.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.solar_system_id = sys_id;
        ch.station_id = None;
        ch.structure_id = None;
        let sid = ch.active_ship_id;
        let uid = ch.user_id;
        if let Some(it) = snap.items.get_mut(&sid) {
            it.type_id = 32_880;
            it.location_id = i64::from(sys_id);
            it.flag = InventoryFlag::None;
        }
        snap.items.insert(
            mod_ore_id,
            InventoryItemRecord {
                item_id: mod_ore_id,
                type_id: 483,
                owner_id: char_id,
                location_id: sid,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_ice_id,
            InventoryItemRecord {
                item_id: mod_ice_id,
                type_id: 16_278,
                owner_id: char_id,
                location_id: sid,
                flag: InventoryFlag::HiSlot1,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(mod_ore_id, true);
        snap.module_online_states.insert(mod_ice_id, true);
        for skill_id in [3386u32, 16_281u32] {
            snap.skills.entry(char_id).or_default().insert(
                skill_id,
                TrainedSkillRecord {
                    type_id: skill_id,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }
        (uid, sid)
    });
    let _ = repo.acquire_online_lock_with_computer_hash(
        uid,
        char_id as u64,
        Some(char_id),
        None,
        true,
        1_800_000_000,
    );

    let clock = Arc::new(eve_db::clock::VirtualServerClock::with_fixed_base(1_800_000_000));
    let ctx = ServerContext::with_sde_and_repository(sde, repo);
    ctx.set_clock(Arc::clone(&clock) as Arc<dyn ServerClock>);
    ctx.systems.set_belt_respawn_interval_secs(3_600);
    ctx.systems
        .set_downtime_utc_secs_of_day(DEFAULT_DOWNTIME_UTC_SECS_OF_DAY);
    ctx.invalidate_and_push_fit(ship_id);

    let sys_h = ctx
        .systems
        .wake_for_session_arrival(sys_id, SessionArrivalWakeReason::LoginInSpace)
        .expect("wake test solar system");
    sys_h
        .spawn_ball_with_combat(
            Ball {
                id: ship_id,
                type_id: 32_880,
                position: DVec3::ZERO,
                velocity: DVec3::ZERO,
                max_velocity: 200.0,
                inertia: 1.0,
                mass: 1.0e6,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState {
                shield_hp: 500.0,
                max_shield_hp: 500.0,
                armor_hp: 500.0,
                max_armor_hp: 500.0,
                structure_hp: 500.0,
                max_structure_hp: 500.0,
                capacitor: 500.0,
                max_capacitor: 500.0,
                signature_radius: 40.0,
                ..Default::default()
            },
        )
        .await
        .expect("spawn mining ship ball");

    let rock_specs = [
        (ast_ore_id, 40_999_002i64, 1230u32, 500u64, 0.1_f64, 1_000.0_f64),
        (ast_ice_id, 40_999_003i64, 16_264u32, 2u64, 1_000.0_f64, 1_050.0_f64),
        (ast_dungeon_id, 0i64, 1230u32, 500u64, 0.1_f64, 1_100.0_f64),
    ];
    for (aid, belt_id, type_id, units, unit_vol, x) in rock_specs {
        ctx.db.with_mut_snapshot(|snap| {
            snap.asteroids.insert(
                aid,
                AsteroidRecord {
                    asteroid_id: aid,
                    solar_system_id: sys_id,
                    belt_id,
                    type_id,
                    quantity: units as i64,
                    initial_quantity: units as i64,
                    position: (x, 0.0, 0.0),
                    radius: 100.0,
                },
            );
        });
        sys_h
            .spawn_asteroid(
                AsteroidState {
                    asteroid_id: aid,
                    belt_id,
                    type_id,
                    initial_units: units,
                    remaining_units: units,
                    unit_volume: unit_vol,
                    depleted: false,
                    respawn_at_tick: None,
                },
                Ball {
                    id: aid,
                    type_id,
                    position: DVec3::new(x, 0.0, 0.0),
                    velocity: DVec3::ZERO,
                    max_velocity: 0.0,
                    inertia: 1.0,
                    mass: 1.0e8,
                    radius: 100.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                },
            )
            .await
            .expect("spawn test asteroid");
    }

    for target_id in [ast_ore_id, ast_ice_id, ast_dungeon_id] {
        sys_h
            .add_target_lock(
                ship_id,
                TargetLock {
                    target_id,
                    lock_time_ms: 1_000.0,
                    remaining_lock_ms: 0.0,
                    locked: true,
                    max_range_m: Some(20_000.0),
                },
            )
            .await
            .expect("lock test asteroid");
    }

    // Phase 1: Turret-deplete belt_id > 0 ore + ice and belt_id == 0 dungeon ore.
    mining_cycle::activate(&ctx, char_id, ship_id, sys_id, mod_ore_id, ast_ore_id)
        .await
        .expect("activate Miner I on belt ore");
    mining_cycle::activate(&ctx, char_id, ship_id, sys_id, mod_ice_id, ast_ice_id)
        .await
        .expect("activate Ice Harvester I on belt ice");
    clock.advance_secs(11);
    let outs = mining_cycle::process_mining_cycles(&ctx).await;
    assert_eq!(outs.len(), 2);
    assert!(outs
        .iter()
        .all(|o| o.stop == Some(MiningStopReason::AsteroidDepleted) && o.asteroid_remaining == 0));

    // Deplete belt_id == 0 dungeon ore rock via turret mining too.
    mining_cycle::activate(&ctx, char_id, ship_id, sys_id, mod_ore_id, ast_dungeon_id)
        .await
        .expect("activate Miner I on dungeon ore");
    clock.advance_secs(11);
    let outs_d = mining_cycle::process_mining_cycles(&ctx).await;
    assert_eq!(outs_d.len(), 1);
    assert_eq!(outs_d[0].stop, Some(MiningStopReason::AsteroidDepleted));

    // Balls were removed for all 3, belt_id > 0 rocks stay tracked for respawn, while belt_id == 0 evicted.
    for aid in [ast_ore_id, ast_ice_id, ast_dungeon_id] {
        assert!(
            sys_h.get_ball_snapshot(aid).await.unwrap().is_none(),
            "depleted ball {aid} must be removed from ballpark"
        );
    }
    let ore_st = sys_h
        .get_asteroid_state(ast_ore_id)
        .await
        .unwrap()
        .expect("belt ore AsteroidState must stay tracked after turret try_remove_ball");
    assert!(ore_st.depleted && ore_st.remaining_units == 0 && ore_st.respawn_at_tick.is_some());
    let ice_st = sys_h
        .get_asteroid_state(ast_ice_id)
        .await
        .unwrap()
        .expect("belt ice AsteroidState must stay tracked after turret try_remove_ball");
    assert!(ice_st.depleted && ice_st.remaining_units == 0 && ice_st.respawn_at_tick.is_some());
    assert!(
        sys_h.get_asteroid_state(ast_dungeon_id).await.unwrap().is_none(),
        "belt_id == 0 dungeon rock must be evicted from actor_st.asteroids"
    );

    // Phase 2: Timed respawn (StepFullTick -> respawn_due_asteroids_collecting) restores both belt rocks.
    clock.advance_secs(4_000);
    let (step_tx, step_rx) = tokio::sync::oneshot::channel();
    sys_h
        .cmd_sender()
        .send(crate::system_actor::SystemCommand::StepFullTick {
            dt: 0.1,
            wait_for_post_unlock: true,
            reply: step_tx,
        })
        .await
        .expect("send StepFullTick");
    step_rx.await.expect("StepFullTick completed");
    assert!(sys_h.wait_for_post_unlock_barrier().await);

    let ore_timer = sys_h
        .get_asteroid_state(ast_ore_id)
        .await
        .unwrap()
        .expect("belt ore respawned on timer");
    assert!(!ore_timer.depleted && ore_timer.remaining_units == 500 && ore_timer.respawn_at_tick.is_none());
    assert!(sys_h.get_ball_snapshot(ast_ore_id).await.unwrap().is_some());
    assert_eq!(ctx.db.get_asteroid(ast_ore_id).unwrap().quantity, 500);

    let ice_timer = sys_h
        .get_asteroid_state(ast_ice_id)
        .await
        .unwrap()
        .expect("belt ice respawned on timer");
    assert!(!ice_timer.depleted && ice_timer.remaining_units == 2 && ice_timer.respawn_at_tick.is_none());
    assert!(sys_h.get_ball_snapshot(ast_ice_id).await.unwrap().is_some());
    assert_eq!(ctx.db.get_asteroid(ast_ice_id).unwrap().quantity, 2);
    assert!(sys_h.get_asteroid_state(ast_dungeon_id).await.unwrap().is_none());

    // Phase 3: Deplete both again via turret mining and verify 11:00 UTC downtime respawn restores both.
    for target_id in [ast_ore_id, ast_ice_id] {
        sys_h
            .add_target_lock(
                ship_id,
                TargetLock {
                    target_id,
                    lock_time_ms: 1_000.0,
                    remaining_lock_ms: 0.0,
                    locked: true,
                    max_range_m: Some(20_000.0),
                },
            )
            .await
            .expect("re-lock respawned belt rock");
    }
    mining_cycle::activate(&ctx, char_id, ship_id, sys_id, mod_ore_id, ast_ore_id)
        .await
        .expect("re-activate Miner I");
    mining_cycle::activate(&ctx, char_id, ship_id, sys_id, mod_ice_id, ast_ice_id)
        .await
        .expect("re-activate Ice Harvester I");
    clock.advance_secs(11);
    let outs2 = mining_cycle::process_mining_cycles(&ctx).await;
    assert_eq!(outs2.len(), 2);
    assert!(outs2
        .iter()
        .all(|o| o.stop == Some(MiningStopReason::AsteroidDepleted) && o.asteroid_remaining == 0));

    let dt_restored = sys_h.respawn_depleted_belts_on_downtime();
    assert!(dt_restored >= 2);
    assert!(sys_h.wait_for_post_unlock_barrier().await);

    let ore_dt = sys_h
        .get_asteroid_state(ast_ore_id)
        .await
        .unwrap()
        .expect("belt ore restored at downtime");
    assert!(!ore_dt.depleted && ore_dt.remaining_units == 500);
    assert!(sys_h.get_ball_snapshot(ast_ore_id).await.unwrap().is_some());
    assert_eq!(ctx.db.get_asteroid(ast_ore_id).unwrap().quantity, 500);

    let ice_dt = sys_h
        .get_asteroid_state(ast_ice_id)
        .await
        .unwrap()
        .expect("belt ice restored at downtime");
    assert!(!ice_dt.depleted && ice_dt.remaining_units == 2);
    assert!(sys_h.get_ball_snapshot(ast_ice_id).await.unwrap().is_some());
    assert_eq!(ctx.db.get_asteroid(ast_ice_id).unwrap().quantity, 2);
    assert!(sys_h.get_asteroid_state(ast_dungeon_id).await.unwrap().is_none());
}
