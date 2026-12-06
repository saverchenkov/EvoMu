//! Edge-case tests for `celestials_helpers`: fast-forward clock, scrambled ball sync,
//! >256 registry pruning, static/missing ball warp persistence, and `force_stop_warp`.

#![forbid(unsafe_code)]

use super::*;
use crate::system_actor::SystemRegistry;
use eve_db::{InventoryFlag, InventoryItemRecord, WorldRepository};
use eve_destiny::{Ball, Ballpark, CombatState, DestinyEvent, MovementMode};
use glam::DVec3;
use std::collections::HashSet;
use std::sync::Arc;

fn make_ship_ball(id: BallId, pos: DVec3, mode: MovementMode) -> Ball {
    Ball {
        id,
        type_id: 587,
        position: pos,
        velocity: DVec3::ZERO,
        max_velocity: 350.0,
        inertia: 1.0,
        mass: 1_000_000.0,
        radius: 40.0,
        speed_fraction: 1.0,
        mode,
    }
}

#[tokio::test]
async fn celestials_helpers_pruning_unregistered_and_scrambled_sync() {
    let db = Arc::new(WorldRepository::with_demo_seed());
    let registry = SystemRegistry::new();

    // Unregistered system is a safe no-op
    try_remove_ball_for_db(&db, 30_999_999, 12345);

    // Dropped handle upgrade() == None branch
    let dropped_sys = 30_888_001u32;
    {
        let tmp_reg = SystemRegistry::new();
        let tmp_handle = tmp_reg.get_or_spawn(dropped_sys);
        register_db_system_ballpark(&db, dropped_sys, &tmp_handle);
    }
    try_remove_ball_for_db(&db, dropped_sys, 999);

    // Exceed 256 entries with dead Weak pointers so pruning retain() path runs
    {
        let tmp_reg = SystemRegistry::new();
        for offset in 0..260u32 {
            let h = tmp_reg.get_or_spawn(30_700_000 + offset);
            register_db_system_ballpark(&db, 30_700_000 + offset, &h);
        }
    }
    let live_handle = registry.get_or_spawn(30_000_142);
    register_db_system_ballpark(&db, 30_000_142, &live_handle);

    // Scrambled ball sync via sync_ball_positions
    let mut bp = Ballpark::new(30_000_142);
    let ship_id = 99_001_i64;
    bp.add_ball(make_ship_ball(ship_id, DVec3::new(100.0, 0.0, 0.0), MovementMode::Stop));
    let mut cs = CombatState::new();
    cs.warp_scramble_strength = 2;
    bp.combat_states.insert(ship_id, cs);

    let pos_cache = BallPositionSyncCache::new_standalone();
    let scram_cache: eve_db::lock_rank::RankedRwLock<_, { eve_db::lock_rank::RANK_LEAF }> =
        eve_db::lock_rank::RankedRwLock::new(HashSet::new());
    sync_ball_positions(&bp, &pos_cache, &scram_cache);
    assert_eq!(pos_cache.read().unwrap().get(&ship_id), Some(&DVec3::new(100.0, 0.0, 0.0)));
    assert!(scram_cache.read().unwrap().contains(&ship_id));
}

#[test]
fn persist_landed_warps_skips_static_missing_items_and_missing_balls() {
    let db = Arc::new(WorldRepository::with_demo_seed());
    let mut bp = Ballpark::new(30_000_142);

    let static_id = 40_000_001_i64;
    let unseeded_item_id = 99_002_001_i64;
    let missing_ball_id = 99_002_002_i64;

    bp.add_static_ball(make_ship_ball(static_id, DVec3::new(10.0, 20.0, 30.0), MovementMode::Stop), 6);
    bp.add_ball(make_ship_ball(unseeded_item_id, DVec3::new(50.0, 60.0, 70.0), MovementMode::Stop));

    db.with_mut_snapshot(|snap| {
        // Put static_id and missing_ball_id in snap.items, but NOT unseeded_item_id
        for id in [static_id, missing_ball_id] {
            snap.items.insert(
                id,
                InventoryItemRecord {
                    item_id: id,
                    type_id: 587,
                    owner_id: 90_000_001,
                    location_id: 30_000_142,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });

    let empty_epochs = HashMap::new();
    persist_landed_warps_in_db(
        &bp,
        &[
            DestinyEvent::Stop { ball_id: static_id },
            DestinyEvent::OnDeactivatingWarp { ball_id: static_id },
            DestinyEvent::OnDeactivatingWarp { ball_id: unseeded_item_id },
            DestinyEvent::OnDeactivatingWarp { ball_id: missing_ball_id },
        ],
        &Some(Arc::clone(&db)),
        &empty_epochs,
    );

    db.with_snapshot(|snap| {
        assert!(!snap.item_positions.contains_key(&static_id));
        assert!(!snap.item_positions.contains_key(&unseeded_item_id));
        assert!(!snap.item_positions.contains_key(&missing_ball_id));
    });
}

#[tokio::test]
async fn fast_forward_clock_and_force_stop_warp_edge_branches() {
    let db = Arc::new(WorldRepository::with_demo_seed());
    let sys_id = 30_000_142u32;
    let (tx, mut rx) = tokio::sync::broadcast::channel(16);
    let pos_cache = Arc::new(BallPositionSyncCache::new_standalone());
    let scram_cache = Arc::new(eve_db::lock_rank::RankedRwLock::new(HashSet::new()));
    let mut bp = Ballpark::new(sys_id);
    let mut sim_elapsed = 0.0;

    // 1. Missing ship_id -> early return, nothing broadcast
    fast_forward_clock_in_actor(
        sys_id,
        &mut bp,
        777_001,
        10,
        &mut sim_elapsed,
        &Some(Arc::clone(&db)),
        &pos_cache,
        &scram_cache,
        &tx,
    );
    assert!(rx.try_recv().is_err());

    // 2. Stationary non-invulnerable ship -> early return, nothing broadcast
    let ship_id = 99_003_001_i64;
    bp.add_ball(make_ship_ball(ship_id, DVec3::ZERO, MovementMode::Stop));
    fast_forward_clock_in_actor(
        sys_id,
        &mut bp,
        ship_id,
        10,
        &mut sim_elapsed,
        &Some(Arc::clone(&db)),
        &pos_cache,
        &scram_cache,
        &tx,
    );
    assert!(rx.try_recv().is_err());

    // 3. Stationary invulnerable ship -> steps until undock invuln expires and broadcasts
    let mut cs = CombatState::new();
    cs.undock_invulnerable_remaining_ticks = 3;
    bp.combat_states.insert(ship_id, cs);
    fast_forward_clock_in_actor(
        sys_id,
        &mut bp,
        ship_id,
        100, // clamped to 65
        &mut sim_elapsed,
        &Some(Arc::clone(&db)),
        &pos_cache,
        &scram_cache,
        &tx,
    );
    assert!(!bp.combat_states[&ship_id].is_invulnerable());
    assert!(rx.try_recv().is_ok());

    // 4. Moving ship (GotoPoint) -> advances, clamps current_tick, prepends SetBallPosition & SetBallVelocity
    let _ = bp.goto_point(ship_id, DVec3::new(10_000.0, 0.0, 0.0));
    let tick_before = bp.current_tick;
    fast_forward_clock_in_actor(
        sys_id,
        &mut bp,
        ship_id,
        5,
        &mut sim_elapsed,
        &Some(Arc::clone(&db)),
        &pos_cache,
        &scram_cache,
        &tx,
    );
    assert_eq!(bp.current_tick, tick_before);
    let bcast = rx.try_recv().expect("moving ship broadcast");
    assert!(matches!(
        bcast.events.first(),
        Some(DestinyEvent::SetBallPosition { ball_id, .. }) if *ball_id == ship_id
    ));
    assert!(matches!(
        bcast.events.get(1),
        Some(DestinyEvent::SetBallVelocity { ball_id, .. }) if *ball_id == ship_id
    ));
    assert!(
        bcast.observer_events.contains_key(&ship_id),
        "when had_set_state is false, observer events are drained into TickBroadcast"
    );

    // 4b. Moving ship with pending SetState in observer_events -> re-queues SetState at index 0 and preserves queue
    let _ = bp.goto_point(ship_id, DVec3::new(20_000.0, 0.0, 0.0));
    bp.queue_set_state(ship_id);
    fast_forward_clock_in_actor(
        sys_id,
        &mut bp,
        ship_id,
        3,
        &mut sim_elapsed,
        &Some(Arc::clone(&db)),
        &pos_cache,
        &scram_cache,
        &tx,
    );
    let bcast_ss = rx.try_recv().expect("moving ship with SetState broadcast");
    assert!(
        !bcast_ss.observer_events.contains_key(&ship_id),
        "when had_set_state is true, SetState observer queue must not be drained by build_tick_broadcast"
    );
    assert!(matches!(
        bp.observer_events.get(&ship_id).and_then(|evs| evs.first()),
        Some(DestinyEvent::SetState { observer_ball_id }) if *observer_ball_id == ship_id
    ));

    // 5. Warping ship exits warp and persists landing coords in DB
    db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: 90_000_001,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });
    let dest = DVec3::new(1_000_000.0, 0.0, 0.0);
    let _ = bp.set_mode(ship_id, MovementMode::new_warp(DVec3::ZERO, dest, 3.0));
    fast_forward_clock_in_actor(
        sys_id,
        &mut bp,
        ship_id,
        300,
        &mut sim_elapsed,
        &Some(Arc::clone(&db)),
        &pos_cache,
        &scram_cache,
        &tx,
    );
    assert!(rx.try_recv().is_ok());
    assert!(db.with_snapshot(|snap| snap.item_positions.contains_key(&ship_id)));

    // 6. SystemHandle::force_stop_warp error & success paths
    let registry = SystemRegistry::new();
    let handle = registry.get_or_spawn(sys_id);
    assert!(handle.force_stop_warp(999_999_999).is_err());

    let warp_ship = 99_003_002_i64;
    let _ = handle
        .spawn_ball(make_ship_ball(warp_ship, DVec3::ZERO, MovementMode::Stop))
        .await;
    handle
        .test_with_ballpark_mut_async(move |guard| {
            let _ = guard.set_mode(
                warp_ship,
                MovementMode::new_warp(DVec3::ZERO, DVec3::new(2_000_000.0, 0.0, 0.0), 3.0),
            );
        })
        .await;
    let tick_after_force = handle.force_stop_warp(warp_ship).expect("force_stop_warp ok");
    assert_eq!(tick_after_force, handle.query_current_tick().await.unwrap());
    let snap = handle.get_ball_snapshot(warp_ship).await.unwrap().unwrap();
    assert!(matches!(snap.1.mode, MovementMode::Stop));
    assert_eq!(snap.1.velocity, DVec3::ZERO);
}

#[test]
fn persist_ball_positions_and_landed_warps_kill_all_mutants() {
    use eve_destiny::{SlimItemMeta, WarpPhase};

    assert_eq!(SUBWARP_FLUSH_DISPLACEMENT_SQ_M2, 10_000.0);

    let db = Arc::new(WorldRepository::with_demo_seed());
    let sys_id: i64 = 30_000_142;

    let id_moved: BallId = 900_001;
    let id_tiny: BallId = 900_002;
    let id_cat11: BallId = 900_003;
    let id_nan: BallId = 900_004;
    let id_static: BallId = 900_005;
    let id_warp_cruise: BallId = 900_006;
    let id_warp_align: BallId = 900_007;
    let id_stop_zero: BallId = 900_008;
    let id_subwarp_near: BallId = 900_009;
    let id_subwarp_far: BallId = 900_010;
    let id_stop_imm_ok: BallId = 900_011;
    let id_stop_imm_fast: BallId = 900_012;
    let id_setpos_tiny: BallId = 900_013;
    let id_setpos_ok: BallId = 900_014;
    let all_ids = [
        id_moved,
        id_tiny,
        id_cat11,
        id_nan,
        id_static,
        id_warp_cruise,
        id_warp_align,
        id_stop_zero,
        id_subwarp_near,
        id_subwarp_far,
        id_stop_imm_ok,
        id_stop_imm_fast,
        id_setpos_tiny,
        id_setpos_ok,
    ];

    db.with_mut_snapshot(|snap| {
        for &id in &all_ids {
            snap.items.insert(
                id,
                InventoryItemRecord {
                    item_id: id,
                    type_id: 587,
                    owner_id: 1001,
                    location_id: sys_id,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            snap.item_positions.insert(id, [100.0, 200.0, 300.0]);
        }
    });

    let mut bp = Ballpark::new(sys_id as u32);
    bp.current_tick = 1; // NOT % 5

    let add_b = |bp: &mut Ballpark, id: BallId, pos: DVec3, vel: DVec3, mode: MovementMode| {
        let mut b = make_ship_ball(id, pos, mode);
        b.velocity = vel;
        bp.add_ball(b);
    };

    add_b(&mut bp, id_moved, DVec3::new(100.02, 200.0, 300.0), DVec3::ZERO, MovementMode::Stop);
    add_b(&mut bp, id_tiny, DVec3::new(100.0005, 200.0, 300.0), DVec3::ZERO, MovementMode::Stop);
    add_b(&mut bp, id_cat11, DVec3::new(500.0, 200.0, 300.0), DVec3::ZERO, MovementMode::Stop);
    bp.ball_slim_meta.insert(
        id_cat11,
        SlimItemMeta {
            category_id: 11,
            ..Default::default()
        },
    );
    add_b(&mut bp, id_nan, DVec3::new(f64::NAN, 200.0, 300.0), DVec3::ZERO, MovementMode::Stop);

    let empty_epochs = HashMap::new();
    // 1. Inside write lock on current thread, persist_ball_positions_in_db returns immediately
    db.with_mut_snapshot(|_| {
        persist_ball_positions_in_db(&bp, &[id_moved], &Some(db.clone()), &empty_epochs);
    });
    db.with_snapshot(|snap| {
        assert_eq!(snap.item_positions[&id_moved], [100.0, 200.0, 300.0]);
    });

    // 2. Outside write lock: updates moved (>1e-6), skips tiny (<=1e-6), cat 11, NaN
    persist_ball_positions_in_db(
        &bp,
        &[id_moved, id_tiny, id_cat11, id_nan],
        &Some(db.clone()),
        &empty_epochs,
    );
    db.with_snapshot(|snap| {
        assert_eq!(snap.item_positions[&id_moved], [100.02, 200.0, 300.0]);
        assert_eq!(snap.item_positions[&id_tiny], [100.0, 200.0, 300.0]);
        assert_eq!(snap.item_positions[&id_cat11], [100.0, 200.0, 300.0]);
        assert_eq!(snap.item_positions[&id_nan], [100.0, 200.0, 300.0]);
    });

    // Reset id_moved and clear id_stop_zero prior position for persist_landed_warps_in_db setup
    db.with_mut_snapshot(|snap| {
        snap.item_positions.insert(id_moved, [100.0, 200.0, 300.0]);
        snap.item_positions.remove(&id_stop_zero);
    });

    add_b(
        &mut bp,
        id_static,
        DVec3::new(900.0, 200.0, 300.0),
        DVec3::new(10.0, 0.0, 0.0),
        MovementMode::GotoDirection { direction: DVec3::X },
    );
    bp.static_ball_ids.insert(id_static);

    add_b(
        &mut bp,
        id_warp_cruise,
        DVec3::new(900.0, 200.0, 300.0),
        DVec3::new(1000.0, 0.0, 0.0),
        MovementMode::Warp {
            origin: DVec3::ZERO,
            destination: DVec3::new(1e9, 0.0, 0.0),
            warp_speed_au_s: 3.0,
            total_distance: 1e9,
            phase: WarpPhase::Cruising,
            elapsed_warp_time: 5.0,
        },
    );
    add_b(
        &mut bp,
        id_warp_align,
        DVec3::new(900.0, 200.0, 300.0),
        DVec3::new(50.0, 0.0, 0.0),
        MovementMode::Warp {
            origin: DVec3::ZERO,
            destination: DVec3::new(1e9, 0.0, 0.0),
            warp_speed_au_s: 3.0,
            total_distance: 1e9,
            phase: WarpPhase::Aligning,
            elapsed_warp_time: 1.0,
        },
    );
    add_b(
        &mut bp,
        id_stop_zero,
        DVec3::new(900.0, 200.0, 300.0),
        DVec3::ZERO,
        MovementMode::Stop,
    );
    add_b(
        &mut bp,
        id_subwarp_near,
        DVec3::new(199.9, 200.0, 300.0), // disp_sq = 99.9^2 < 10_000.0
        DVec3::new(50.0, 0.0, 0.0),
        MovementMode::GotoDirection { direction: DVec3::X },
    );
    add_b(
        &mut bp,
        id_subwarp_far,
        DVec3::new(200.0, 200.0, 300.0), // disp_sq = 100.0^2 >= 10_000.0
        DVec3::new(50.0, 0.0, 0.0),
        MovementMode::GotoDirection { direction: DVec3::X },
    );
    add_b(
        &mut bp,
        id_stop_imm_ok,
        DVec3::new(101.0, 200.0, 300.0),
        DVec3::new(0.5, 0.0, 0.0), // vel_sq = 0.25 <= 1.0
        MovementMode::Stop,
    );
    add_b(
        &mut bp,
        id_stop_imm_fast,
        DVec3::new(101.0, 200.0, 300.0),
        DVec3::new(2.0, 0.0, 0.0), // vel_sq = 4.0 > 1.0
        MovementMode::Stop,
    );
    add_b(
        &mut bp,
        id_setpos_tiny,
        DVec3::new(100.0005, 200.0, 300.0), // delta_sq = 2.5e-7 <= 1e-6
        DVec3::ZERO,
        MovementMode::Stop,
    );
    add_b(
        &mut bp,
        id_setpos_ok,
        DVec3::new(100.02, 200.0, 300.0), // delta_sq = 4e-4 > 1e-4
        DVec3::new(1000.0, 0.0, 0.0),
        MovementMode::Warp {
            origin: DVec3::ZERO,
            destination: DVec3::new(1e9, 0.0, 0.0),
            warp_speed_au_s: 3.0,
            total_distance: 1e9,
            phase: WarpPhase::Cruising,
            elapsed_warp_time: 5.0,
        },
    );

    let evs = vec![
        DestinyEvent::SetBallPosition {
            ball_id: id_setpos_tiny,
            position: [100.0005, 200.0, 300.0],
        },
        DestinyEvent::SetBallPosition {
            ball_id: id_setpos_ok,
            position: [100.02, 200.0, 300.0],
        },
    ];

    // Write-locked skips completely
    db.with_mut_snapshot(|_| {
        persist_landed_warps_in_db(&bp, &evs, &Some(db.clone()), &empty_epochs);
    });
    db.with_snapshot(|snap| {
        assert_eq!(snap.item_positions[&id_stop_imm_ok], [100.0, 200.0, 300.0]);
    });

    // Tick 1: immediate SetBallPosition/Stop + >= SUBWARP_FLUSH_DISPLACEMENT_SQ_M2 flush
    persist_landed_warps_in_db(&bp, &evs, &Some(db.clone()), &empty_epochs);
    db.with_snapshot(|snap| {
        assert_eq!(snap.item_positions[&id_stop_imm_ok], [101.0, 200.0, 300.0]);
        assert_eq!(snap.item_positions[&id_stop_imm_fast], [100.0, 200.0, 300.0]);
        assert_eq!(snap.item_positions[&id_setpos_tiny], [100.0, 200.0, 300.0]);
        assert_eq!(snap.item_positions[&id_setpos_ok], [100.02, 200.0, 300.0]);
        assert_eq!(snap.item_positions[&id_subwarp_near], [100.0, 200.0, 300.0]);
        assert_eq!(snap.item_positions[&id_subwarp_far], [200.0, 200.0, 300.0]);
        assert_eq!(snap.item_positions[&id_static], [100.0, 200.0, 300.0]);
        assert_eq!(snap.item_positions[&id_cat11], [100.0, 200.0, 300.0]);
        assert_eq!(snap.item_positions[&id_nan], [100.0, 200.0, 300.0]);
        assert_eq!(snap.item_positions[&id_warp_cruise], [100.0, 200.0, 300.0]);
        assert!(!snap.item_positions.contains_key(&id_stop_zero));
    });

    // Tick 5 (% 5 == 0): id_subwarp_near (<100m disp), id_warp_align flushes; id_warp_cruise stays skipped, id_stop_zero has no DB row
    bp.current_tick = 5;
    persist_landed_warps_in_db(&bp, &[], &Some(db.clone()), &empty_epochs);
    db.with_snapshot(|snap| {
        assert_eq!(snap.item_positions[&id_subwarp_near], [199.9, 200.0, 300.0]);
        assert_eq!(snap.item_positions[&id_warp_align], [900.0, 200.0, 300.0]);
        assert_eq!(snap.item_positions[&id_warp_cruise], [100.0, 200.0, 300.0]);
        assert!(!snap.item_positions.contains_key(&id_stop_zero));
    });

    // 3. fast_forward_clock_in_actor advances tick, sim_elapsed_secs, ball position, and shared caches
    let ball_pos_map = Arc::new(BallPositionSyncCache::new_standalone());
    let scrambled_map = Arc::new(eve_db::lock_rank::RankedRwLock::new(HashSet::new()));
    let tick_before = bp.current_tick;
    let mut sim_elapsed = 10.0;
    let (ev_tx, _) = tokio::sync::broadcast::channel::<crate::system_actor::TickBroadcast>(16);
    fast_forward_clock_in_actor(
        sys_id as u32,
        &mut bp,
        id_subwarp_far,
        4,
        &mut sim_elapsed,
        &Some(db.clone()),
        &ball_pos_map,
        &scrambled_map,
        &ev_tx,
    );
    assert!((sim_elapsed - 14.0).abs() < 1e-6);
    assert_eq!(bp.current_tick, tick_before);
    assert!(bp.balls[&id_subwarp_far].position.x > 200.0);
    assert!(ball_pos_map.read().unwrap().get(&id_subwarp_far).is_some());
}

#[test]
fn incremental_sync_ball_positions_tracks_dynamic_moves_and_static_changes() {
    let mut bp = Ballpark::new(30_000_142);
    bp.add_static_ball(
        Ball {
            id: 40_000_001,
            type_id: 1230,
            position: DVec3::new(10_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1e9,
            radius: 100.0,
            speed_fraction: 0.0,
            mode: MovementMode::Rigid,
        },
        25,
    );
    bp.add_ball(Ball {
        id: 500_001,
        type_id: 587,
        position: DVec3::new(0.0, 100.0, 0.0),
        velocity: DVec3::X * 200.0,
        max_velocity: 300.0,
        inertia: 3.0,
        mass: 1e6,
        radius: 40.0,
        speed_fraction: 1.0,
        mode: MovementMode::GotoDirection {
            direction: DVec3::X,
        },
    });

    let scram = Arc::new(eve_db::lock_rank::RankedRwLock::new(HashSet::new()));
    let warps = Arc::new(eve_db::lock_rank::RankedRwLock::new(HashMap::new()));
    let tethered = Arc::new(eve_db::lock_rank::RankedRwLock::new(HashSet::new()));
    let cache = Arc::new(BallPositionSyncCache::new(Arc::clone(&warps), tethered));

    // 1. Initial populate
    sync_ball_positions(&bp, &cache, &scram);
    assert_eq!(cache.read().unwrap().len(), 2);
    assert_eq!(cache.read().unwrap()[&40_000_001], DVec3::new(10_000.0, 0.0, 0.0));

    // 2. Dynamic movement + swap without static change
    let _ = bp.step(1.0);
    sync_ball_positions(&bp, &cache, &scram);
    assert_eq!(
        cache.read().unwrap()[&500_001],
        bp.balls[&500_001].position
    );

    // 3. Remove dynamic 500_001 and add dynamic 500_002 in the same tick (same total len!)
    bp.remove_ball(500_001);
    bp.add_ball(Ball {
        id: 500_002,
        type_id: 587,
        position: DVec3::new(50.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 3.0,
        mass: 1e6,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Warp {
            origin: DVec3::ZERO,
            destination: DVec3::new(1e11, 0.0, 0.0),
            warp_speed_au_s: 3.0,
            total_distance: 1e11,
            phase: eve_destiny::WarpPhase::Cruising,
            elapsed_warp_time: 2.0,
        },
    });
    sync_ball_positions(&bp, &cache, &scram);
    assert!(!cache.read().unwrap().contains_key(&500_001));
    assert_eq!(cache.read().unwrap()[&500_002], DVec3::new(50.0, 0.0, 0.0));
    assert_eq!(warps.read().unwrap().get(&500_002), Some(&DVec3::new(1e11, 0.0, 0.0)));

    // 4. Static removal + addition updates cache cleanly via static_epoch
    bp.remove_ball(40_000_001);
    bp.add_static_ball(
        Ball {
            id: 40_000_002,
            type_id: 1230,
            position: DVec3::new(20_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1e9,
            radius: 100.0,
            speed_fraction: 0.0,
            mode: MovementMode::Rigid,
        },
        25,
    );
    sync_ball_positions(&bp, &cache, &scram);
    assert!(!cache.read().unwrap().contains_key(&40_000_001));
    assert_eq!(cache.read().unwrap()[&40_000_002], DVec3::new(20_000.0, 0.0, 0.0));
}

#[test]
fn fast_forward_clock_preserves_tick_stamp_across_repeated_calls() {
    let mut bp = Ballpark::new(30_000_142);
    bp.current_tick = 1_000;
    let ship_id = 1_897_140_648;
    bp.add_ball(Ball {
        id: ship_id,
        type_id: 11_567,
        position: DVec3::ZERO,
        velocity: DVec3::ZERO,
        max_velocity: 70.0,
        inertia: 0.034,
        mass: 2.275e9,
        radius: 7_500.0,
        speed_fraction: 1.0,
        mode: MovementMode::GotoDirection { direction: DVec3::X },
    });
    let cache = Arc::new(BallPositionSyncCache::new_standalone());
    let scram = Arc::new(eve_db::lock_rank::RankedRwLock::new(HashSet::new()));
    let (tx, mut rx) = tokio::sync::broadcast::channel(16);
    let mut sim_elapsed = 0.0;

    // Repeated AdvanceClock calls must advance simulation state without pushing
    // `ballpark.current_tick` cumulatively ahead of client Destiny `currentTime` (`#1159`, `#1165`).
    for call_idx in 1..=5 {
        fast_forward_clock_in_actor(
            30_000_142,
            &mut bp,
            ship_id,
            10,
            &mut sim_elapsed,
            &None,
            &cache,
            &scram,
            &tx,
        );
        assert_eq!(
            bp.current_tick, 1_000,
            "call {call_idx} must not advance current_tick ahead of client clock"
        );
        let broadcast = rx.try_recv().expect("expected tick broadcast");
        assert_eq!(broadcast.tick, 1_000);
        assert!(
            broadcast
                .events
                .iter()
                .any(|e| matches!(e, DestinyEvent::SetBallPosition { ball_id, .. } if *ball_id == ship_id))
        );
    }
    assert!((sim_elapsed - 50.0).abs() < 1e-9);
    assert!(bp.balls[&ship_id].position.x > 0.0);
}

#[test]
fn fast_forward_clock_passively_recharges_stationary_ship_past_300s_cap_without_tick_broadcast() {
    let sys_id = 30_004_759u32;
    let ship_id = 99_003_901i64;
    let db = Arc::new(WorldRepository::with_demo_seed());
    db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: 90_000_001,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                dynamic_attributes: std::collections::HashMap::new(),
                source_mutaplasmid_id: None,
                insured_payout_isk: 0.0,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
            },
        );
        let prev_meta = snap.sp6_lifecycle.ship_combat_hp.get(&(-ship_id)).copied();
        let cap_encoded = prev_meta.map(|m| m.shield_hp).unwrap_or(0.0);
        let next_epoch = prev_meta
            .map(|m| m.hull_hp.max(0.0).round() as u64)
            .unwrap_or(0)
            .saturating_add(1);
        snap.sp6_lifecycle.ship_combat_hp.insert(
            -ship_id,
            eve_db::PersistedCombatHp {
                shield_hp: cap_encoded,
                armor_hp: f64::from(sys_id),
                hull_hp: next_epoch as f64,
            },
        );
    });
    let pos_map = Arc::new(BallPositionSyncCache::new_standalone());
    let scram_cache = Arc::new(eve_db::lock_rank::RankedRwLock::new(HashSet::new()));
    let (tx, mut rx) = tokio::sync::broadcast::channel::<crate::system_actor::TickBroadcast>(16);
    let mut bp = Ballpark::new(sys_id);
    bp.add_ball(make_ship_ball(ship_id, DVec3::ZERO, MovementMode::Stop));
    let mut cs = CombatState::new();
    cs.max_capacitor = 168_750.0;
    cs.capacitor = 100.0;
    cs.capacitor_recharge_time_ms = 5_625_000.0;
    cs.max_shield_hp = 200_000.0;
    cs.shield_hp = 10_000.0;
    cs.shield_recharge_time_ms = 2_500_000.0;
    bp.combat_states.insert(ship_id, cs);

    let tick_before = bp.current_tick;
    let mut sim_elapsed = 0.0;
    fast_forward_clock_in_actor(
        sys_id,
        &mut bp,
        ship_id,
        6_000,
        &mut sim_elapsed,
        &Some(Arc::clone(&db)),
        &pos_map,
        &scram_cache,
        &tx,
    );

    assert_eq!(sim_elapsed, 0.0, "stationary fast-forward must not advance sim_elapsed");
    assert_eq!(bp.current_tick, tick_before, "#1159/#1165: current_tick must stay anchored");
    assert!(rx.try_recv().is_err(), "stationary recharge must not flood TickBroadcast");
    let post = &bp.combat_states[&ship_id];
    assert!(
        post.capacitor > 165_000.0,
        "6000s passive recharge over 5625s recharge time must refill Titan cap, got {}",
        post.capacitor
    );
    assert!(
        post.shield_hp > 195_000.0,
        "6000s passive shield recharge over 2500s recharge time must refill shield, got {}",
        post.shield_hp
    );
    let persisted = db
        .with_snapshot(|s| s.sp6_lifecycle.ship_combat_hp.get(&ship_id).copied())
        .expect("SP6 persisted HP should be updated after passive fast-forward recharge");
    assert!((persisted.shield_hp - post.shield_hp).abs() < 1e-3);
}

#[test]
fn clear_landed_warp_tracking_from_events_emits_warp_finished_for_return_warps_but_not_emergency() {
    use crate::system_actor::types::{ActorWarpState, WarpProvenance};
    use std::collections::HashMap;

    let mut ballpark = Ballpark::new(30_000_142);
    let ship_return_prov = 1_001_i64;
    let ship_return_set_only = 1_002_i64;
    let ship_emergency = 1_003_i64;
    let ship_still_warping = 1_004_i64;
    let ship_player_warp = 1_005_i64;

    ballpark.add_ball(make_ship_ball(ship_return_prov, DVec3::ZERO, MovementMode::Stop));
    ballpark.add_ball(make_ship_ball(
        ship_return_set_only,
        DVec3::ZERO,
        MovementMode::Stop,
    ));
    ballpark.add_ball(make_ship_ball(ship_emergency, DVec3::ZERO, MovementMode::Stop));
    ballpark.add_ball(make_ship_ball(
        ship_still_warping,
        DVec3::new(100_000.0, 0.0, 0.0),
        MovementMode::new_warp(
            DVec3::new(100_000.0, 0.0, 0.0),
            DVec3::new(10_000_000.0, 0.0, 0.0),
            3.0,
        ),
    ));
    ballpark.add_ball(make_ship_ball(ship_player_warp, DVec3::ZERO, MovementMode::Stop));

    let mut warp_state = ActorWarpState {
        provenance: HashMap::from([
            (ship_return_prov, WarpProvenance::ReconnectReturnWarp),
            (ship_emergency, WarpProvenance::DisconnectedEmergencyWarp),
            (ship_still_warping, WarpProvenance::PlayerOrFleetWarp),
            (ship_player_warp, WarpProvenance::PlayerOrFleetWarp),
        ]),
        active_warps: HashMap::from([
            (ship_still_warping, 90_000_001_i64),
            (ship_player_warp, 90_000_002_i64),
        ]),
        return_warps: HashSet::from([ship_return_prov, ship_return_set_only]),
        pending_warp_finished: HashSet::new(),
        pending_post_warp_actions: HashMap::new(),
    };

    let events = vec![
        DestinyEvent::Stop {
            ball_id: ship_return_prov,
        },
        DestinyEvent::OnDeactivatingWarp {
            ball_id: ship_return_prov,
        },
        DestinyEvent::Stop {
            ball_id: ship_return_set_only,
        },
        DestinyEvent::OnDeactivatingWarp {
            ball_id: ship_return_set_only,
        },
        DestinyEvent::Stop {
            ball_id: ship_emergency,
        },
        DestinyEvent::OnDeactivatingWarp {
            ball_id: ship_emergency,
        },
        // Lead-in OnDeactivatingWarp while ship_still_warping is still in Warp mode (no Stop): must not clear.
        DestinyEvent::OnDeactivatingWarp {
            ball_id: ship_still_warping,
        },
        DestinyEvent::Stop {
            ball_id: ship_player_warp,
        },
        DestinyEvent::OnDeactivatingWarp {
            ball_id: ship_player_warp,
        },
    ];

    clear_landed_warp_tracking_from_events(&ballpark, &events, &mut warp_state);

    assert!(!warp_state.provenance.contains_key(&ship_return_prov));
    assert!(!warp_state.provenance.contains_key(&ship_emergency));
    assert!(!warp_state.provenance.contains_key(&ship_player_warp));
    assert_eq!(
        warp_state.provenance.get(&ship_still_warping),
        Some(&WarpProvenance::PlayerOrFleetWarp)
    );

    assert!(warp_state.return_warps.is_empty());
    assert!(warp_state.active_warps.contains_key(&ship_still_warping));
    assert!(!warp_state.active_warps.contains_key(&ship_player_warp));

    let pending = &warp_state.pending_warp_finished;
    assert!(
        pending.contains(&ship_return_prov),
        "ReconnectReturnWarp landing must defer OnWarpFinished via pending_warp_finished (#1454)"
    );
    assert!(
        pending.contains(&ship_return_set_only),
        "return_warps tracking without provenance entry must still defer OnWarpFinished (#1454)"
    );
    assert!(
        pending.contains(&ship_player_warp),
        "PlayerOrFleetWarp landing must defer OnWarpFinished"
    );
    assert!(
        !pending.contains(&ship_emergency),
        "DisconnectedEmergencyWarp must NOT emit OnWarpFinished"
    );
    assert!(
        !pending.contains(&ship_still_warping),
        "in-flight warp without Stop event must NOT queue OnWarpFinished"
    );
}

#[tokio::test]
async fn actor_stop_restart_isolates_ball_position_velocity_tether_and_warp_caches() {
    let registry = Arc::new(SystemRegistry::new());
    let sys_id = 30_000_142_u32;
    let ship_id = 99_901_001_i64;
    let dest = DVec3::new(1_000_000_000.0, 250_000.0, -500_000.0);

    let h1 = registry.get_or_spawn(sys_id);
    let mut ship_ball = make_ship_ball(
        ship_id,
        DVec3::new(1_000.0, 2_000.0, 3_000.0),
        MovementMode::Warp {
            origin: DVec3::ZERO,
            destination: dest,
            warp_speed_au_s: 3.0,
            total_distance: dest.length(),
            phase: eve_destiny::WarpPhase::Cruising,
            elapsed_warp_time: 4.0,
        },
    );
    ship_ball.velocity = DVec3::new(150.0, -25.0, 40.0);
    let mut cs = CombatState::new();
    cs.is_tethered = true;
    h1.spawn_ball_with_combat(ship_ball, cs).await.unwrap();

    assert_eq!(h1.get_ball_velocity_sync(ship_id), Some([150.0, -25.0, 40.0]));
    assert_eq!(
        h1.ball_positions.get_velocity(ship_id),
        Some([150.0, -25.0, 40.0])
    );
    assert!(h1.is_ball_tethered_sync(ship_id));
    assert!(h1.tethered_balls.read().unwrap().contains(&ship_id));
    assert_eq!(h1.committed_warp_destination_sync(ship_id), Some(dest));
    assert_eq!(
        h1.committed_warp_balls.read().unwrap().get(&ship_id).copied(),
        Some(dest)
    );
    drop(h1);

    assert!(registry.stop_system(sys_id).await);
    let h2 = registry.get_or_spawn(sys_id);
    assert_eq!(h2.get_ball_velocity_sync(ship_id), None);
    assert_eq!(h2.ball_positions.get_velocity(ship_id), None);
    assert!(!h2.is_ball_tethered_sync(ship_id));
    assert!(!h2.tethered_balls.read().unwrap().contains(&ship_id));
    assert_eq!(h2.committed_warp_destination_sync(ship_id), None);
    assert!(!h2.committed_warp_balls.read().unwrap().contains_key(&ship_id));
}

#[tokio::test]
async fn two_world_repositories_isolate_try_remove_ball_for_db() {
    let pair = eve_testkit::process_global_ratchet::TwoRepositoryPair::with_demo_seed_isolated();
    let db_a = pair.left_repo();
    let db_b = pair.right_repo();
    let sys_id = 30_000_142_u32;
    let ball_id = 99_901_002_i64;

    let reg_a = SystemRegistry::new();
    let reg_b = SystemRegistry::new();
    let h_a = reg_a.get_or_spawn(sys_id);
    let h_b = reg_b.get_or_spawn(sys_id);
    register_db_system_ballpark(db_a, sys_id, &h_a);
    register_db_system_ballpark(db_b, sys_id, &h_b);

    h_a.spawn_ball(make_ship_ball(
        ball_id,
        DVec3::new(100.0, 0.0, 0.0),
        MovementMode::Stop,
    ))
    .await
    .unwrap();
    h_b.spawn_ball(make_ship_ball(
        ball_id,
        DVec3::new(200.0, 0.0, 0.0),
        MovementMode::Stop,
    ))
    .await
    .unwrap();
    assert!(h_a.get_ball_snapshot(ball_id).await.unwrap().is_some());
    assert!(h_b.get_ball_snapshot(ball_id).await.unwrap().is_some());

    try_remove_ball_for_db(db_a, sys_id, ball_id);

    assert!(h_a.get_ball_snapshot(ball_id).await.unwrap().is_none());
    assert!(h_b.get_ball_snapshot(ball_id).await.unwrap().is_some());

    let weak_slot = db_a
        .get_transient_runtime_slot::<DbBallparkRegistry>(DB_BALLPARK_REGISTRY_SLOT)
        .flatten()
        .map(|slot| Arc::downgrade(&slot))
        .expect("db_a DbBallparkRegistry slot initialized");
    assert!(weak_slot.upgrade().is_some());
    drop(h_a);
    drop(reg_a);
    drop(h_b);
    drop(reg_b);
    drop(pair);
    assert!(
        weak_slot.upgrade().is_none(),
        "dropping WorldRepository must free DbBallparkRegistry transient runtime slot"
    );
}

#[test]
fn apply_pending_post_warp_actions_preserves_grid_transition_removals_and_drops_despawned() {
    use crate::system_actor::protection::ActorProtectionMutCtx;
    use crate::system_actor::types::{PendingPostWarpAction, SystemActorState};
    use crate::system_actor::post_unlock::PostUnlockOps;

    let ship_coast = 77_001_i64;
    let ship_align = 77_002_i64;
    let ship_despawned_batch = 77_003_i64;
    let ship_despawned_single = 77_004_i64;

    let mut bp = Ballpark::new(30_000_142);
    let mut coast_ball = make_ship_ball(ship_coast, DVec3::new(1_000.0, 0.0, 0.0), MovementMode::Stop);
    coast_ball.velocity = DVec3::new(25.0, 0.0, 0.0);
    coast_ball.speed_fraction = 0.0;
    bp.add_ball(coast_ball);
    bp.combat_states.insert(
        ship_coast,
        CombatState {
            warp_exit_invulnerable_remaining_ticks: 10,
            ..CombatState::default()
        },
    );

    let mut align_ball = make_ship_ball(ship_align, DVec3::new(2_000.0, 0.0, 0.0), MovementMode::Stop);
    align_ball.velocity = DVec3::new(15.0, 0.0, 0.0);
    align_ball.speed_fraction = 0.0;
    bp.add_ball(align_ball);
    bp.combat_states.insert(
        ship_align,
        CombatState {
            warp_exit_invulnerable_remaining_ticks: 10,
            ..CombatState::default()
        },
    );

    let mut st = SystemActorState::default();
    st.warp_state
        .pending_post_warp_actions
        .insert(ship_coast, PendingPostWarpAction::Stop);
    st.warp_state.pending_post_warp_actions.insert(
        ship_align,
        PendingPostWarpAction::AlignToPoint {
            target_pos: DVec3::new(2_000.0, 10_000.0, 0.0),
        },
    );
    st.warp_state
        .pending_post_warp_actions
        .insert(ship_despawned_batch, PendingPostWarpAction::Stop);
    st.warp_state
        .pending_post_warp_actions
        .insert(ship_despawned_single, PendingPostWarpAction::Stop);

    let ball_positions = Arc::new(BallPositionSyncCache::new_standalone());
    let scrambled_balls = Arc::new(eve_db::lock_rank::RankedRwLock::new(HashSet::new()));
    let active_module_ships = Arc::new(eve_db::lock_rank::RankedRwLock::new(HashSet::new()));
    let mut ops = PostUnlockOps::default();
    let hook = None;
    let mut pctx = ActorProtectionMutCtx {
        solar_system_id: 30_000_142,
        ballpark: &mut bp,
        actor_st: &mut st,
        ball_positions: &ball_positions,
        scrambled_balls: &scrambled_balls,
        active_module_ships: &active_module_ships,
        deactivation_sink_hook: &hook,
        post_unlock_ops: &mut ops,
    };

    // Simulate grid-transition RemoveBalls/RemoveBall arriving BEFORE Stop/OnDeactivatingWarp.
    let step_events = vec![
        DestinyEvent::RemoveBalls {
            ball_ids: vec![ship_coast, ship_despawned_batch],
        },
        DestinyEvent::RemoveBall {
            ball_id: ship_align,
        },
        DestinyEvent::RemoveBall {
            ball_id: ship_despawned_single,
        },
        DestinyEvent::Stop { ball_id: ship_coast },
        DestinyEvent::OnDeactivatingWarp {
            ball_id: ship_align,
        },
    ];
    let emitted = apply_pending_post_warp_actions_in_step(&mut pctx, &step_events);
    assert!(!emitted.is_empty());
    assert!(st.warp_state.pending_post_warp_actions.is_empty());
    assert_eq!(bp.balls[&ship_coast].velocity, DVec3::ZERO);
    assert_eq!(
        bp.combat_states[&ship_coast].warp_exit_invulnerable_remaining_ticks,
        0
    );
    assert!(matches!(
        bp.balls[&ship_align].mode,
        MovementMode::GotoDirection { .. }
    ));
    assert_eq!(
        bp.combat_states[&ship_align].warp_exit_invulnerable_remaining_ticks,
        0
    );
}

#[test]
fn fast_forward_clock_steps_stationary_target_locks_and_emits_lock_hooks() {
    use crate::system_actor::post_unlock::{DeferredTargetLockHookOp, PostUnlockIntent, PostUnlockOps};
    use crate::system_actor::types::ActorWarpState;
    use eve_destiny::{SlimItemMeta, TargetLock};

    let sys_id = 30_000_142u32;
    let ship_id = 1_001i64;
    let rock_id = 2_001i64;
    let char_id = 90_000_001i64;

    // 1. Stationary idle ship without invuln, locks, or active work still fast-paths O(1) recharge.
    let mut bp_idle = Ballpark::new(sys_id);
    let mut cs_idle = CombatState::default();
    cs_idle.shield_hp = 100.0;
    cs_idle.capacitor = 100.0;
    bp_idle.add_ball(make_ship_ball(ship_id, DVec3::ZERO, MovementMode::Stop));
    bp_idle.combat_states.insert(ship_id, cs_idle);
    let ball_positions = Arc::new(BallPositionSyncCache::new_standalone());
    let scrambled = Arc::new(eve_db::lock_rank::RankedRwLock::new(HashSet::new()));
    let (event_tx, mut event_rx) = tokio::sync::broadcast::channel(16);
    let mut sim_elapsed_idle = 0.0;
    let mut warp_state = ActorWarpState::default();
    let mut post_unlock_idle = PostUnlockOps::default();
    fast_forward_clock_in_actor_collecting(
        sys_id,
        &mut bp_idle,
        ship_id,
        60,
        &mut sim_elapsed_idle,
        &None,
        &HashMap::new(),
        &ball_positions,
        &scrambled,
        &event_tx,
        None,
        &mut warp_state,
        false,
        &mut post_unlock_idle,
    );
    assert_eq!(sim_elapsed_idle, 0.0, "idle stationary ship must not step simulation");
    assert!(event_rx.try_recv().is_err(), "idle stationary ship must not emit TickBroadcast");
    assert!(bp_idle.combat_states[&ship_id].shield_hp > 100.0);

    // 2. Stationary non-invulnerable ship with a pending target lock MUST step ballpark (#1762)
    // and push PostUnlockIntent::TargetLockHook (#1781), then recharge remaining unstepped secs.
    let mut bp_stat = Ballpark::new(sys_id);
    let mut cs_stat = CombatState::default();
    cs_stat.shield_hp = 100.0;
    cs_stat.capacitor = 100.0;
    assert!(!cs_stat.is_invulnerable());
    bp_stat.add_ball(make_ship_ball(ship_id, DVec3::ZERO, MovementMode::Stop));
    bp_stat.combat_states.insert(ship_id, cs_stat);
    bp_stat.add_ball(make_ship_ball(rock_id, DVec3::new(3_000.0, 0.0, 0.0), MovementMode::Stop));
    bp_stat.combat_states.insert(rock_id, CombatState::default());
    bp_stat.ball_slim_meta.insert(
        ship_id,
        SlimItemMeta {
            char_id: Some(char_id),
            ..Default::default()
        },
    );
    let _ = bp_stat.add_target_lock(
        ship_id,
        TargetLock {
            target_id: rock_id,
            lock_time_ms: 2_500.0,
            remaining_lock_ms: 2_500.0,
            locked: false,
            max_range_m: Some(50_000.0),
        },
    );
    let mut sim_elapsed_stat = 0.0;
    let mut post_unlock_stat = PostUnlockOps::default();
    let initial_tick = bp_stat.current_tick;
    fast_forward_clock_in_actor_collecting(
        sys_id,
        &mut bp_stat,
        ship_id,
        6,
        &mut sim_elapsed_stat,
        &None,
        &HashMap::new(),
        &ball_positions,
        &scrambled,
        &event_tx,
        None,
        &mut warp_state,
        false,
        &mut post_unlock_stat,
    );
    assert_eq!(sim_elapsed_stat, 3.0, "2.5s lock should step 3s and stop once lock completes");
    assert_eq!(bp_stat.current_tick, initial_tick, "fast_forward must preserve initial tick stamp");
    let locks_stat = bp_stat.get_target_locks(ship_id);
    assert_eq!(locks_stat.len(), 1);
    assert!(locks_stat[0].locked, "stationary target lock must finish during fast_forward (#1762)");
    assert_eq!(locks_stat[0].remaining_lock_ms, 0.0);
    assert!(
        post_unlock_stat.intents.iter().any(|intent| matches!(
            intent,
            PostUnlockIntent::TargetLockHook(DeferredTargetLockHookOp {
                char_id: c,
                target_id: t,
            }) if *c == char_id && *t == rock_id
        )),
        "stationary lock completion must queue TargetLockHook (#1781): {:?}",
        post_unlock_stat.intents
    );
    assert!(bp_stat.combat_states[&ship_id].shield_hp > 100.0);
    let _ = event_rx.try_recv().expect("stationary stepped fast_forward emits TickBroadcast");

    // 3. Moving ship completing a target lock inside fast_forward must also queue TargetLockHook (#1781).
    let mut bp_mov = Ballpark::new(sys_id);
    bp_mov.add_ball(make_ship_ball(
        ship_id,
        DVec3::ZERO,
        MovementMode::Follow {
            target_id: rock_id,
            range: 1_000.0,
        },
    ));
    bp_mov.combat_states.insert(ship_id, CombatState::default());
    bp_mov.add_ball(make_ship_ball(rock_id, DVec3::new(5_000.0, 0.0, 0.0), MovementMode::Stop));
    bp_mov.combat_states.insert(rock_id, CombatState::default());
    bp_mov.ball_slim_meta.insert(
        ship_id,
        SlimItemMeta {
            char_id: Some(char_id),
            ..Default::default()
        },
    );
    let _ = bp_mov.add_target_lock(
        ship_id,
        TargetLock {
            target_id: rock_id,
            lock_time_ms: 2_500.0,
            remaining_lock_ms: 2_500.0,
            locked: false,
            max_range_m: Some(50_000.0),
        },
    );
    let mut sim_elapsed_mov = 0.0;
    let mut post_unlock_mov = PostUnlockOps::default();
    fast_forward_clock_in_actor_collecting(
        sys_id,
        &mut bp_mov,
        ship_id,
        4,
        &mut sim_elapsed_mov,
        &None,
        &HashMap::new(),
        &ball_positions,
        &scrambled,
        &event_tx,
        None,
        &mut warp_state,
        false,
        &mut post_unlock_mov,
    );
    assert_eq!(sim_elapsed_mov, 4.0);
    assert!(bp_mov.get_target_locks(ship_id)[0].locked);
    assert!(
        post_unlock_mov.intents.iter().any(|intent| matches!(
            intent,
            PostUnlockIntent::TargetLockHook(DeferredTargetLockHookOp {
                char_id: c,
                target_id: t,
            }) if *c == char_id && *t == rock_id
        )),
        "moving lock completion inside fast_forward must queue TargetLockHook (#1781): {:?}",
        post_unlock_mov.intents
    );
}

#[tokio::test]
async fn system_handle_fast_forward_clock_runs_target_lock_and_destruction_hooks() {
    use crate::system_actor::types::ActiveModuleCycle;
    use eve_destiny::{DamageVector, SlimItemMeta, TargetLock};
    use std::sync::Mutex;

    let sys_id = 30_000_142u32;
    let reg = SystemRegistry::new();
    let lock_calls: Arc<Mutex<Vec<(i64, i64)>>> = Arc::new(Mutex::new(Vec::new()));
    let lock_calls_c = Arc::clone(&lock_calls);
    reg.set_target_lock_completed_hook(Arc::new(move |cid, tid| {
        lock_calls_c.lock().unwrap().push((cid, tid));
    }));

    let death_calls: Arc<Mutex<Vec<(u32, i64, Option<i64>)>>> = Arc::new(Mutex::new(Vec::new()));
    let death_calls_c = Arc::clone(&death_calls);
    reg.set_npc_death_hook(Arc::new(move |sid, bid, killer| {
        let calls = Arc::clone(&death_calls_c);
        Box::pin(async move {
            calls.lock().unwrap().push((sid, bid, killer));
        })
    }));

    let step_hook_calls: Arc<Mutex<Vec<(u32, f64, Vec<(i64, Option<i64>)>)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let step_hook_c = Arc::clone(&step_hook_calls);
    reg.set_system_step_hook(Arc::new(move |sid, dt, destroyed| {
        let calls = Arc::clone(&step_hook_c);
        Box::pin(async move {
            calls.lock().unwrap().push((sid, dt, destroyed));
        })
    }));

    let handle = reg.get_or_spawn(sys_id);
    let ship_id = 10_001i64;
    let npc_id = 20_001i64;
    let char_id = 90_000_001i64;

    handle.try_spawn_ball_with_meta(
        make_ship_ball(ship_id, DVec3::ZERO, MovementMode::Stop),
        CombatState::default(),
        SlimItemMeta {
            char_id: Some(char_id),
            ..Default::default()
        },
    );
    let mut npc_cs = CombatState::default();
    npc_cs.shield_hp = 0.0;
    npc_cs.max_shield_hp = 100.0;
    npc_cs.shield_resonance = [1.0; 4];
    npc_cs.armor_hp = 0.0;
    npc_cs.max_armor_hp = 100.0;
    npc_cs.armor_resonance = [1.0; 4];
    npc_cs.structure_hp = 100.0;
    npc_cs.max_structure_hp = 100.0;
    npc_cs.structure_resonance = [1.0; 4];
    handle.try_spawn_ball_with_meta(
        make_ship_ball(npc_id, DVec3::new(2_500.0, 0.0, 0.0), MovementMode::Stop),
        npc_cs,
        SlimItemMeta::default(),
    );

    // 1. Stationary non-invulnerable target lock completes and fires target_lock_completed_hook.
    handle
        .add_target_lock(
            ship_id,
            TargetLock {
                target_id: npc_id,
                lock_time_ms: 2_000.0,
                remaining_lock_ms: 2_000.0,
                locked: false,
                max_range_m: Some(50_000.0),
            },
        )
        .await
        .expect("add_target_lock");
    handle.fast_forward_clock(ship_id, 5).await.expect("ff lock");
    let locks = handle.get_target_locks(ship_id).await.expect("get_target_locks");
    assert_eq!(locks.len(), 1);
    assert!(locks[0].locked, "SystemHandle::fast_forward_clock must finish stationary lock");
    assert_eq!(
        *lock_calls.lock().unwrap(),
        vec![(char_id, npc_id)],
        "TargetLockHook must fire before fast_forward_clock resolves (#1781)"
    );

    // 2. Active auto-repeating turret cycle advances across fast_forward_clock, destroys target,
    // and commits npc_death_hook + system_step_hook before fast_forward_clock returns (#1762).
    handle
        .add_module_cycle(ActiveModuleCycle {
            ship_id,
            owner_char_id: Some(char_id),
            module_id: 50_001,
            target_id: Some(npc_id),
            duration_s: 2.0,
            elapsed_s: 0.0,
            repeat: 1,
            damage_vector: DamageVector {
                em: 0.0,
                thermal: 0.0,
                kinetic: 60.0,
                explosive: 0.0,
            },
            effect_name: "projectileFired".to_string(),
            max_effective_range_m: Some(25_000.0),
            ..ActiveModuleCycle::default()
        })
        .await
        .expect("add_module_cycle");

    handle.fast_forward_clock(ship_id, 6).await.expect("ff combat cycles");
    assert!(
        handle.get_ball_snapshot(npc_id).await.unwrap().is_none(),
        "auto-repeat turret cycles (2x 60 kinetic > 100 hull in 4s) must destroy NPC during fast_forward_clock (#1762)"
    );
    assert!(
        handle.get_target_locks(ship_id).await.unwrap().is_empty(),
        "destroying target must clean up attacker target locks"
    );
    assert_eq!(
        *death_calls.lock().unwrap(),
        vec![(sys_id, npc_id, Some(char_id))],
        "npc_death_hook must fire during fast_forward_clock destruction"
    );
    let step_calls = step_hook_calls.lock().unwrap();
    assert!(
        step_calls
            .iter()
            .any(|(s, dt, d)| *s == sys_id && *dt > 0.0 && d.contains(&(npc_id, Some(char_id)))),
        "system_step_hook must receive destroyed ball batch during fast_forward_clock: {step_calls:?}"
    );
}

#[tokio::test]
async fn fast_forward_clock_rebases_guided_missile_timers_and_observer_remove_balls() {
    use crate::system_actor::types::ActiveModuleCycle;
    use eve_destiny::{DamageVector, SlimItemMeta};

    let sys_id = 30_000_142u32;
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let ammo_type_id = sde
        .types
        .values()
        .find(|t| t.category_id == 8 && t.group_id == 384)
        .expect("light missile ammo in canonical SDE")
        .type_id;
    let db = Arc::new(WorldRepository::with_demo_seed());
    let reg = SystemRegistry::with_sde_and_db(Arc::clone(&sde), Arc::clone(&db));
    let handle = reg.get_or_spawn(sys_id);

    let char_id = 90_000_001i64;
    let ship_id = 10_001i64;
    let observer_id = 10_002i64;
    let target_id = 20_001i64;
    let launcher_id = 50_001i64;

    db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            launcher_id,
            InventoryItemRecord {
                item_id: launcher_id,
                type_id: 2_410,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            50_002,
            InventoryItemRecord {
                item_id: 50_002,
                type_id: ammo_type_id,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 20,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    handle.try_spawn_ball_with_meta(
        make_ship_ball(ship_id, DVec3::ZERO, MovementMode::Stop),
        CombatState::default(),
        SlimItemMeta {
            char_id: Some(char_id),
            ..Default::default()
        },
    );
    handle.try_spawn_ball_with_meta(
        make_ship_ball(observer_id, DVec3::new(100.0, 0.0, 0.0), MovementMode::Stop),
        CombatState::default(),
        SlimItemMeta::default(),
    );
    let mut tgt_cs = CombatState::default();
    tgt_cs.shield_hp = 0.0;
    tgt_cs.max_shield_hp = 100.0;
    tgt_cs.shield_recharge_time_ms = 0.0;
    tgt_cs.armor_hp = 0.0;
    tgt_cs.max_armor_hp = 100.0;
    tgt_cs.structure_hp = 500.0;
    tgt_cs.max_structure_hp = 500.0;
    tgt_cs.structure_resonance = [1.0; 4];
    tgt_cs.signature_radius = 100.0;
    let mut tgt_ball = make_ship_ball(target_id, DVec3::new(5_000.0, 0.0, 0.0), MovementMode::Stop);
    tgt_ball.max_velocity = 0.0;
    tgt_ball.speed_fraction = 0.0;
    handle.try_spawn_ball_with_meta(
        tgt_ball,
        tgt_cs,
        SlimItemMeta::default(),
    );

    // Drain initial spawn events so initial_tick is clean.
    let _ = handle.step_manual(1.0).await.unwrap();
    let initial_tick = handle.query_current_tick().await.unwrap();

    // Activate a guided missile launcher that fires at t=+1s (impacts by t=+3s) and queues a
    // second missile launch on the final fast-forward step (t=+4s) so both deferred RemoveBalls
    // for missile #1 and pending launch/deploy FX for missile #2 are exercised across rollback.
    handle
        .add_module_cycle(ActiveModuleCycle {
            ship_id,
            owner_char_id: Some(char_id),
            module_id: launcher_id,
            module_type_id: 2_410,
            target_id: Some(target_id),
            duration_s: 3.0,
            elapsed_s: 2.0,
            repeat: 1,
            linked_turrets: vec![launcher_id],
            weapon_is_guided_missile: true,
            ammo_type_id: Some(ammo_type_id),
            missile_charge_type_id: Some(ammo_type_id),
            missile_max_velocity_ms: 20_000.0,
            missile_flight_time_s: 5.0,
            missile_ball_radius: 5.0,
            crystal_volatility_chance: -1.0,
            damage_vector: DamageVector {
                em: 0.0,
                thermal: 0.0,
                kinetic: 75.0,
                explosive: 0.0,
            },
            effect_name: "missileLaunching".to_string(),
            max_effective_range_m: Some(50_000.0),
            ..ActiveModuleCycle::default()
        })
        .await
        .unwrap();

    handle.fast_forward_clock(ship_id, 4).await.unwrap();
    assert_eq!(handle.query_current_tick().await.unwrap(), initial_tick);

    let hp_after_ff = handle.get_combat_state(target_id).await.unwrap().unwrap().structure_hp;
    assert!(
        (hp_after_ff - 425.0).abs() < 1e-6,
        "first guided missile must impact during fast_forward_clock (expected 425.0 HP, got {hp_after_ff})"
    );
    let (queued_ticks, scheduled_ticks) = handle
        .test_with_ballpark_and_state_mut_async(move |bp, st| {
            let qt: Vec<u64> = st.pending_missile_launches.iter().map(|l| l.queued_tick).collect();
            let sched: Vec<u64> = bp
                .scheduled_observer_events
                .iter()
                .filter(|(_, obs, _)| *obs == observer_id)
                .map(|(t, _, _)| *t)
                .collect();
            (qt, sched)
        })
        .await;
    assert_eq!(
        queued_ticks,
        vec![initial_tick],
        "pending missile launch queued on last fast-forward step must rebase to initial_tick"
    );
    assert_eq!(
        scheduled_ticks,
        vec![initial_tick + 1],
        "deferred RemoveBalls for missile #1 must rebase to initial_tick + 1"
    );

    // Very next 1 Hz tick (initial_tick + 1) must deliver RemoveBalls for missile #1 and launch missile #2.
    let bcast_1 = handle.step_manual(1.0).await.unwrap();
    assert_eq!(bcast_1.tick, initial_tick + 1);
    let obs_1 = bcast_1.observer_events.get(&observer_id).cloned().unwrap_or_default();
    assert!(
        obs_1.iter().any(|e| matches!(e, DestinyEvent::RemoveBalls { .. })),
        "dead missile #1 RemoveBalls must flush on initial_tick + 1 instead of stalling 4 ticks: {obs_1:?}"
    );
    assert!(
        obs_1.iter().any(|e| matches!(e, DestinyEvent::AddBalls2 { .. })),
        "missile #2 must launch on initial_tick + 1: {obs_1:?}"
    );

    // Next 1 Hz tick (initial_tick + 2) must emit MissileDeployment FX and impact missile #2.
    let bcast_2 = handle.step_manual(1.0).await.unwrap();
    assert_eq!(bcast_2.tick, initial_tick + 2);
    let obs_2 = bcast_2.observer_events.get(&observer_id).cloned().unwrap_or_default();
    assert!(
        obs_2.iter().any(|e| matches!(
            e,
            DestinyEvent::OnSpecialFX { guid, is_active: true, .. } if guid == "effects.MissileDeployment"
        )),
        "missile #2 deploy FX must emit on initial_tick + 2: {obs_2:?}"
    );
    let hp_after_second = handle.get_combat_state(target_id).await.unwrap().unwrap().structure_hp;
    assert!(
        (hp_after_second - 350.0).abs() < 1e-6,
        "missile #2 must impact on initial_tick + 2 instead of stalling until elevated spawn_tick (got {hp_after_second})"
    );
}

#[tokio::test]
async fn fast_forward_clock_preserves_zarzakh_hazard_exposure_across_rollback() {
    use crate::system_actor::types::ActiveModuleCycle;
    use eve_destiny::SlimItemMeta;
    use eve_sde::classification::ZARZAKH_SYSTEM_ID;

    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let db = Arc::new(WorldRepository::with_demo_seed());
    let reg = SystemRegistry::with_sde_and_db(Arc::clone(&sde), Arc::clone(&db));
    let handle = reg.get_or_spawn(ZARZAKH_SYSTEM_ID);

    let ship_id = 10_050i64;
    let char_id = 90_000_001i64;
    handle.try_spawn_ball_with_meta(
        make_ship_ball(ship_id, DVec3::new(500_000_000.0, 0.0, 0.0), MovementMode::Stop),
        CombatState {
            structure_hp: 1_000.0,
            max_structure_hp: 1_000.0,
            ..CombatState::default()
        },
        SlimItemMeta {
            char_id: Some(char_id),
            category_id: 6,
            group_id: 25,
            ..Default::default()
        },
    );
    let _ = handle.step_manual(1.0).await.unwrap();
    let initial_tick = handle.query_current_tick().await.unwrap();

    // Keep an active cycle running so Zarzakh hazard ticks advance across fast_forward_clock.
    handle
        .add_module_cycle(ActiveModuleCycle {
            ship_id,
            owner_char_id: Some(char_id),
            module_id: 55_001,
            duration_s: 30.0,
            repeat: 1,
            ..ActiveModuleCycle::default()
        })
        .await
        .unwrap();

    // Default Zarzakh safety_duration=10s, damage_tick_period=2s -> ticks at +12s -> 14s covers >=1 damage tick.
    handle.fast_forward_clock(ship_id, 13).await.unwrap();
    assert_eq!(handle.query_current_tick().await.unwrap(), initial_tick);

    let (zz_after_ff, hull_after_ff) = handle
        .test_with_ballpark_and_state_mut_async(move |bp, _| {
            (
                bp.zarzakh_tracking.get(&ship_id).copied(),
                bp.combat_states[&ship_id].structure_hp,
            )
        })
        .await;
    let zz_after_ff = zz_after_ff.expect("Zarzakh tracking entry present after fast_forward_clock");
    assert!(
        zz_after_ff.ticks_applied >= 1 && zz_after_ff.ui_state == 2 && hull_after_ff < 1_000.0,
        "Zarzakh exposure must ramp into active damage during fast_forward_clock: {zz_after_ff:?}, hull={hull_after_ff}"
    );
    assert_eq!(zz_after_ff.last_seen_tick, initial_tick);

    // Next normal 1 Hz tick must NOT reset ticks_applied or ui_state back to 0.
    let _ = handle.step_manual(1.0).await.unwrap();
    let _ = handle.step_manual(1.0).await.unwrap();
    let (zz_after_normal, hull_after_normal) = handle
        .test_with_ballpark_and_state_mut_async(move |bp, _| {
            (
                bp.zarzakh_tracking.get(&ship_id).copied(),
                bp.combat_states[&ship_id].structure_hp,
            )
        })
        .await;
    let zz_after_normal = zz_after_normal.expect("Zarzakh tracking preserved after normal ticks");
    assert!(
        zz_after_normal.ticks_applied > zz_after_ff.ticks_applied
            && zz_after_normal.ui_state == 2
            && hull_after_normal < hull_after_ff,
        "subsequent 1 Hz ticks must continue Zarzakh exposure rather than resetting it: before={zz_after_ff:?}, after={zz_after_normal:?}, hull_before={hull_after_ff}, hull_after={hull_after_normal}"
    );
}

#[tokio::test]
async fn fast_forward_clock_accumulates_overheat_burnout_within_single_call() {
    use crate::system_actor::tactical_ballpark_helpers::RACK_HEAT_ATTR_IDS;
    use crate::system_actor::types::ActiveModuleCycle;
    use eve_destiny::{DamageVector, SlimItemMeta};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let sys_id = 30_000_142u32;
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let db = Arc::new(WorldRepository::with_demo_seed());
    let rng = Arc::new(crate::rng::MechanicRng::seeded(
        crate::rng::TEST_MODE_DEFAULT_SEED,
    ));
    let reg = SystemRegistry::with_sde_and_db(Arc::clone(&sde), Arc::clone(&db))
        .with_mechanic_rng(rng);
    let deact_count = Arc::new(AtomicUsize::new(0));
    let deact_count_c = Arc::clone(&deact_count);
    reg.set_module_deactivation_hook(Arc::new(move |_, _, _| {
        deact_count_c.fetch_add(1, Ordering::SeqCst);
    }));
    let handle = reg.get_or_spawn(sys_id);

    let char_id = 90_000_001i64;
    let ship_id = 10_101i64;
    let mod_id = 51_001i64;
    let target_id = 20_101i64;
    db.with_mut_snapshot(|snap| {
        let mut ship_rec = InventoryItemRecord {
            item_id: ship_id,
            type_id: 587,
            owner_id: char_id,
            location_id: i64::from(sys_id),
            flag: InventoryFlag::None,
            quantity: 1,
            singleton: true,
            version: 1,
            ..Default::default()
        };
        ship_rec.dynamic_attributes.insert(14, 1.0);
        ship_rec.dynamic_attributes.insert(13, 0.0);
        ship_rec.dynamic_attributes.insert(12, 0.0);
        ship_rec.dynamic_attributes.insert(1137, 0.0);
        ship_rec.dynamic_attributes.insert(1179, 0.0);
        ship_rec.dynamic_attributes.insert(RACK_HEAT_ATTR_IDS[0], 1.0);
        snap.items.insert(ship_id, ship_rec);
        snap.transient_item_attributes
            .entry(ship_id)
            .or_default()
            .insert(RACK_HEAT_ATTR_IDS[0], 1.0);
        let mut mod_rec = InventoryItemRecord {
            item_id: mod_id,
            type_id: 484,
            owner_id: char_id,
            location_id: ship_id,
            flag: InventoryFlag::HiSlot0,
            quantity: 1,
            singleton: true,
            version: 1,
            ..Default::default()
        };
        mod_rec.dynamic_attributes.insert(eve_sde::attr_ids::HP_STRUCT, 40.0);
        snap.items.insert(mod_id, mod_rec);
        snap.module_online_states.insert(mod_id, true);
        snap.module_active_states.insert(mod_id);
    });

    handle.try_spawn_ball_with_meta(
        make_ship_ball(ship_id, DVec3::ZERO, MovementMode::Stop),
        CombatState::default(),
        SlimItemMeta {
            char_id: Some(char_id),
            ..Default::default()
        },
    );
    let mut tgt_cs = CombatState::default();
    tgt_cs.shield_hp = 0.0;
    tgt_cs.max_shield_hp = 100.0;
    tgt_cs.shield_recharge_time_ms = 0.0;
    tgt_cs.armor_hp = 0.0;
    tgt_cs.max_armor_hp = 100.0;
    tgt_cs.structure_hp = 500.0;
    tgt_cs.max_structure_hp = 500.0;
    tgt_cs.structure_resonance = [1.0; 4];
    handle.try_spawn_ball_with_meta(
        make_ship_ball(target_id, DVec3::new(1_000.0, 0.0, 0.0), MovementMode::Stop),
        tgt_cs,
        SlimItemMeta::default(),
    );

    // Each 2s cycle deals 15.0 heat damage with 100% hit chance (single high-slot at 1.0 rack heat),
    // so 3 cycles (6s) accumulate 45.0 -> 40.0 burnout within one fast_forward_clock(10) call.
    handle
        .add_module_cycle(ActiveModuleCycle {
            ship_id,
            owner_char_id: Some(char_id),
            module_id: mod_id,
            module_type_id: 484,
            target_id: Some(target_id),
            duration_s: 2.0,
            repeat: 1,
            rack_idx: 0,
            is_overloaded: true,
            heat_damage_per_cycle: 15.0,
            damage_vector: DamageVector {
                em: 0.0,
                thermal: 0.0,
                kinetic: 25.0,
                explosive: 0.0,
            },
            effect_name: "projectileFired".to_string(),
            max_effective_range_m: Some(25_000.0),
            ..ActiveModuleCycle::default()
        })
        .await
        .unwrap();

    handle.fast_forward_clock(ship_id, 10).await.unwrap();

    assert!(
        !handle.has_module_cycle(ship_id, mod_id).await,
        "overloaded module must burn out and deactivate within a single fast_forward_clock call"
    );
    assert_eq!(deact_count.load(Ordering::SeqCst), 1);
    let mod_dmg = db.with_snapshot(|s| {
        s.items[&mod_id]
            .dynamic_attributes
            .get(&eve_sde::attr_ids::DAMAGE)
            .copied()
    });
    assert!(
        mod_dmg.is_some_and(|d| (d - 40.0).abs() < 1e-6),
        "module heat damage must accumulate to max_hp (40.0), got {mod_dmg:?}"
    );
    // 3 cycles * 25 kinetic = 75 damage before burnout (must not fire cycles 4 & 5 past burnout).
    let tgt_hull = handle.get_combat_state(target_id).await.unwrap().unwrap().structure_hp;
    assert!(
        (tgt_hull - 425.0).abs() < 1e-6,
        "burned-out weapon must stop firing after 3 cycles (expected 425.0 hull, got {tgt_hull})"
    );
}

#[tokio::test]
async fn fast_forward_clock_completes_guided_missile_auto_reload_and_fires_next_volley() {
    use crate::system_actor::types::ActiveModuleCycle;
    use eve_destiny::{DamageVector, SlimItemMeta};

    let sys_id = 30_000_142u32;
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let ammo_type_id = sde
        .types
        .values()
        .find(|t| t.category_id == 8 && t.group_id == 384)
        .expect("light missile ammo in canonical SDE")
        .type_id;
    let db = Arc::new(WorldRepository::with_demo_seed());
    let reg = SystemRegistry::with_sde_and_db(Arc::clone(&sde), Arc::clone(&db));
    let handle = reg.get_or_spawn(sys_id);

    let char_id = 90_000_001i64;
    let ship_id = 10_201i64;
    let launcher_id = 52_001i64;
    let cargo_ammo_id = 52_002i64;
    let target_id = 20_201i64;
    db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            launcher_id,
            InventoryItemRecord {
                item_id: launcher_id,
                type_id: 2_410,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            cargo_ammo_id,
            InventoryItemRecord {
                item_id: cargo_ammo_id,
                type_id: ammo_type_id,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 4,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    handle.try_spawn_ball_with_meta(
        make_ship_ball(ship_id, DVec3::ZERO, MovementMode::Stop),
        CombatState::default(),
        SlimItemMeta {
            char_id: Some(char_id),
            ..Default::default()
        },
    );
    let mut tgt_cs = CombatState::default();
    tgt_cs.shield_hp = 0.0;
    tgt_cs.max_shield_hp = 100.0;
    tgt_cs.shield_recharge_time_ms = 0.0;
    tgt_cs.armor_hp = 0.0;
    tgt_cs.max_armor_hp = 100.0;
    tgt_cs.structure_hp = 500.0;
    tgt_cs.max_structure_hp = 500.0;
    tgt_cs.structure_resonance = [1.0; 4];
    tgt_cs.signature_radius = 100.0;
    let mut tgt_ball = make_ship_ball(target_id, DVec3::new(3_000.0, 0.0, 0.0), MovementMode::Stop);
    tgt_ball.max_velocity = 0.0;
    tgt_ball.speed_fraction = 0.0;
    handle.try_spawn_ball_with_meta(
        tgt_ball,
        tgt_cs,
        SlimItemMeta::default(),
    );

    // Pre-consumed slot is empty -> completes current cycle at +1s, reloads 2 rounds from cargo
    // over 2s (finishing at +3s), fires volley #1 at +3s (spawns +4s, impacts +5s), and consumes
    // the 2nd reloaded round at +5s (spawns +6s) all inside one fast_forward_clock(6) call.
    handle
        .add_module_cycle(ActiveModuleCycle {
            ship_id,
            owner_char_id: Some(char_id),
            module_id: launcher_id,
            module_type_id: 2_410,
            target_id: Some(target_id),
            duration_s: 2.0,
            elapsed_s: 1.0,
            repeat: 1,
            linked_turrets: vec![launcher_id],
            weapon_is_guided_missile: true,
            ammo_type_id: Some(ammo_type_id),
            missile_charge_type_id: Some(ammo_type_id),
            missile_charge_capacity: 2,
            missile_reload_ms: 2_000.0,
            missile_max_velocity_ms: 20_000.0,
            missile_flight_time_s: 5.0,
            missile_ball_radius: 5.0,
            crystal_volatility_chance: -1.0,
            damage_vector: DamageVector {
                em: 0.0,
                thermal: 0.0,
                kinetic: 100.0,
                explosive: 0.0,
            },
            effect_name: "missileLaunching".to_string(),
            max_effective_range_m: Some(50_000.0),
            ..ActiveModuleCycle::default()
        })
        .await
        .unwrap();

    handle.fast_forward_clock(ship_id, 6).await.unwrap();

    let no_charges_actions: Vec<_> = handle
        .take_pending_cycle_actions()
        .into_iter()
        .filter(|a| matches!(a, crate::system_actor::PendingCycleAction::NoChargesDeactivated { .. }))
        .collect();
    assert!(
        no_charges_actions.is_empty(),
        "auto-reloaded guided launcher must not emit spurious NoChargesDeactivated: {no_charges_actions:?}"
    );
    assert!(
        handle.has_module_cycle(ship_id, launcher_id).await,
        "guided missile launcher must stay active after auto-reload inside fast_forward_clock"
    );
    let tgt_hull = handle.get_combat_state(target_id).await.unwrap().unwrap().structure_hp;
    assert!(
        (tgt_hull - 400.0).abs() < 1e-6,
        "post-reload guided missile volley #1 must launch and impact within fast_forward_clock(6) (hull={tgt_hull})"
    );
    let (cargo_rem, slot_rem) = db.with_snapshot(|snap| {
        let cargo = snap.items.get(&cargo_ammo_id).map(|i| i.quantity).unwrap_or(0);
        let slot: i32 = snap
            .items
            .values()
            .filter(|i| {
                i.location_id == ship_id && i.flag == InventoryFlag::HiSlot0 && i.item_id != launcher_id
            })
            .map(|i| i.quantity)
            .sum();
        (cargo, slot)
    });
    assert_eq!(cargo_rem, 2, "only 2 rounds should have been pulled from cargo on reload #1");
    assert_eq!(slot_rem, 0, "both reloaded rounds consumed across volleys #1 and #2");

    // Second fast_forward_clock(4) finishes volley #2 impact, runs reload #2, and fires volley #3.
    handle.fast_forward_clock(ship_id, 4).await.unwrap();
    let tgt_hull_2 = handle.get_combat_state(target_id).await.unwrap().unwrap().structure_hp;
    assert!(
        (tgt_hull_2 - 300.0).abs() < 1e-6,
        "volley #2 must impact during follow-up fast_forward_clock(4) (hull={tgt_hull_2})"
    );
    let (cargo_rem_2, slot_rem_2) = db.with_snapshot(|snap| {
        let cargo = snap.items.get(&cargo_ammo_id).map(|i| i.quantity).unwrap_or(0);
        let slot: i32 = snap
            .items
            .values()
            .filter(|i| {
                i.location_id == ship_id && i.flag == InventoryFlag::HiSlot0 && i.item_id != launcher_id
            })
            .map(|i| i.quantity)
            .sum();
        (cargo, slot)
    });
    assert_eq!(cargo_rem_2, 0, "reload #2 should pull the remaining 2 rounds from cargo");
    assert_eq!(slot_rem_2, 1, "reload #2 loaded 2 rounds and consumed 1 for volley #3");
}

#[tokio::test]
async fn fast_forward_clock_halts_nanite_repair_on_paste_exhaustion() {
    use crate::system_actor::types::ActiveNaniteRepair;

    let sys_id = 30_000_142u32;
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let db = Arc::new(WorldRepository::with_demo_seed());
    let reg = SystemRegistry::with_sde_and_db(Arc::clone(&sde), Arc::clone(&db));
    let handle = reg.get_or_spawn(sys_id);

    let char_id = 90_000_001i64;
    let ship_id = 10_301i64;
    let mod_id = 53_001i64;
    let paste_id = 53_002i64;
    db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        let mut mod_rec = InventoryItemRecord {
            item_id: mod_id,
            type_id: 2_048,
            owner_id: char_id,
            location_id: ship_id,
            flag: InventoryFlag::LoSlot0,
            quantity: 1,
            singleton: true,
            version: 1,
            ..Default::default()
        };
        mod_rec.dynamic_attributes.insert(eve_sde::attr_ids::DAMAGE, 100.0);
        snap.items.insert(mod_id, mod_rec);
        snap.items.insert(
            paste_id,
            InventoryItemRecord {
                item_id: paste_id,
                type_id: 28_668,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 3,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    handle
        .spawn_ball(make_ship_ball(ship_id, DVec3::ZERO, MovementMode::Stop))
        .await
        .unwrap();
    handle
        .start_nanite_repair(ActiveNaniteRepair {
            ship_id,
            char_id,
            module_id: mod_id,
            initial_damage_hp: 100.0,
            duration_s: 10.0,
            elapsed_s: 0.0,
            paste_total_needed: 10,
            paste_consumed_so_far: 0,
        })
        .await
        .unwrap();

    handle.fast_forward_clock(ship_id, 10).await.unwrap();

    assert!(
        handle.view().active_nanite_repairs.is_empty(),
        "nanite repair must halt cleanly when paste runs out mid-fast-forward"
    );
    let (paste_rem, mod_dmg) = db.with_snapshot(|snap| {
        let paste: i32 = snap
            .items
            .values()
            .filter(|i| {
                i.location_id == ship_id && i.flag == InventoryFlag::Cargo && i.type_id == 28_668
            })
            .map(|i| i.quantity)
            .sum();
        let dmg = snap
            .items
            .get(&mod_id)
            .and_then(|i| i.dynamic_attributes.get(&eve_sde::attr_ids::DAMAGE).copied());
        (paste, dmg)
    });
    assert_eq!(paste_rem, 0);
    assert!(
        mod_dmg.is_some_and(|d| (d - 70.0).abs() < 1e-6),
        "nanite repair with 3/10 paste must halt at 70.0 remaining damage instead of repairing to 0.0: {mod_dmg:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fast_forward_clock_isolates_destroyed_balls_and_stepped_dt_from_concurrent_step_manual() {
    use crate::system_actor::types::ActiveModuleCycle;
    use eve_destiny::{DamageVector, SlimItemMeta};
    use std::sync::{mpsc, Mutex};

    let sys_id = 30_000_142u32;
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let db = Arc::new(WorldRepository::with_demo_seed());
    let reg = SystemRegistry::with_sde_and_db(Arc::clone(&sde), Arc::clone(&db));

    let death_calls: Arc<Mutex<Vec<(u32, i64, Option<i64>)>>> = Arc::new(Mutex::new(Vec::new()));
    let death_calls_c = Arc::clone(&death_calls);
    reg.set_npc_death_hook(Arc::new(move |sid, bid, killer| {
        let calls = Arc::clone(&death_calls_c);
        Box::pin(async move {
            calls.lock().unwrap().push((sid, bid, killer));
        })
    }));

    let step_hook_calls: Arc<Mutex<Vec<(u32, f64, Vec<(i64, Option<i64>)>)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let step_hook_c = Arc::clone(&step_hook_calls);
    reg.set_system_step_hook(Arc::new(move |sid, dt, destroyed| {
        let calls = Arc::clone(&step_hook_c);
        Box::pin(async move {
            calls.lock().unwrap().push((sid, dt, destroyed));
        })
    }));

    let handle = reg.get_or_spawn(sys_id);
    let char_id = 90_000_001i64;
    let ship_id = 10_401i64;
    let npc_id = 20_401i64;
    let idle_ship_id = 10_402i64;

    handle.try_spawn_ball_with_meta(
        make_ship_ball(ship_id, DVec3::ZERO, MovementMode::Stop),
        CombatState::default(),
        SlimItemMeta {
            char_id: Some(char_id),
            ..Default::default()
        },
    );
    handle.try_spawn_ball_with_meta(
        make_ship_ball(idle_ship_id, DVec3::new(1_000.0, 0.0, 0.0), MovementMode::Stop),
        CombatState::default(),
        SlimItemMeta::default(),
    );
    let mut npc_cs = CombatState::default();
    npc_cs.shield_hp = 0.0;
    npc_cs.max_shield_hp = 100.0;
    npc_cs.shield_recharge_time_ms = 0.0;
    npc_cs.armor_hp = 0.0;
    npc_cs.max_armor_hp = 100.0;
    npc_cs.structure_hp = 50.0;
    npc_cs.max_structure_hp = 50.0;
    npc_cs.structure_resonance = [1.0; 4];
    handle.try_spawn_ball_with_meta(
        make_ship_ball(npc_id, DVec3::new(1_500.0, 0.0, 0.0), MovementMode::Stop),
        npc_cs,
        SlimItemMeta::default(),
    );
    handle
        .add_module_cycle(ActiveModuleCycle {
            ship_id,
            owner_char_id: Some(char_id),
            module_id: 54_001,
            target_id: Some(npc_id),
            duration_s: 2.0,
            repeat: 1,
            damage_vector: DamageVector {
                em: 0.0,
                thermal: 0.0,
                kinetic: 80.0,
                explosive: 0.0,
            },
            effect_name: "projectileFired".to_string(),
            max_effective_range_m: Some(25_000.0),
            ..ActiveModuleCycle::default()
        })
        .await
        .unwrap();

    // Hold DB writer so FastForwardClock's post-unlock work waits on the barrier while a
    // concurrent StepManual arrives directly behind it in the actor mailbox.
    let (held_tx, held_rx) = mpsc::channel();
    let (rel_tx, rel_rx) = mpsc::channel();
    let db_hold = Arc::clone(&db);
    let writer_h = std::thread::spawn(move || {
        db_hold.with_mut_snapshot(|_| {
            held_tx.send(()).unwrap();
            let _ = rel_rx.recv();
        });
    });
    held_rx.recv().unwrap();

    let ff_h = tokio::spawn({
        let s = handle.clone();
        async move { s.fast_forward_clock(ship_id, 4).await }
    });
    // Wait until FastForwardClock destroyed the NPC inside the actor, then fire concurrent StepManual.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while handle.get_ball_snapshot(npc_id).await.unwrap().is_some() {
        assert!(tokio::time::Instant::now() < deadline, "npc destroyed by FastForwardClock");
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    assert!(!ff_h.is_finished());
    let step_h = tokio::spawn({
        let s = handle.clone();
        async move { s.step_with_output(1.0).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let _ = rel_tx.send(());
    writer_h.join().unwrap();

    ff_h.await.unwrap().unwrap();
    let step_out = step_h.await.unwrap().unwrap();
    assert!(
        step_out.destroyed_balls.is_empty(),
        "concurrent StepManual must not steal FastForwardClock's destroyed balls: {:?}",
        step_out.destroyed_balls
    );
    assert_eq!(
        *death_calls.lock().unwrap(),
        vec![(sys_id, npc_id, Some(char_id))],
        "FastForwardClock must own and commit npc_death_hook for its destroyed NPC"
    );

    // Part B: idle O(1) fast_forward_clock concurrent with StepManual must report stepped_dt == 0
    // and must NOT trigger a duplicate system_step_hook with StepManual's dt.
    step_hook_calls.lock().unwrap().clear();
    let (held_tx2, held_rx2) = mpsc::channel();
    let (rel_tx2, rel_rx2) = mpsc::channel();
    let db_hold2 = Arc::clone(&db);
    let writer_h2 = std::thread::spawn(move || {
        db_hold2.with_mut_snapshot(|_| {
            held_tx2.send(()).unwrap();
            let _ = rel_rx2.recv();
        });
    });
    held_rx2.recv().unwrap();

    let idle_ff = tokio::spawn({
        let s = handle.clone();
        async move { s.fast_forward_clock(idle_ship_id, 5).await }
    });
    let concurrent_step = tokio::spawn({
        let s = handle.clone();
        async move { s.step_with_output(1.0).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let _ = rel_tx2.send(());
    writer_h2.join().unwrap();

    idle_ff.await.unwrap().unwrap();
    let _ = concurrent_step.await.unwrap().unwrap();
    let hooks = step_hook_calls.lock().unwrap().clone();
    assert_eq!(
        hooks.len(),
        1,
        "idle O(1) fast_forward_clock concurrent with StepManual(1.0) must not emit a duplicate system_step_hook: {hooks:?}"
    );
}





