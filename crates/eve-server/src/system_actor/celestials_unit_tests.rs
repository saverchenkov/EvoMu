//! Unit and mutation-killing tests for `system_actor::celestials`.

use super::*;
use crate::router::ServerContext;
use crate::system_actor::{ActiveModuleCycle, ActiveNaniteRepair, AsteroidState, SpecialModuleKind};
use eve_db::{InventoryFlag, InventoryItemRecord, WorldRepository};
use eve_destiny::{Ball, CombatState, DamageVector, DestinyEvent, MovementMode, SlimItemMeta, TargetLock};
use eve_sde::SdeRegistry;
use glam::DVec3;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

fn test_ctx() -> ServerContext {
    if let Some(sde) = SHARED_SDE.get() {
        ServerContext::with_sde_and_repository(
            Arc::clone(sde),
            Arc::new(WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED)
    } else {
        let ctx = ServerContext::new();
        let _ = SHARED_SDE.set(Arc::clone(&ctx.sde));
        ctx
    }
}

fn make_combat_state(shield: f64, armor: f64, hull: f64, cap: f64) -> CombatState {
    CombatState {
        shield_hp: shield,
        max_shield_hp: shield,
        armor_hp: armor,
        max_armor_hp: armor,
        structure_hp: hull,
        max_structure_hp: hull,
        capacitor: cap,
        max_capacitor: cap,
        ..CombatState::default()
    }
}

fn make_ball(id: i64, type_id: u32, pos: DVec3) -> Ball {
    Ball {
        id,
        type_id,
        position: pos,
        velocity: DVec3::new(10.0, 0.0, 0.0),
        max_velocity: 300.0,
        inertia: 2.0,
        mass: 1_000_000.0,
        radius: 40.0,
        speed_fraction: 1.0,
        mode: MovementMode::GotoDirection {
            direction: DVec3::X,
        },
    }
}

fn make_item(
    item_id: i64,
    type_id: u32,
    owner_id: i64,
    location_id: i64,
    flag: InventoryFlag,
    quantity: i32,
) -> InventoryItemRecord {
    InventoryItemRecord {
        item_id,
        type_id,
        owner_id,
        location_id,
        flag,
        quantity,
        singleton: quantity == 1 && flag != InventoryFlag::Cargo,
        version: 1,
        dynamic_attributes: HashMap::new(),
        source_mutaplasmid_id: None,
        insured_payout_isk: 0.0,
        is_blueprint_copy: false,
        blueprint_runs_remaining: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tidi_factor_load_asteroids_and_sync_ball_helpers_cover_boundaries() {
    let ctx = test_ctx();
    let sys = ctx.systems.get_or_spawn(30_000_142);

    // TiDi factor clamping and non-finite fallback
    assert!((sys.tidi_factor() - 1.0).abs() < 1e-9);
    let prev = sys.set_tidi_factor_raw(0.25);
    assert!((prev - 1.0).abs() < 1e-9);
    assert!((sys.tidi_factor() - 0.25).abs() < 1e-9);

    let prev2 = sys.set_tidi_factor_raw(0.01); // clamps to 0.10
    assert!((prev2 - 0.25).abs() < 1e-9);
    assert!((sys.tidi_factor() - 0.10).abs() < 1e-9);

    let _ = sys.set_tidi_factor_raw(f64::NAN); // non-finite -> 1.0
    assert!((sys.tidi_factor() - 1.0).abs() < 1e-9);

    // Spawn ball with meta & combat, stop ball, set position, update combat state
    let ship_id = 701_001_i64;
    let pos1 = DVec3::new(100_000.0, 200_000.0, 300_000.0);
    sys.try_spawn_ball_with_meta(
        make_ball(ship_id, 606, pos1),
        make_combat_state(500.0, 500.0, 500.0, 250.0),
        SlimItemMeta {
            group_id: 25,
            category_id: 6,
            owner_id: 90_000_001,
            char_id: Some(90_000_001),
            ..Default::default()
        },
    );
    assert_eq!(sys.get_ball_position_sync(ship_id), Some(pos1));
    assert!(!sys.is_ball_scrambled_sync(ship_id));

    let pos2 = DVec3::new(150_000.0, 200_000.0, 300_000.0);
    sys.try_set_ball_position(ship_id, pos2);
    assert_eq!(sys.get_ball_position_sync(ship_id), Some(pos2));

    sys.try_stop_ball(ship_id);
    sys.test_with_ballpark_async(move |bp| {
        let b = bp.balls.get(&ship_id).unwrap();
        assert_eq!(b.speed_fraction, 0.0);
        assert_eq!(b.velocity, DVec3::ZERO);
        assert!(matches!(b.mode, MovementMode::Stop));
    })
    .await;

    assert!(sys.try_update_combat_state(ship_id, |cs| cs.warp_scramble_strength = 2));
    assert!(!sys.try_update_combat_state(999_999_999, |_cs| {}));

    // Mobile warp disruptor bubble scrambles ship in range
    let bubble_id = 701_050_i64;
    sys.try_add_mobile_warp_disruptor(bubble_id, pos2, 20_000.0);
    assert!(sys.is_ball_scrambled_sync(ship_id));
    sys.try_remove_warp_bubble(bubble_id);

    // Asteroid spawning and belt-depletion respawn_at_tick scheduling
    let belt_id = 40_009_077_i64;
    let ast1 = 702_001_i64;
    let ast2 = 702_002_i64;
    for aid in [ast1, ast2] {
        sys.try_spawn_asteroid(
            AsteroidState {
                asteroid_id: aid,
                belt_id,
                type_id: 1230,
                initial_units: 1_000,
                remaining_units: 1_000,
                unit_volume: 0.1,
                depleted: false,
                respawn_at_tick: None,
            },
            make_ball(aid, 1230, pos2 + DVec3::new(1_000.0, 0.0, 0.0)),
        );
    }
    sys.sync_asteroid_quantity(ast1, 0, 55_555);
    sys.test_with_actor_state_async(move |st| {
        assert!(st.asteroids[&ast1].depleted);
        assert_eq!(st.asteroids[&ast1].respawn_at_tick, None); // ast2 still has ore!
    })
    .await;
    sys.sync_asteroid_quantity(ast2, 0, 55_555);
    sys.test_with_actor_state_async(move |st| {
        assert_eq!(st.asteroids[&ast1].respawn_at_tick, Some(55_555));
        assert_eq!(st.asteroids[&ast2].respawn_at_tick, Some(55_555));
    })
    .await;
    assert!(sys.respawn_depleted_belts_on_downtime() >= 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn module_cycle_queries_nanite_repairs_and_try_remove_ball_cleanup_work() {
    let ctx = test_ctx();
    let sys = ctx.systems.get_or_spawn(30_000_142);
    let char_id = 90_000_001_i64;
    let ship_id = 703_001_i64;
    let mod_adc = 703_101_i64;
    let mod_rah = 703_102_i64;
    let mod_mjd = 703_103_i64;
    let mod_ind = 703_104_i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            make_item(ship_id, 606, char_id, 30_000_142, InventoryFlag::None, 1),
        );
        for mid in [mod_adc, mod_rah, mod_mjd, mod_ind] {
            let mut it = make_item(mid, 2048, char_id, ship_id, InventoryFlag::LoSlot0, 1);
            it.dynamic_attributes.insert(eve_sde::attr_ids::DAMAGE, 40.0);
            snap.items.insert(mid, it);
            snap.module_active_states.insert(mid);
            snap.module_active_charges.insert(mid, 240);
        }
        snap.transient_item_attributes
            .entry(ship_id)
            .or_default()
            .insert(267, 0.5);
        snap.transient_item_attributes
            .entry(mod_rah)
            .or_default()
            .insert(84, 1.5);
        snap.transient_item_attributes
            .entry(mod_rah)
            .or_default()
            .insert(268, 0.3);
    });

    sys.try_spawn_ball_with_combat(
        make_ball(ship_id, 606, DVec3::new(200_000.0, 0.0, 0.0)),
        make_combat_state(500.0, 500.0, 500.0, 250.0),
    );

    sys.test_with_actor_state_mut_async(move |st| {
        let c_adc = ActiveModuleCycle {
            ship_id,
            module_id: mod_adc,
            module_type_id: 2048,
            duration_s: 10.0,
            repeat: 0,
            is_adc: true,
            is_overloaded: true,
            ..Default::default()
        };
        st.active_module_cycles.push(c_adc);

        let c_rah = ActiveModuleCycle {
            ship_id,
            module_id: mod_rah,
            module_type_id: 2048,
            duration_s: 10.0,
            repeat: 1,
            is_rah: true,
            mutadaptive_spool_step: 0.05,
            ..Default::default()
        };
        st.active_module_cycles.push(c_rah);

        let c_mjd = ActiveModuleCycle {
            ship_id,
            module_id: mod_mjd,
            module_type_id: 4383,
            duration_s: 10.0,
            repeat: 0,
            mjd_jump_distance_m: Some(100_000.0),
            ..Default::default()
        };
        st.active_module_cycles.push(c_mjd);

        let c_ind = ActiveModuleCycle {
            ship_id,
            module_id: mod_ind,
            module_type_id: 28583,
            duration_s: 60.0,
            repeat: 1,
            special_module_kind: SpecialModuleKind::IndustrialCore,
            ..Default::default()
        };
        st.active_module_cycles.push(c_ind);

        st.active_nanite_repairs.push(ActiveNaniteRepair {
            ship_id,
            char_id,
            module_id: mod_adc,
            initial_damage_hp: 40.0,
            duration_s: 20.0,
            elapsed_s: 10.0, // 50% done -> 20 dmg remaining, 2 paste used, 2 refunded
            paste_total_needed: 4,
            paste_consumed_so_far: 4,
        });
    })
    .await;

    assert!(sys.has_active_module_cycle_sync(ship_id, mod_adc));
    assert!(sys.has_active_mjd_or_mjfg_spool_sync(ship_id));
    assert!(sys.is_module_mjd_or_mjfg_spooling_sync(ship_id, mod_mjd));
    assert!(sys.has_active_overloaded_cycle_sync(ship_id));
    assert!(sys.has_active_industrial_core_sync(ship_id));
    assert!(sys.has_active_nanite_repair_sync(ship_id, mod_adc));
    assert!(sys.has_any_active_nanite_repair_sync(ship_id));
    assert!(sys.is_module_being_nanite_repaired_sync(ship_id, mod_adc));
    assert!(sys.active_entity_and_cycle_load() >= 10);

    // Cancel nanite repairs via try_remove_ball and verify DB state cleanup
    sys.try_remove_ball(ship_id);
    assert!(!sys.has_any_active_nanite_repair_sync(ship_id));
    assert!(!sys.has_active_module_cycle_sync(ship_id, mod_adc));

    ctx.db.with_snapshot(|snap| {
        assert!(!snap.module_active_states.contains(&mod_adc));
        assert!(!snap.module_active_charges.contains_key(&mod_adc));
        let dmg = snap.items[&mod_adc]
            .dynamic_attributes
            .get(&eve_sde::attr_ids::DAMAGE)
            .copied()
            .unwrap_or(0.0);
        assert!((dmg - 20.0).abs() < 1e-6);
        assert!(!snap.transient_item_attributes[&ship_id].contains_key(&267));
        assert!(!snap.transient_item_attributes[&mod_rah].contains_key(&84));
        assert!(!snap.transient_item_attributes[&mod_rah].contains_key(&268));
    });

    // Also test cancel_nanite_repairs_for_ship_sync and persist_landed_warps_in_db + try_remove_ball_for_db
    let ship2 = 703_002_i64;
    let landing_pos = DVec3::new(999_000.0, 888_000.0, 777_000.0);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship2,
            make_item(ship2, 606, char_id, 30_000_142, InventoryFlag::None, 1),
        );
    });
    sys.try_spawn_ball_with_combat(
        make_ball(ship2, 606, landing_pos),
        make_combat_state(100.0, 100.0, 100.0, 100.0),
    );
    let db_clone = Arc::clone(&ctx.db);
    let ops = sys
        .test_with_ballpark_and_state_mut_async(move |bp, st| {
            let mut ops = super::super::post_unlock::PostUnlockOps::default();
            super::collect_landed_warps_for_post_unlock_with_in_flight(
                bp,
                &[DestinyEvent::OnDeactivatingWarp { ball_id: ship2 }],
                &Some(db_clone),
                &st.ball_space_entry_epochs,
                false,
                &mut ops,
            );
            ops
        })
        .await;
    let _ = super::super::post_unlock::execute_post_unlock_ops(
        Some(&ctx.db),
        None,
        ops,
        None,
        None,
    );
    let saved_pos = ctx.db.with_snapshot(|s| s.item_positions.get(&ship2).copied());
    assert_eq!(saved_pos, Some(landing_pos.to_array()));

    try_remove_ball_for_db(&ctx.db, 30_000_142, ship2);
    assert_eq!(sys.get_ball_position_sync(ship2), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn async_system_handle_commands_execute_roundtrip() {
    let ctx = test_ctx();
    let sys = ctx.systems.get_or_spawn(30_000_142);
    let b1 = 704_001_i64;
    let b2 = 704_002_i64;
    let p1 = DVec3::new(50_000.0, 0.0, 0.0);
    let p2 = DVec3::new(55_000.0, 0.0, 0.0);

    let _ = sys
        .spawn_ball_with_meta(
            make_ball(b1, 606, p1),
            make_combat_state(500.0, 500.0, 500.0, 200.0),
            SlimItemMeta {
                group_id: 25,
                category_id: 6,
                owner_id: 90_000_001,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let _ = sys
        .spawn_ball_with_combat(
            make_ball(b2, 606, p2),
            make_combat_state(500.0, 500.0, 500.0, 200.0),
        )
        .await
        .unwrap();

    assert_eq!(sys.get_ball_group_id(b1).await.unwrap(), Some(25));
    assert!(sys.get_ball_slim_item(b1).await.unwrap().is_some());
    assert!(sys.set_ball_wormhole_stages(b1, 1, 0.5).await.unwrap());
    assert!(
        sys.change_slim_item(
            b1,
            SlimItemMeta {
                group_id: 25,
                category_id: 6,
                owner_id: 90_000_001,
                security_status: 2.5,
                ..Default::default()
            },
        )
        .await
        .unwrap()
    );

    let _ = sys.set_speed_fraction(b1, 0.5).await.unwrap();
    let _ = sys.goto_point(b1, p2).await.unwrap();
    assert!(sys.set_ball_position(b1, p1 + DVec3::new(100.0, 0.0, 0.0)).await);
    assert!(
        sys.emit_destiny_event(
            b1,
            DestinyEvent::OnSpecialFX {
                ball_id: b1,
                module_id: None,
                guid: "effects.WarpScramble".into(),
                is_active: true,
            }
        )
        .await
    );
    assert!(sys.emit_packaged_actions(b1, vec![]).await);
    assert!(
        !sys.emit_observer_destiny_event(999_999, DestinyEvent::OnSlimItemChange { ball_id: b1 })
            .await
    );

    // Locks, capacitor, combat state, scramble, interdiction nullification, MJD
    sys.add_target_lock(
        b1,
        TargetLock {
            target_id: b2,
            lock_time_ms: 1000.0,
            remaining_lock_ms: 0.0,
            locked: true,
            max_range_m: Some(50_000.0),
        },
    )
    .await
    .unwrap();
    assert_eq!(sys.get_target_locks(b1).await.unwrap().len(), 1);
    assert!(sys.remove_target_lock(b1, b2).await.unwrap());
    assert_eq!(sys.clear_target_locks(b1).await.unwrap(), 0);

    sys.set_capacitor(b1, 123.0).await.unwrap();
    assert!((sys.get_combat_state(b1).await.unwrap().unwrap().capacitor - 123.0).abs() < 1e-6);

    let _ = sys
        .apply_damage(
            b1,
            DamageVector {
                em: 50.0,
                thermal: 0.0,
                kinetic: 0.0,
                explosive: 0.0,
            },
        )
        .await
        .unwrap();
    let healed = sys.heal_combat_state(b1).await.unwrap();
    assert!((healed.shield_hp - 500.0).abs() < 1e-6);

    let _ = sys.set_warp_scramble_strength(b1, 1).await.unwrap();
    assert!(sys.is_ball_scrambled(b1).await.unwrap());
    let _ = sys.set_warp_core_strength(b1, 2).await.unwrap();
    assert!(!sys.is_ball_scrambled(b1).await.unwrap());
    assert!(sys.set_interdiction_nullified(b1, true).await.unwrap());

    let jumped_pos = sys.micro_jump(b1, 100_000.0).await.unwrap();
    assert!(jumped_pos.distance(p1) > 50_000.0);

    let _ = sys.push_set_state(b1).await.unwrap();
    let (_tick, _state_rep, _updates_rep) = sys.get_set_state(b1).await.unwrap();
    let _ = sys.drain_observer_updates(b1).await.unwrap();
    assert!(sys.get_bubble_id_for_ball(b1).await.unwrap().is_some());
    assert!(!sys.list_balls_in_bubble(b1).await.unwrap().is_empty());
    assert!(!sys.list_dynamic_balls_in_bubble(b1).await.unwrap().is_empty());

    sys.try_step_manual(0.5);
    assert!(sys.sim_elapsed_secs() >= 0.5);

    assert!(sys.remove_ball(b2).await.is_some());
    assert!(sys.accept_docking(b1, 60_003_760, DVec3::ZERO).await.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn celestials_gate_cloak_wormhole_group_velocity_and_fast_forward_boundaries() {
    let ctx = test_ctx();
    let sys = ctx.systems.get_or_spawn(30_000_142);

    // 1. Unknown ball returns false/None guards cleanly
    assert!(!sys.break_gate_cloak(999_888_111).await.unwrap());
    assert_eq!(sys.get_ball_group_id(999_888_111).await.unwrap(), None);

    let ship_id = 706_001_i64;
    let wh_id = 706_002_i64;
    let mut cloak_cs = make_combat_state(100.0, 100.0, 100.0, 100.0);
    cloak_cs.is_cloaked = true;
    cloak_cs.gate_cloak_remaining_ticks = 20;

    let mut ship_meta = SlimItemMeta::default();
    ship_meta.group_id = 25;
    ship_meta.is_cloaked = true;

    let _ = sys.spawn_ball_with_combat(make_ball(ship_id, 587, DVec3::ZERO), cloak_cs).await.unwrap();
    let _ = sys.change_slim_item(ship_id, ship_meta).await.unwrap();

    assert_eq!(sys.get_ball_group_id(ship_id).await.unwrap(), Some(25));
    assert!(sys.break_gate_cloak(ship_id).await.unwrap());
    // Calling a second time once uncloaked returns false
    assert!(!sys.break_gate_cloak(ship_id).await.unwrap());
    sys.test_with_ballpark_async(move |bp| {
        assert!(!bp.combat_states[&ship_id].is_cloaked);
        assert_eq!(bp.combat_states[&ship_id].gate_cloak_remaining_ticks, 0);
        assert!(!bp.ball_slim_meta[&ship_id].is_cloaked);
    })
    .await;

    // 2. Speed fraction clamping [0.0, 1.0] & max_velocity update
    let _ = sys.set_ball_max_velocity(ship_id, 420.0).await.unwrap();
    let _ = sys.set_speed_fraction(ship_id, 1.5).await.unwrap();
    assert!((sys.get_ball_snapshot(ship_id).await.unwrap().unwrap().1.max_velocity - 420.0).abs() < 1e-6);
    assert!((sys.get_ball_snapshot(ship_id).await.unwrap().unwrap().1.speed_fraction - 1.0).abs() < 1e-6);
    let _ = sys.set_speed_fraction(ship_id, -0.5).await.unwrap();
    assert!((sys.get_ball_snapshot(ship_id).await.unwrap().unwrap().1.speed_fraction - 0.0).abs() < 1e-6);

    // 3. Wormhole mass/life stages update cleanly
    let mut wh_meta = SlimItemMeta::default();
    wh_meta.group_id = 988;
    wh_meta.category_id = 2;
    let _ = sys
        .spawn_ball_with_meta(
            make_ball(wh_id, 30_679, DVec3::new(10_000.0, 0.0, 0.0)),
            CombatState::default(),
            wh_meta,
        )
        .await
        .unwrap();
    let _ = sys.set_ball_wormhole_stages(wh_id, 2, 1.0).await.unwrap();

    // 4. fast_forward_clock_in_actor: missing ball, stationary non-invuln early return, stationary invuln 65s cap
    let mut bp = Ballpark::new(30_000_142);
    let pos_cache = Arc::new(BallPositionSyncCache::new_standalone());
    let scram_cache = Arc::new(eve_db::lock_rank::RankedRwLock::new(std::collections::HashSet::new()));
    let (tx, _rx) = tokio::sync::broadcast::channel(16);
    let mut sim_elapsed = 0.0_f64;

    // Missing ball -> no change
    super::celestials_helpers::fast_forward_clock_in_actor(
        30_000_142,
        &mut bp,
        999_777,
        30,
        &mut sim_elapsed,
        &None,
        &pos_cache,
        &scram_cache,
        &tx,
    );
    assert_eq!(sim_elapsed, 0.0);

    // Stationary + non-invulnerable -> early return (no steps)
    let mut b100 = make_ball(100, 587, DVec3::ZERO);
    b100.mode = MovementMode::Stop;
    bp.add_ball(b100);
    bp.combat_states.insert(100, make_combat_state(100.0, 100.0, 100.0, 100.0));
    super::celestials_helpers::fast_forward_clock_in_actor(
        30_000_142,
        &mut bp,
        100,
        50,
        &mut sim_elapsed,
        &None,
        &pos_cache,
        &scram_cache,
        &tx,
    );
    assert_eq!(sim_elapsed, 0.0);

    // Stationary + invulnerable for 200 ticks with secs = 120 -> capped at 65s (NOT 120/300!)
    bp.combat_states.get_mut(&100).unwrap().undock_invulnerable_remaining_ticks = 200;
    super::celestials_helpers::fast_forward_clock_in_actor(
        30_000_142,
        &mut bp,
        100,
        120,
        &mut sim_elapsed,
        &None,
        &pos_cache,
        &scram_cache,
        &tx,
    );
    assert!((sim_elapsed - 65.0).abs() < 1e-9);

    // Moving ship with secs = 120 runs full 120 steps (<= 300 cap)
    let mut mover = make_ball(101, 587, DVec3::ZERO);
    mover.mode = MovementMode::GotoDirection { direction: DVec3::X };
    bp.add_ball(mover);
    bp.combat_states.insert(101, make_combat_state(100.0, 100.0, 100.0, 100.0));
    let before = sim_elapsed;
    super::celestials_helpers::fast_forward_clock_in_actor(
        30_000_142,
        &mut bp,
        101,
        120,
        &mut sim_elapsed,
        &None,
        &pos_cache,
        &scram_cache,
        &tx,
    );
    assert!((sim_elapsed - before - 120.0).abs() < 1e-9);
}

fn make_dummy_system_handle(cmd_tx: tokio::sync::mpsc::Sender<SystemCommand>) -> SystemHandle {
    let (event_tx, _) = tokio::sync::broadcast::channel::<TickBroadcast>(8);
    let (view_tx, view_rx) =
        tokio::sync::watch::channel(Arc::new(super::super::SystemView::default()));
    let view_tx = Arc::new(view_tx);
    let tidi_bits = Arc::new(std::sync::atomic::AtomicU64::new(1.0_f64.to_bits()));
    let tethered_balls = Arc::new(eve_db::lock_rank::RankedRwLock::new(std::collections::HashSet::new()));
    let committed_warp_balls = Arc::new(eve_db::lock_rank::RankedRwLock::new(HashMap::new()));
    let h = SystemHandle {
        solar_system_id: 30_000_142,
        cmd_tx,
        post_unlock_tx: tokio::sync::mpsc::unbounded_channel().0,
        worker_cb_tx: tokio::sync::mpsc::unbounded_channel().0,
        ct_driver: None,
        actor_rt_handle: None,
        post_unlock_worker_thread_id: Arc::new(std::sync::OnceLock::new()),
        post_unlock_in_flight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        completed_post_unlock_seq: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        fighters_needs_hydration: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        fighter_ctx: Arc::new(Default::default()),
        event_tx,
        ball_positions: Arc::new(BallPositionSyncCache::new(
            Arc::clone(&committed_warp_balls),
            Arc::clone(&tethered_balls),
        )),
        scrambled_balls: Arc::new(eve_db::lock_rank::RankedRwLock::new(std::collections::HashSet::new())),
        tethered_balls,
        committed_warp_balls,
        warp_stopped_at: Arc::new(eve_db::lock_rank::RankedRwLock::new(HashMap::new())),
        active_module_ships: Arc::new(eve_db::lock_rank::RankedRwLock::new(std::collections::HashSet::new())),
        handle_ref_token: Arc::new(()),
        drone_hydration: Default::default(),
        view_tx,
        view_rx,
        last_auto_stepped_unix: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        tidi_factor_bits: tidi_bits,
        sim_elapsed_secs_bits: Arc::new(std::sync::atomic::AtomicU64::new(0.0_f64.to_bits())),
        last_visible_stamp: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        last_fx_stamp: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        hibernated: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        hibernated_since_unix: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        idle_ticks: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        dynamic_ball_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        command_panics: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        pending_destroyed_balls: super::super::PendingDestroyedOutbox::default(),
        pending_cold_probes: Arc::new(std::sync::Mutex::new(
            super::super::types::ColdProbeHandoffState::default(),
        )),
        panic_next_command_for_test: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        panic_on_command_countdown_for_test: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        panic_after_destruction_for_test: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        panic_after_command_guards_for_test: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        before_step_reply_hook_for_test: Arc::new(eve_db::lock_rank::RankedMutex::new(None)),
        npc_death_hook: Arc::new(eve_db::lock_rank::RankedRwLock::new(None)),
        module_deactivation_hook: Arc::new(eve_db::lock_rank::RankedRwLock::new(None)),
        module_deactivation_post_unlock_hook: Arc::new(eve_db::lock_rank::RankedRwLock::new(None)),
        target_lock_completed_hook: Arc::new(eve_db::lock_rank::RankedRwLock::new(None)),
        system_step_hook: Arc::new(eve_db::lock_rank::RankedRwLock::new(None)),
        post_unlock_actions: Arc::new(eve_db::lock_rank::RankedMutex::new(Vec::new())),
        post_unlock_actions_in_flight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        post_unlock_fallback: Arc::new(crate::system_actor::post_unlock::FallbackCoordinator::new()),
        actor_shutting_down: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        probes_flushed_gate: Arc::new(super::super::lifecycle_sm::LifecycleGate::new_stopping()),
        published_live: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cooldown_persist_gate: Arc::new(super::super::CooldownPersistGate::default()),
    };
    h
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn system_handle_sync_helpers_hooks_and_closed_channel_error_paths() {
    let ctx = test_ctx();
    let sys = ctx.systems.get_or_spawn(30_000_142);
    let mut rx_ev = sys.subscribe();

    let char_id = 90_000_001_i64;
    let ship1 = 705_001_i64;
    let ship2 = 705_002_i64;
    let mod_scram = 705_101_i64;
    let mod_nanite = 705_102_i64;

    sys.spawn_ball_with_combat(
        make_ball(ship1, 606, DVec3::new(10_000.0, 0.0, 0.0)),
        make_combat_state(100.0, 100.0, 100.0, 100.0),
    )
    .await
    .unwrap();
    sys.spawn_ball_with_combat(
        make_ball(ship2, 606, DVec3::new(12_000.0, 0.0, 0.0)),
        make_combat_state(100.0, 100.0, 100.0, 100.0),
    )
    .await
    .unwrap();

    assert!(sys.set_ball_max_velocity(ship1, 450.0).await.unwrap());
    let snap = sys.get_ball_snapshot(ship1).await.unwrap().unwrap().1;
    assert!((snap.max_velocity - 450.0).abs() < 1e-6);

    // active_offensive_aggressors_on_sync + cancel_nanite_repairs_for_ship_sync
    sys.test_with_actor_state_mut_async(move |st| {
        st.active_module_cycles.push(ActiveModuleCycle {
            ship_id: ship2,
            module_id: mod_scram,
            module_type_id: 3242, // Warp Scrambler
            target_id: Some(ship1),
            duration_s: 10.0,
            ..Default::default()
        });
        st.active_nanite_repairs.push(ActiveNaniteRepair {
            ship_id: ship1,
            char_id,
            module_id: mod_nanite,
            initial_damage_hp: 10.0,
            duration_s: 10.0,
            elapsed_s: 10.0, // 100% done -> rem_dmg <= 1e-6 -> removes DAMAGE attr
            paste_total_needed: 2,
            paste_consumed_so_far: 2,
        });
        st.active_nanite_repairs.push(ActiveNaniteRepair {
            ship_id: ship2,
            char_id,
            module_id: mod_nanite + 1,
            initial_damage_hp: 10.0,
            duration_s: 10.0,
            elapsed_s: 1.0,
            paste_total_needed: 2,
            paste_consumed_so_far: 1,
        });
    })
    .await;
    let agg = sys.active_offensive_aggressors_on_sync(ship1, Some(&ctx.sde));
    assert_eq!(agg, vec![ship2]);
    let cancelled = sys.cancel_nanite_repairs_for_ship_sync(ship2);
    assert_eq!(cancelled.len(), 1);
    assert!(!sys.has_any_active_nanite_repair_sync(ship2));
    assert!(sys.has_any_active_nanite_repair_sync(ship1));

    // cancel_ship_nanite_repairs_sync when rem_dmg <= 1e-6 removes DAMAGE attribute
    ctx.db.with_mut_snapshot(|snap| {
        let mut it = make_item(mod_nanite, 2048, char_id, ship1, InventoryFlag::LoSlot0, 1);
        it.dynamic_attributes.insert(eve_sde::attr_ids::DAMAGE, 10.0);
        snap.items.insert(mod_nanite, it);
    });
    sys.cancel_ship_nanite_repairs_sync(ship1, true);
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items[&mod_nanite]
            .dynamic_attributes
            .contains_key(&eve_sde::attr_ids::DAMAGE));
    });

    // fast_forward_clock + step_manual + take_pending_cycle_actions + try_step_manual
    sys.fast_forward_clock(ship1, 2).await.unwrap();
    let _ = sys.step_manual(1.0).await.unwrap();
    let _ = rx_ev.try_recv();
    let _ = sys.take_pending_cycle_actions();
    sys.try_step_manual(0.5);

    // Closed-channel SystemHandle covers every "Solar system actor stopped" error branch
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::channel::<SystemCommand>(1);
    drop(cmd_rx);
    let dead = make_dummy_system_handle(cmd_tx);

    assert!(dead.spawn_ball(make_ball(1, 606, DVec3::ZERO)).await.is_err());
    assert!(dead.set_ball_max_velocity(1, 100.0).await.is_err());
    assert!(dead.spawn_ball_with_combat(make_ball(1, 606, DVec3::ZERO), CombatState::default()).await.is_err());
    assert!(dead.spawn_ball_with_meta(make_ball(1, 606, DVec3::ZERO), CombatState::default(), SlimItemMeta::default()).await.is_err());
    assert!(dead.change_slim_item(1, SlimItemMeta::default()).await.is_err());
    assert!(dead.set_ball_wormhole_stages(1, 1, 0.5).await.is_err());
    assert!(dead.get_ball_slim_item(1).await.is_err());
    assert!(dead.spawn_asteroid(AsteroidState {
        asteroid_id: 1, belt_id: 2, type_id: 1230, initial_units: 10, remaining_units: 10, unit_volume: 0.1, depleted: false, respawn_at_tick: None
    }, make_ball(1, 1230, DVec3::ZERO)).await.is_err());
    assert!(dead.mine_asteroid(1, 10, 0.0).await.is_err());
    assert!(dead.get_asteroid_state(1).await.is_err());
    assert!(dead.break_gate_cloak(1).await.is_err());
    assert!(dead.populate_asteroid_belt_entities().await.is_err());
    assert!(dead.remove_ball(1).await.is_none());
    assert!(dead.accept_docking(1, 2, DVec3::ZERO).await.is_none());
    assert!(!dead.emit_packaged_actions(1, vec![]).await);
    assert!(dead.set_movement_mode(1, MovementMode::Stop).await.is_err());
    assert!(dead.set_warp_scramble_strength(1, 1).await.is_err());
    assert!(dead.set_warp_core_strength(1, 1).await.is_err());
    assert!(dead.add_warp_bubble(1, DVec3::ZERO, 100.0).await.is_err());
    assert!(dead.remove_warp_bubble(1).await.is_err());
    assert!(dead.set_speed_fraction(1, 1.0).await.is_err());
    assert!(!dead.set_ball_position(1, DVec3::ZERO).await);
    assert!(!dead.emit_destiny_event(1, DestinyEvent::RemoveBall { ball_id: 1 }).await);
    assert!(
        !dead
            .emit_observer_destiny_event(1, DestinyEvent::RemoveBall { ball_id: 1 })
            .await
    );
    assert!(dead.goto_point(1, DVec3::ZERO).await.is_err());
    assert!(dead.push_set_state(1).await.is_err());
    assert!(dead.get_ball_snapshot(1).await.is_err());
    assert!(dead.get_ball_group_id(1).await.is_err());
    assert!(dead.list_balls().await.is_err());
    assert!(dead.list_balls_in_bubble(1).await.is_err());
    assert!(dead.list_dynamic_balls_in_bubble(1).await.is_err());
    assert!(dead.get_set_state(1).await.is_err());
    assert!(dead.get_bubble_id_for_ball(1).await.is_err());
    assert!(dead.drain_observer_updates(1).await.is_err());
    assert!(dead.apply_damage(1, DamageVector::default()).await.is_err());
    assert!(dead.step_manual(1.0).await.is_err());
    assert!(dead.fast_forward_clock(1, 5).await.is_err());
    assert!(dead.get_target_locks(1).await.is_err());
    assert!(dead.add_target_lock(1, TargetLock { target_id: 2, lock_time_ms: 1.0, remaining_lock_ms: 0.0, locked: true, max_range_m: None }).await.is_err());
    assert!(dead.remove_target_lock(1, 2).await.is_err());
    assert!(dead.clear_target_locks(1).await.is_err());
    assert!(dead.set_capacitor(1, 10.0).await.is_err());
    assert!(dead.heal_combat_state(1).await.is_err());
    assert!(dead.set_combat_state(1, CombatState::default()).await.is_err());
    assert!(dead.get_combat_state(1).await.is_err());
    assert!(dead.add_module_cycle(ActiveModuleCycle::default()).await.is_err());
    assert!(dead.remove_module_cycle(1, 2).await.is_err());
    assert!(!dead.has_module_cycle(1, 2).await);
    assert!(dead.stop_non_warp_module_cycles(1).await.is_err());
    assert!(dead.set_interdiction_nullified(1, true).await.is_err());
    assert!(dead.micro_jump(1, 100.0).await.is_err());
    assert!(dead.micro_jump_field(1, 100.0, 1.0, 1).await.is_err());
    assert!(dead.tick().await.is_err());
    assert!(dead.is_ball_scrambled(1).await.is_err());
    assert!(dead.add_interdiction_sphere(1, DVec3::ZERO, 100.0).await.is_err());
    assert!(dead.add_mobile_warp_disruptor(1, DVec3::ZERO, 100.0).await.is_err());
    assert!(dead.apply_ecm_jam(1, 5.0).await.is_err());
    assert!(dead.apply_ecm_burst(1, 100.0, [1.0; 4], 5.0, 0.5).await.is_err());
    assert!(dead.apply_ecm_burst_ships(1, 100.0, [1.0; 4], 5.0, 0.5, None).await.is_err());
    assert!(dead.schedule_mobile_warp_disruptor(1, 12198, DVec3::ZERO, 100.0, 5.0).await.is_err());
    assert!(dead.update_module_overload(1, 2, true).await.is_err());
    assert!(dead.start_nanite_repair(ActiveNaniteRepair {
        ship_id: 1, char_id: 1, module_id: 2, initial_damage_hp: 1.0, duration_s: 1.0, elapsed_s: 0.0, paste_total_needed: 1, paste_consumed_so_far: 0
    }).await.is_err());
    assert!(dead.stop_nanite_repair(1, 2).await.is_err());
    assert!(dead.record_incoming_armor_damage(1, [1.0; 4]).await.is_err());

    // NaN TiDi clamps safely to 1.0 in both setter and getter
    sys.tidi_factor_bits.store(f64::NAN.to_bits(), std::sync::atomic::Ordering::Relaxed);
    assert!((sys.tidi_factor() - 1.0).abs() < 1e-9);
    let prev_nan = sys.set_tidi_factor_raw(f64::NAN);
    assert!((prev_nan - 1.0).abs() < 1e-9);
    assert!((sys.tidi_factor() - 1.0).abs() < 1e-9);

    // try_spawn_ball_with_meta and try_spawn_ball_with_combat replace existing balls cleanly
    let dup_id = 9_190_101;
    sys.try_spawn_ball_with_meta(make_ball(dup_id, 606, DVec3::ZERO), CombatState::default(), SlimItemMeta::default());
    sys.try_spawn_ball_with_meta(make_ball(dup_id, 606, DVec3::new(10.0, 0.0, 0.0)), CombatState::default(), SlimItemMeta::default());
    sys.try_spawn_ball_with_combat(make_ball(dup_id, 606, DVec3::new(20.0, 0.0, 0.0)), CombatState::default());

    // sync_asteroid_quantity depletes whole belt and sets respawn_at_tick
    let b_ast1 = 9_190_201;
    let b_ast2 = 9_190_202;
    sys.try_spawn_asteroid(
        AsteroidState { asteroid_id: b_ast1, belt_id: 777, type_id: 1230, initial_units: 100, remaining_units: 100, unit_volume: 0.1, depleted: false, respawn_at_tick: None },
        make_ball(b_ast1, 1230, DVec3::ZERO),
    );
    sys.try_spawn_asteroid(
        AsteroidState { asteroid_id: b_ast2, belt_id: 777, type_id: 1230, initial_units: 100, remaining_units: 0, unit_volume: 0.1, depleted: true, respawn_at_tick: None },
        make_ball(b_ast2, 1230, DVec3::new(50.0, 0.0, 0.0)),
    );
    sys.sync_asteroid_quantity(b_ast1, 0, 55_555);
    assert_eq!(sys.get_asteroid_state(b_ast1).await.unwrap().unwrap().respawn_at_tick, Some(55_555));

    // try_remove_ball with ADC + RAH transient attrs + deactivation hook + DB fallback
    let rem_ship = 9_190_301;
    let rem_mod_adc = 9_190_302;
    let rem_mod_rah = 9_190_303;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.characters.get_mut(&char_id) {
            c.active_ship_id = rem_ship;
        }
        let tr_ship = snap.transient_item_attributes.entry(rem_ship).or_default();
        tr_ship.insert(267, 0.7);
        let tr_mod = snap.transient_item_attributes.entry(rem_mod_rah).or_default();
        tr_mod.insert(267, 0.7);
    });
    sys.try_spawn_ball_with_combat(make_ball(rem_ship, 606, DVec3::ZERO), CombatState::default());
    sys.test_with_actor_state_mut_async(move |st| {
        st.active_module_cycles.push(ActiveModuleCycle {
            ship_id: rem_ship,
            module_id: rem_mod_adc,
            owner_char_id: None,
            is_adc: true,
            ..Default::default()
        });
        st.active_module_cycles.push(ActiveModuleCycle {
            ship_id: rem_ship,
            module_id: rem_mod_rah,
            owner_char_id: None,
            is_rah: true,
            ..Default::default()
        });
        st.active_nanite_repairs.push(ActiveNaniteRepair {
            ship_id: rem_ship,
            char_id,
            module_id: rem_mod_adc,
            initial_damage_hp: 20.0,
            duration_s: 10.0,
            elapsed_s: 2.0,
            paste_total_needed: 10,
            paste_consumed_so_far: 6,
        });
    })
    .await;
    sys.cancel_ship_nanite_repairs_sync(9_999_999, true); // keeps rem_ship's job (covers retain else-arm)
    let deact_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let deact_calls_c = Arc::clone(&deact_calls);
    *sys.module_deactivation_hook.write().unwrap() = Some(Arc::new(move |_sys_id, _cid, _cyc| {
        deact_calls_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }));
    sys.try_remove_ball(rem_ship);
    assert_eq!(deact_calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    *sys.module_deactivation_hook.write().unwrap() = None;

    // Reply-dropped mock actor covers every "Solar system reply dropped" error branch
    let (drop_tx, mut drop_rx) = tokio::sync::mpsc::channel::<SystemCommand>(128);
    let dropper = tokio::spawn(async move {
        while let Some(cmd) = drop_rx.recv().await {
            drop(cmd);
        }
    });
    let drop_h = make_dummy_system_handle(drop_tx);
    assert!(drop_h.spawn_ball(make_ball(1, 606, DVec3::ZERO)).await.is_err());
    assert!(drop_h.set_ball_max_velocity(1, 100.0).await.is_err());
    assert!(drop_h.spawn_ball_with_combat(make_ball(1, 606, DVec3::ZERO), CombatState::default()).await.is_err());
    assert!(drop_h.spawn_ball_with_meta(make_ball(1, 606, DVec3::ZERO), CombatState::default(), SlimItemMeta::default()).await.is_err());
    assert!(drop_h.change_slim_item(1, SlimItemMeta::default()).await.is_err());
    assert!(drop_h.set_ball_wormhole_stages(1, 1, 0.5).await.is_err());
    assert!(drop_h.get_ball_slim_item(1).await.is_err());
    assert!(drop_h.spawn_asteroid(AsteroidState {
        asteroid_id: 1, belt_id: 2, type_id: 1230, initial_units: 10, remaining_units: 10, unit_volume: 0.1, depleted: false, respawn_at_tick: None
    }, make_ball(1, 1230, DVec3::ZERO)).await.is_err());
    assert!(drop_h.mine_asteroid(1, 10, 0.0).await.is_err());
    assert!(drop_h.get_asteroid_state(1).await.is_err());
    assert!(drop_h.break_gate_cloak(1).await.is_err());
    assert!(drop_h.populate_asteroid_belt_entities().await.is_err());
    assert!(drop_h.remove_ball(1).await.is_none());
    assert!(drop_h.accept_docking(1, 2, DVec3::ZERO).await.is_none());
    assert!(!drop_h.emit_packaged_actions(1, vec![]).await);
    assert!(drop_h.set_movement_mode(1, MovementMode::Stop).await.is_err());
    assert!(drop_h.set_warp_scramble_strength(1, 1).await.is_err());
    assert!(drop_h.set_warp_core_strength(1, 1).await.is_err());
    assert!(drop_h.add_warp_bubble(1, DVec3::ZERO, 100.0).await.is_err());
    assert!(drop_h.remove_warp_bubble(1).await.is_err());
    assert!(drop_h.set_speed_fraction(1, 1.0).await.is_err());
    assert!(!drop_h.set_ball_position(1, DVec3::ZERO).await);
    assert!(!drop_h.emit_destiny_event(1, DestinyEvent::RemoveBall { ball_id: 1 }).await);
    assert!(drop_h.goto_point(1, DVec3::ZERO).await.is_err());
    assert!(drop_h.push_set_state(1).await.is_err());
    assert!(drop_h.get_ball_snapshot(1).await.is_err());
    assert!(drop_h.get_ball_group_id(1).await.is_err());
    assert!(drop_h.list_balls().await.is_err());
    assert!(drop_h.list_balls_in_bubble(1).await.is_err());
    assert!(drop_h.list_dynamic_balls_in_bubble(1).await.is_err());
    assert!(drop_h.get_set_state(1).await.is_err());
    assert!(drop_h.get_bubble_id_for_ball(1).await.is_err());
    assert!(drop_h.drain_observer_updates(1).await.is_err());
    assert!(drop_h.apply_damage(1, DamageVector::default()).await.is_err());
    assert!(drop_h.step_manual(1.0).await.is_err());
    assert!(drop_h.fast_forward_clock(1, 5).await.is_err());
    assert!(drop_h.get_target_locks(1).await.is_err());
    assert!(drop_h.add_target_lock(1, TargetLock { target_id: 2, lock_time_ms: 1.0, remaining_lock_ms: 0.0, locked: true, max_range_m: None }).await.is_err());
    assert!(drop_h.remove_target_lock(1, 2).await.is_err());
    assert!(drop_h.clear_target_locks(1).await.is_err());
    assert!(drop_h.set_capacitor(1, 10.0).await.is_err());
    assert!(drop_h.heal_combat_state(1).await.is_err());
    assert!(drop_h.set_combat_state(1, CombatState::default()).await.is_err());
    assert!(drop_h.get_combat_state(1).await.is_err());
    assert!(drop_h.add_module_cycle(ActiveModuleCycle::default()).await.is_err());
    assert!(drop_h.remove_module_cycle(1, 2).await.is_err());
    assert!(!drop_h.has_module_cycle(1, 2).await);
    assert!(drop_h.stop_non_warp_module_cycles(1).await.is_err());
    assert!(drop_h.set_interdiction_nullified(1, true).await.is_err());
    assert!(drop_h.micro_jump(1, 100.0).await.is_err());
    assert!(drop_h.micro_jump_field(1, 100.0, 1.0, 1).await.is_err());
    assert!(drop_h.is_ball_scrambled(1).await.is_err());
    assert!(drop_h.add_interdiction_sphere(1, DVec3::ZERO, 100.0).await.is_err());
    assert!(drop_h.add_mobile_warp_disruptor(1, DVec3::ZERO, 100.0).await.is_err());
    assert!(drop_h.apply_ecm_jam(1, 5.0).await.is_err());
    assert!(drop_h.apply_ecm_burst_ships(1, 100.0, [1.0; 4], 5.0, 0.5, None).await.is_err());
    assert!(drop_h.schedule_mobile_warp_disruptor(1, 12198, DVec3::ZERO, 100.0, 5.0).await.is_err());
    assert!(drop_h.update_module_overload(1, 2, true).await.is_err());
    assert!(drop_h.start_nanite_repair(ActiveNaniteRepair {
        ship_id: 1, char_id: 1, module_id: 2, initial_damage_hp: 1.0, duration_s: 1.0, elapsed_s: 0.0, paste_total_needed: 1, paste_consumed_so_far: 0
    }).await.is_err());
    assert!(drop_h.stop_nanite_repair(1, 2).await.is_err());
    assert!(drop_h.record_incoming_armor_damage(1, [1.0; 4]).await.is_err());
    drop(drop_h);
    let _ = dropper.await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn system_handle_async_commands_asteroids_ecm_nanite_bubbles_and_hooks() {
    let ctx = test_ctx();
    let sys = ctx.systems.get_or_spawn(30_000_142);
    let mut rx = sys.subscribe();

    // 1. spawn_ball, set_ball_max_velocity, get_ball_snapshot, list_balls, break_gate_cloak, set_movement_mode
    let b1 = 710_001_i64;
    let b2 = 710_002_i64;
    sys.spawn_ball(make_ball(b1, 587, DVec3::new(10_000.0, 0.0, 0.0)))
        .await
        .unwrap();
    assert!(sys.set_ball_max_velocity(b1, 555.0).await.unwrap());
    assert!(!sys.set_ball_max_velocity(999_999_999, 555.0).await.unwrap());
    let (_, snap_b1) = sys.get_ball_snapshot(b1).await.unwrap().unwrap();
    assert!((snap_b1.max_velocity - 555.0).abs() < 1e-6);
    assert!(sys.get_ball_snapshot(999_999_999).await.unwrap().is_none());
    assert!(sys.list_balls().await.unwrap().iter().any(|b| b.id == b1));

    sys.spawn_ball_with_combat(
        make_ball(b2, 587, DVec3::new(12_000.0, 0.0, 0.0)),
        CombatState {
            gate_cloak_remaining_ticks: 10,
            max_shield_hp: 500.0,
            shield_hp: 500.0,
            max_armor_hp: 500.0,
            armor_hp: 500.0,
            max_structure_hp: 500.0,
            structure_hp: 500.0,
            max_capacitor: 1_000.0,
            capacitor: 1_000.0,
            ..CombatState::default()
        },
    )
    .await
    .unwrap();
    assert!(sys.break_gate_cloak(b2).await.unwrap());
    assert!(!sys.break_gate_cloak(b2).await.unwrap());
    assert!(!sys.break_gate_cloak(999_999_999).await.unwrap());

    let _ = sys
        .set_movement_mode(b2, MovementMode::Orbit { target_id: b1, range: 5_000.0 })
        .await
        .unwrap();
    assert!(sys
        .set_movement_mode(999_999_999, MovementMode::Stop)
        .await
        .is_err());

    // 2. try_step_manual with non-positive / NaN dt does not corrupt sim_elapsed_secs, while valid dt emits TickBroadcast
    let elapsed_before = sys.sim_elapsed_secs();
    sys.try_step_manual(0.0);
    sys.try_step_manual(f64::NAN);
    assert!((sys.sim_elapsed_secs() - elapsed_before).abs() < 1e-9);
    let _ = sys.set_tidi_factor_raw(0.5);
    sys.try_step_manual(2.0);
    assert!((sys.sim_elapsed_secs() - (elapsed_before + 1.0)).abs() < 1e-6);
    let bcast = rx.try_recv().expect("TickBroadcast emitted");
    assert_eq!(bcast.solar_system_id, 30_000_142);
    let _ = sys.set_tidi_factor_raw(1.0);

    // 3. Asteroids: spawn_asteroid, get_asteroid_state, mine_asteroid, populate_asteroid_belt_entities
    let ast_id = 711_001_i64;
    sys.spawn_asteroid(
        AsteroidState {
            asteroid_id: ast_id,
            belt_id: 40_009_099,
            type_id: 1228,
            initial_units: 100,
            remaining_units: 100,
            unit_volume: 0.15,
            depleted: false,
            respawn_at_tick: None,
        },
        make_ball(ast_id, 1228, DVec3::new(15_000.0, 0.0, 0.0)),
    )
    .await
    .unwrap();
    let st_ast = sys.get_asteroid_state(ast_id).await.unwrap().unwrap();
    assert_eq!(st_ast.remaining_units, 100);
    assert!(sys.get_asteroid_state(999_999_999).await.unwrap().is_none());

    let ext1 = sys.mine_asteroid(ast_id, 40, 0.0).await.unwrap();
    assert_eq!(ext1.mined_units, 40);
    assert_eq!(ext1.remaining_units, 60);
    assert!(!ext1.depleted);
    let ext2 = sys.mine_asteroid(ast_id, 100, 0.0).await.unwrap();
    assert_eq!(ext2.mined_units, 60);
    assert!(ext2.depleted);
    assert!(sys.mine_asteroid(ast_id, 10, 0.0).await.is_err());

    let _belts = sys.populate_asteroid_belt_entities().await.unwrap();

    // 4. Bubbles & Disruptors (async): add_warp_bubble, remove_warp_bubble, add_interdiction_sphere, add_mobile_warp_disruptor, schedule_mobile_warp_disruptor
    let pos_b2 = sys.get_ball_position_sync(b2).unwrap();
    let _ = sys.add_warp_bubble(712_001, pos_b2, 5_000.0).await.unwrap();
    assert!(sys.is_ball_scrambled(b2).await.unwrap());
    assert!(sys.remove_warp_bubble(712_001).await.unwrap());
    assert!(!sys.remove_warp_bubble(712_001).await.unwrap());

    assert!(sys.add_interdiction_sphere(712_002, pos_b2, 5_000.0).await.unwrap());
    assert!(sys.is_ball_scrambled(b2).await.unwrap());
    assert!(sys.remove_warp_bubble(712_002).await.unwrap());

    assert!(sys.add_mobile_warp_disruptor(712_003, pos_b2, 5_000.0).await.unwrap());
    assert!(sys.is_ball_scrambled(b2).await.unwrap());
    assert!(sys.remove_warp_bubble(712_003).await.unwrap());

    assert!(
        sys.schedule_mobile_warp_disruptor(712_004, 12_198, pos_b2, 5_000.0, 2.0)
            .await
            .unwrap()
    );
    assert!(!sys.is_ball_scrambled(b2).await.unwrap());
    let _ = sys.step_manual(3.0).await.unwrap();
    assert!(sys.is_ball_scrambled(b2).await.unwrap());
    assert!(sys.remove_warp_bubble(712_004).await.unwrap());

    // 5. ECM jam & ECM burst
    assert!(sys.apply_ecm_jam(b2, 15.0).await.unwrap());
    assert!(!sys.apply_ecm_jam(999_999_999, 15.0).await.unwrap());
    let jammed = sys
        .apply_ecm_burst_ships(
            b1,
            20_000.0,
            [20.0; 4],
            15.0,
            0.0,
            Some(HashMap::from([(b2, (1usize, 5.0_f64, 0.0_f64))])),
        )
        .await
        .unwrap();
    assert!(jammed.contains(&b2));
    let _ = sys.apply_ecm_burst(b1, 20_000.0, [20.0; 4], 15.0, 0.99999).await.unwrap();

    // 6. Module cycles async, overload, fast_forward_clock, record_incoming_armor_damage, take_pending_cycle_actions, stop_non_warp_module_cycles
    sys.set_combat_state(
        b2,
        CombatState {
            max_capacitor: 1_000.0,
            capacitor: 1_000.0,
            max_shield_hp: 500.0,
            shield_hp: 500.0,
            max_armor_hp: 500.0,
            armor_hp: 500.0,
            max_structure_hp: 500.0,
            structure_hp: 500.0,
            ..CombatState::default()
        },
    )
    .await
    .unwrap();
    sys.add_module_cycle(ActiveModuleCycle {
        ship_id: b2,
        module_id: 713_001,
        module_type_id: 526,
        target_id: Some(b1),
        duration_s: 10.0,
        repeat: 1,
        ..ActiveModuleCycle::default()
    })
    .await
    .unwrap();
    assert!(sys.has_module_cycle(b2, 713_001).await);
    assert!(!sys.has_module_cycle(b2, 999_999).await);
    assert!(sys.update_module_overload(b2, 713_001, true).await.unwrap());
    sys.fast_forward_clock(b2, 3).await.unwrap();
    assert!(sys.remove_module_cycle(b2, 713_001).await.unwrap().is_some());
    assert!(sys.remove_module_cycle(b2, 713_001).await.unwrap().is_none());

    sys.add_module_cycle(ActiveModuleCycle {
        ship_id: b2,
        module_id: 713_002,
        module_type_id: 526,
        target_id: Some(b1),
        duration_s: 10.0,
        ..ActiveModuleCycle::default()
    })
    .await
    .unwrap();
    sys.stop_non_warp_module_cycles(b2).await.unwrap();
    assert!(!sys.has_module_cycle(b2, 713_002).await);

    sys.record_incoming_armor_damage(b2, [10.0, 20.0, 30.0, 40.0])
        .await
        .unwrap();
    assert_eq!(
        sys.test_with_actor_state_async(move |st| st.rah_incoming_damage.get(&b2).copied())
            .await,
        Some([10.0, 20.0, 30.0, 40.0])
    );

    sys.test_with_actor_state_mut_async(move |st| {
        st.pending_cycle_actions
            .push(super::super::PendingCycleAction::InvalidateShipFitting {
                char_id: None,
                ship_id: b2,
            });
    })
    .await;
    assert_eq!(sys.take_pending_cycle_actions().len(), 1);
    assert!(sys.take_pending_cycle_actions().is_empty());

    // 7. Nanite repair async & sync helpers
    sys.start_nanite_repair(ActiveNaniteRepair {
        char_id: 90_000_001,
        ship_id: b2,
        module_id: 714_001,
        initial_damage_hp: 20.0,
        paste_total_needed: 4,
        paste_consumed_so_far: 4,
        duration_s: 10.0,
        elapsed_s: 0.0,
    })
    .await
    .unwrap();
    assert!(sys.has_active_nanite_repair_sync(b2, 714_001));
    let stopped = sys.stop_nanite_repair(b2, 714_001).await.unwrap();
    assert!(stopped.is_some());
    assert!(sys.stop_nanite_repair(b2, 714_001).await.unwrap().is_none());

    // cancel_nanite_repairs_for_ship_sync preserves other ships
    sys.test_with_actor_state_mut_async(move |st| {
        st.active_nanite_repairs.push(ActiveNaniteRepair {
            char_id: 90_000_001,
            ship_id: b2,
            module_id: 714_002,
            initial_damage_hp: 10.0,
            paste_total_needed: 2,
            paste_consumed_so_far: 2,
            duration_s: 10.0,
            elapsed_s: 10.0,
        });
        st.active_nanite_repairs.push(ActiveNaniteRepair {
            char_id: 90_000_002,
            ship_id: b1,
            module_id: 714_003,
            initial_damage_hp: 10.0,
            paste_total_needed: 2,
            paste_consumed_so_far: 2,
            duration_s: 10.0,
            elapsed_s: 0.0,
        });
    })
    .await;
    let cancelled_b2 = sys.cancel_nanite_repairs_for_ship_sync(b2);
    assert_eq!(cancelled_b2.len(), 1);
    assert_eq!(cancelled_b2[0].module_id, 714_002);
    assert!(sys.has_active_nanite_repair_sync(b1, 714_003));

    // cancel_ship_nanite_repairs_sync when elapsed >= duration removes DAMAGE attr
    ctx.db.with_mut_snapshot(|snap| {
        let mut it = make_item(714_003, 2048, 90_000_002, b1, InventoryFlag::LoSlot0, 1);
        it.dynamic_attributes.insert(eve_sde::attr_ids::DAMAGE, 10.0);
        snap.items.insert(714_003, it);
    });
    sys.test_with_actor_state_mut_async(|st| {
        st.active_nanite_repairs[0].elapsed_s = 10.0;
    })
    .await;
    sys.cancel_ship_nanite_repairs_sync(b1, false);
    assert!(!ctx.db.with_snapshot(|s| s.items[&714_003]
        .dynamic_attributes
        .contains_key(&eve_sde::attr_ids::DAMAGE)));

    // 8. micro_jump_field, active_offensive_aggressors_on_sync, industrial core variants
    let jumped = sys.micro_jump_field(b2, 100_000.0, 5_000.0, 25).await.unwrap();
    assert!(jumped.contains(&b2));

    sys.test_with_actor_state_mut_async(move |st| {
        st.active_module_cycles.push(ActiveModuleCycle {
            ship_id: b1,
            module_id: 715_001,
            module_type_id: 42_890, // Industrial Core variant
            target_id: Some(b2),
            special_module_kind: SpecialModuleKind::IndustrialCore,
            damage_vector: DamageVector {
                em: 50.0,
                thermal: 0.0,
                kinetic: 0.0,
                explosive: 0.0,
            },
            ..ActiveModuleCycle::default()
        });
        st.active_module_cycles.push(ActiveModuleCycle {
            ship_id: 710_003,
            module_id: 715_002,
            module_type_id: 41,
            target_id: Some(b2),
            remote_shield_amount: 100.0, // Assistance, NOT offensive
            ..ActiveModuleCycle::default()
        });
    })
    .await;
    assert!(sys.has_active_industrial_core_sync(b1));
    assert_eq!(sys.active_offensive_aggressors_on_sync(b2, Some(&ctx.sde)), vec![b1]);

    // 9. try_spawn_ball_with_meta / try_spawn_ball_with_combat replace existing ball, and hooks fire on step_manual / lethal damage / try_remove_ball
    let hook_hits = Arc::new(std::sync::Mutex::new(Vec::<(i64, Option<i64>)>::new()));
    let hh = Arc::clone(&hook_hits);
    *sys.npc_death_hook.write().unwrap() = Some(Arc::new(move |_sid, bid, att| {
        let hh2 = Arc::clone(&hh);
        Box::pin(async move {
            hh2.lock().unwrap().push((bid, att));
        })
    }));
    let step_hits = Arc::new(std::sync::Mutex::new(0usize));
    let sh = Arc::clone(&step_hits);
    *sys.system_step_hook.write().unwrap() = Some(Arc::new(move |_sid, _dt, _destroyed| {
        let sh2 = Arc::clone(&sh);
        Box::pin(async move {
            *sh2.lock().unwrap() += 1;
        })
    }));

    // Replace existing b1 cleanly
    sys.try_spawn_ball_with_meta(
        make_ball(b1, 587, DVec3::ZERO),
        make_combat_state(10.0, 10.0, 10.0, 10.0),
        SlimItemMeta::default(),
    );
    sys.try_spawn_ball_with_combat(
        make_ball(b1, 587, DVec3::ZERO),
        make_combat_state(10.0, 10.0, 10.0, 10.0),
    );
    let _ = sys
        .apply_damage_with_attacker(
            b1,
            DamageVector {
                em: 10_000.0,
                thermal: 0.0,
                kinetic: 0.0,
                explosive: 0.0,
            },
            Some(90_000_001),
        )
        .await
        .unwrap();
    assert!(!hook_hits.lock().unwrap().is_empty());
    let _ = sys.tick().await.unwrap();
    assert!(*step_hits.lock().unwrap() >= 1);

    // Clear hooks and test try_remove_ball deactivation hook with DB owner lookup
    *sys.npc_death_hook.write().unwrap() = None;
    *sys.system_step_hook.write().unwrap() = None;
    let deact_calls = Arc::new(std::sync::Mutex::new(Vec::<(i64, i64)>::new()));
    let dc = Arc::clone(&deact_calls);
    *sys.module_deactivation_hook.write().unwrap() = Some(Arc::new(move |_sys_id, cid, cyc| {
        dc.lock().unwrap().push((cid, cyc.module_id));
    }));
    let ship_owner_test = 716_001_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_owner_test,
            make_item(ship_owner_test, 587, 90_000_001, 30_000_142, InventoryFlag::None, 1),
        );
    });
    sys.try_spawn_ball_with_combat(
        make_ball(ship_owner_test, 587, DVec3::ZERO),
        make_combat_state(100.0, 100.0, 100.0, 100.0),
    );
    sys.test_with_actor_state_mut_async(move |st| {
        st.active_module_cycles.push(ActiveModuleCycle {
            ship_id: ship_owner_test,
            module_id: 716_010,
            owner_char_id: None,
            duration_s: 10.0,
            ..ActiveModuleCycle::default()
        });
    })
    .await;
    sys.try_remove_ball(ship_owner_test);
    assert_eq!(*deact_calls.lock().unwrap(), vec![(90_000_001, 716_010)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn system_handle_stopped_actor_returns_error_or_false_on_all_commands() {
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::channel(1);
    drop(cmd_rx);
    let handle = make_dummy_system_handle(cmd_tx);

    assert!(handle.spawn_ball(make_ball(1, 587, DVec3::ZERO)).await.is_err());
    assert!(handle.set_ball_max_velocity(1, 100.0).await.is_err());
    assert!(handle.spawn_ball_with_combat(make_ball(1, 587, DVec3::ZERO), CombatState::default()).await.is_err());
    assert!(handle.spawn_ball_with_meta(make_ball(1, 587, DVec3::ZERO), CombatState::default(), SlimItemMeta::default()).await.is_err());
    assert!(handle.change_slim_item(1, SlimItemMeta::default()).await.is_err());
    assert!(handle.set_ball_wormhole_stages(1, 1, 1.0).await.is_err());
    assert!(handle.get_ball_slim_item(1).await.is_err());
    assert!(handle.mine_asteroid(1, 10, 0.0).await.is_err());
    assert!(handle.get_asteroid_state(1).await.is_err());
    assert!(handle.break_gate_cloak(1).await.is_err());
    assert!(handle.populate_asteroid_belt_entities().await.is_err());
    assert!(handle.remove_ball(1).await.is_none());
    assert!(handle.accept_docking(1, 2, DVec3::ZERO).await.is_none());
    assert!(!handle.emit_packaged_actions(1, vec![]).await);
    assert!(handle.set_movement_mode(1, MovementMode::Stop).await.is_err());
    assert!(handle.set_warp_scramble_strength(1, 1).await.is_err());
    assert!(handle.set_warp_core_strength(1, 1).await.is_err());
    assert!(handle.add_warp_bubble(1, DVec3::ZERO, 100.0).await.is_err());
    assert!(handle.remove_warp_bubble(1).await.is_err());
    assert!(handle.set_speed_fraction(1, 0.5).await.is_err());
    assert!(!handle.set_ball_position(1, DVec3::ZERO).await);
    assert!(!handle.emit_destiny_event(1, DestinyEvent::OnSlimItemChange { ball_id: 1 }).await);
    assert!(handle.goto_point(1, DVec3::ZERO).await.is_err());
    assert!(handle.push_set_state(1).await.is_err());
    assert!(handle.get_ball_snapshot(1).await.is_err());
    assert!(handle.get_ball_group_id(1).await.is_err());
    assert!(handle.list_balls().await.is_err());
    assert!(handle.list_balls_in_bubble(1).await.is_err());
    assert!(handle.list_dynamic_balls_in_bubble(1).await.is_err());
    assert!(handle.get_set_state(1).await.is_err());
    assert!(handle.get_bubble_id_for_ball(1).await.is_err());
    assert!(handle.drain_observer_updates(1).await.is_err());
    assert!(handle.apply_damage(1, DamageVector::default()).await.is_err());
    assert!(handle.step_manual(1.0).await.is_err());
    assert!(handle.fast_forward_clock(1, 5).await.is_err());
    assert!(handle.get_target_locks(1).await.is_err());
    assert!(handle.add_target_lock(1, TargetLock { target_id: 2, lock_time_ms: 1.0, remaining_lock_ms: 0.0, locked: true, max_range_m: None }).await.is_err());
    assert!(handle.remove_target_lock(1, 2).await.is_err());
    assert!(handle.clear_target_locks(1).await.is_err());
    assert!(handle.set_capacitor(1, 10.0).await.is_err());
    assert!(handle.heal_combat_state(1).await.is_err());
    assert!(handle.set_combat_state(1, CombatState::default()).await.is_err());
    assert!(handle.get_combat_state(1).await.is_err());
    assert!(handle.add_module_cycle(ActiveModuleCycle::default()).await.is_err());
    assert!(handle.remove_module_cycle(1, 2).await.is_err());
    assert!(!handle.has_module_cycle(1, 2).await);
    assert!(handle.stop_non_warp_module_cycles(1).await.is_err());
    assert!(handle.set_interdiction_nullified(1, true).await.is_err());
    assert!(handle.micro_jump(1, 100.0).await.is_err());
    assert!(handle.micro_jump_field(1, 100.0, 50.0, 5).await.is_err());
    assert!(handle.is_ball_scrambled(1).await.is_err());
    assert!(handle.add_interdiction_sphere(1, DVec3::ZERO, 100.0).await.is_err());
    assert!(handle.add_mobile_warp_disruptor(1, DVec3::ZERO, 100.0).await.is_err());
    assert!(handle.apply_ecm_jam(1, 5.0).await.is_err());
    assert!(handle.apply_ecm_burst(1, 100.0, [1.0; 4], 5.0, 0.5).await.is_err());
    assert!(handle.schedule_mobile_warp_disruptor(1, 12198, DVec3::ZERO, 100.0, 5.0).await.is_err());
    assert!(handle.update_module_overload(1, 2, true).await.is_err());
    assert!(handle.start_nanite_repair(ActiveNaniteRepair { char_id: 1, ship_id: 1, module_id: 2, initial_damage_hp: 1.0, paste_total_needed: 1, paste_consumed_so_far: 1, duration_s: 1.0, elapsed_s: 0.0 }).await.is_err());
    assert!(handle.stop_nanite_repair(1, 2).await.is_err());
    assert!(handle.record_incoming_armor_damage(1, [0.0; 4]).await.is_err());

    // `try_sync_ship_ballpark_stats` returns false for unknown ball and updates baseline + SetMaxSpeed for live ship
    let ctx_sync = ServerContext::new();
    let sys_sync = ctx_sync.systems.get_or_spawn(30_000_142);
    assert!(!sys_sync.try_sync_ship_ballpark_stats(999_999, &CombatState::default()));
    let sync_ship = 9_190_501;
    let mut init_cs = make_combat_state(100.0, 200.0, 300.0, 150.0);
    init_cs.base_max_velocity = Some(250.0);
    sys_sync.try_spawn_ball_with_combat(
        make_ball(sync_ship, 587, DVec3::ZERO),
        init_cs.clone(),
    );
    let mut updated_cs = init_cs;
    updated_cs.base_max_velocity = Some(375.0);
    updated_cs.base_max_shield_hp = Some(500.0);
    assert!(sys_sync.try_sync_ship_ballpark_stats(sync_ship, &updated_cs));
    sys_sync
        .test_with_ballpark_async(move |bp| {
            assert!((bp.balls[&sync_ship].max_velocity - 375.0).abs() < 1e-6);
            assert_eq!(bp.combat_states[&sync_ship].base_max_shield_hp, Some(500.0));
        })
        .await;
}

#[tokio::test]
async fn ranked_cmd_sender_panics_when_lock_held_and_sync_registry_wrappers_respect_rank() {
    let ctx = test_ctx();
    let sys = ctx.systems.get_or_spawn(30_000_142);
    let ship_id = 9_190_601;
    sys.try_spawn_ball_with_combat(
        make_ball(ship_id, 587, DVec3::new(1_200.0, 3_400.0, -500.0)),
        make_combat_state(100.0, 100.0, 100.0, 100.0),
    );
    let ball_positions = Arc::clone(&sys.ball_positions);
    let scrambled_balls = Arc::clone(&sys.scrambled_balls);
    sys.test_with_ballpark_mut_async(move |bp| {
        bp.balls.get_mut(&ship_id).unwrap().max_velocity = 420.0;
        super::super::sync_ball_positions(bp, &ball_positions, &scrambled_balls);
    })
    .await;
    assert_eq!(
        ctx.systems.get_ball_position_sync(30_000_142, ship_id),
        Some(DVec3::new(1_200.0, 3_400.0, -500.0))
    );
    assert!(!ctx.systems.is_ball_scrambled_sync(30_000_142, ship_id));
    assert_eq!(
        ctx.systems.find_ball_position_sync(ship_id),
        Some(DVec3::new(1_200.0, 3_400.0, -500.0))
    );
    assert_eq!(ctx.systems.find_ball_system_sync(ship_id), Some(30_000_142));

    if cfg!(any(debug_assertions, feature = "lock-rank")) {
        let _reg = ctx.systems.systems.read().unwrap();
        let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = sys.cmd_sender();
        }))
        .expect_err("cmd_sender() while holding RankedRwLock must panic");
        let msg = err
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| err.downcast_ref::<&'static str>().map(|s| (*s).to_string()))
            .unwrap_or_default();
        assert!(msg.contains("lock-rank"), "unexpected panic msg: {msg}");
    }
    let _ = sys.cmd_sender();
    assert!(eve_db::lock_rank::held_lock_ranks().is_empty());

    let cw_lock: eve_db::lock_rank::RankedRwLock<(), { eve_db::lock_rank::RANK_CRIMEWATCH }> =
        eve_db::lock_rank::RankedRwLock::new(());
    if cfg!(any(debug_assertions, feature = "lock-rank")) {
        {
            let _reg = ctx.systems.systems.read().unwrap();
            let _cw = cw_lock.read().unwrap();
            let _pos = sys.ball_positions.read().unwrap();
            assert_eq!(
                eve_db::lock_rank::held_lock_ranks(),
                vec![
                    eve_db::lock_rank::RANK_SYSTEM_REGISTRY,
                    eve_db::lock_rank::RANK_CRIMEWATCH,
                    eve_db::lock_rank::RANK_LEAF,
                ]
            );
        }
        let _leaf = sys.ball_positions.read().unwrap();
        let inv = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = ctx.systems.systems.read();
        }));
        assert!(inv.is_err(), "acquiring RANK_SYSTEM_REGISTRY under RANK_LEAF must panic");
    }
    assert!(eve_db::lock_rank::held_lock_ranks().is_empty());
}

#[tokio::test]
async fn add_target_lock_immediately_clears_tethered_balls_leaf_cache() {
    let ctx = test_ctx();
    let sys = ctx.systems.get_or_spawn(30_000_142);
    let ship_id = 9_190_701;
    let target_id = 9_190_702;

    let mut ship_cs = make_combat_state(100.0, 100.0, 100.0, 100.0);
    ship_cs.is_tethered = true;
    sys.spawn_ball_with_combat(make_ball(ship_id, 587, DVec3::ZERO), ship_cs)
        .await
        .unwrap();
    sys.spawn_ball_with_combat(
        make_ball(target_id, 587, DVec3::new(5_000.0, 0.0, 0.0)),
        make_combat_state(100.0, 100.0, 100.0, 100.0),
    )
    .await
    .unwrap();
    assert!(sys.is_ball_tethered_sync(ship_id));

    sys.add_target_lock(
        ship_id,
        TargetLock {
            target_id,
            lock_time_ms: 1_000.0,
            remaining_lock_ms: 0.0,
            locked: true,
            max_range_m: Some(50_000.0),
        },
    )
    .await
    .unwrap();

    // `HF1167-P1-01`: `is_ball_tethered_sync` must immediately see false without waiting for Step.
    assert!(!sys.is_ball_tethered_sync(ship_id));
    {
        let _reg_read = ctx.systems.systems.read().unwrap();
        assert!(!sys.is_ball_tethered_sync(ship_id));
    }
    assert!(!sys
        .test_with_ballpark_async(move |bp| bp.combat_states[&ship_id].is_tethered)
        .await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn try_repair_combat_state_sync_emits_damage_event_persists_db_and_falls_back_on_full_mailbox() {
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let ship_id = 9_190_801_i64;
    let ship2_id = 9_190_802_i64;
    ctx.db.with_mut_snapshot(|snap| {
        for sid in [ship_id, ship2_id] {
            snap.items.insert(
                sid,
                make_item(sid, 587, 1, sys_id as i64, InventoryFlag::None, 1),
            );
            snap.sp6_lifecycle.ship_combat_hp.insert(
                sid,
                eve_db::PersistedCombatHp {
                    shield_hp: 400.0,
                    armor_hp: 460.0,
                    hull_hp: 450.0,
                },
            );
        }
    });
    let sys = ctx.systems.get_or_spawn(sys_id);
    for sid in [ship_id, ship2_id] {
        sys.spawn_ball_with_combat(
            make_ball(sid, 587, DVec3::ZERO),
            CombatState {
                max_shield_hp: 500.0,
                shield_hp: 400.0,
                max_armor_hp: 500.0,
                armor_hp: 460.0,
                max_structure_hp: 500.0,
                structure_hp: 450.0,
                max_capacitor: 100.0,
                capacitor: 100.0,
                ..CombatState::default()
            },
        )
        .await
        .unwrap();
    }

    // 1. Uncontended `Ok(mut bp)` emits `OnDamageStateChange` and persists updated DB HP without
    //    holding any lock rank across the DB write (`HF1167-P1-02b`).
    let _ = sys.push_set_state(ship_id).await.unwrap();
    let _ = sys.drain_observer_updates(ship_id).await.unwrap();
    assert_eq!(
        sys.try_repair_combat_state_sync(ship_id, 50.0, 40.0, 0.0),
        crate::system_actor::TryRepairCombatOutcome::Applied
    );
    assert!(eve_db::lock_rank::held_lock_ranks().is_empty());

    let (_tick, events, _pyrep) = sys.drain_observer_updates(ship_id).await.unwrap();
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            DestinyEvent::OnDamageStateChange {
                ball_id,
                shield_ratio,
                armor_ratio,
                structure_ratio,
            } if *ball_id == ship_id
                && (*shield_ratio - 0.8).abs() < 1e-6
                && (*armor_ratio - 1.0).abs() < 1e-6
                && (*structure_ratio - 1.0).abs() < 1e-6
        )),
        "expected OnDamageStateChange for repaired ship, got {events:?}"
    );
    let persisted = ctx.db.with_snapshot(|snap| snap.sp6_lifecycle.ship_combat_hp.get(&ship_id).copied());
    assert_eq!(
        persisted,
        Some(eve_db::PersistedCombatHp {
            shield_hp: 400.0,
            armor_hp: 500.0,
            hull_hp: 500.0,
        })
    );

    // 2. Contended actor loop + full 256-slot actor mailbox returns `NeedsAsyncFallback`
    //    and subsequent `repair_combat_state(...).await` applies + persists DB cleanly.
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let sys_bg = sys.clone();
    let bg = std::thread::spawn(move || {
        sys_bg.test_with_actor_state(move |_| {
            held_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
    });
    held_rx.recv().unwrap();

    // Actor is now blocked inside `TestAccess`; fill the 256-slot mpsc buffer until `try_send`
    // stably hits `Full`.
    let mut dummy_replies = Vec::new();
    let mut hit_full = false;
    for _ in 0..512 {
        let (tx, rx) = tokio::sync::oneshot::channel();
        match sys.cmd_sender().try_send(SystemCommand::SetSpeedFraction {
            ball_id: ship2_id,
            fraction: 0.25,
            reply: tx,
        }) {
            Ok(()) => dummy_replies.push(rx),
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                if matches!(
                    sys.cmd_sender().try_reserve(),
                    Err(tokio::sync::mpsc::error::TrySendError::Full(_))
                ) {
                    hit_full = true;
                    break;
                }
            }
            Err(err) => panic!("unexpected try_send error: {err:?}"),
        }
    }
    let outcome = hit_full.then(|| sys.try_repair_combat_state_sync(ship2_id, 50.0, 40.0, 0.0));

    release_tx.send(()).unwrap();
    bg.join().unwrap();

    assert!(hit_full, "mailbox must stably hit Full while actor is blocked inside TestAccess");
    assert_eq!(
        outcome,
        Some(crate::system_actor::TryRepairCombatOutcome::NeedsAsyncFallback)
    );

    let updated = sys
        .repair_combat_state(ship2_id, 50.0, 40.0, 0.0)
        .await
        .unwrap()
        .expect("ship2 should exist");
    assert!((updated.structure_hp - 500.0).abs() < 1e-6);
    assert!((updated.armor_hp - 500.0).abs() < 1e-6);
    assert!((updated.shield_hp - 400.0).abs() < 1e-6);
    let persisted2 = ctx.db.with_snapshot(|snap| snap.sp6_lifecycle.ship_combat_hp.get(&ship2_id).copied());
    assert_eq!(
        persisted2,
        Some(eve_db::PersistedCombatHp {
            shield_hp: 400.0,
            armor_hp: 500.0,
            hull_hp: 500.0,
        })
    );
}

fn seed_test_ship_in_sys(db: &WorldRepository, sys_id: u32, char_id: i64, ship_id: i64) {
    db.with_mut_snapshot(|snap| {
        snap.items.insert(ship_id, make_item(ship_id, 606, char_id, i64::from(sys_id), InventoryFlag::None, 1));
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = ship_id;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
        }
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn world_repository_writer_hold_does_not_block_system_actor_movement_locks_or_step() {
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let sys = ctx.systems.get_or_spawn(sys_id);
    let (ship_id, target_id) = (777_001_001_i64, 777_001_002_i64);
    seed_test_ship_in_sys(&ctx.db, sys_id, 90_000_001, ship_id);
    let mut stationary_ship = make_ball(ship_id, 606, DVec3::new(1_000.0, 2_000.0, 3_000.0));
    stationary_ship.velocity = DVec3::ZERO;
    stationary_ship.speed_fraction = 0.0;
    stationary_ship.mode = MovementMode::Stop;
    sys.spawn_ball_with_meta(
        stationary_ship,
        make_combat_state(500.0, 500.0, 500.0, 200.0),
        SlimItemMeta { group_id: 25, category_id: 6, owner_id: 90_000_001, ..Default::default() },
    ).await.unwrap();
    sys.spawn_ball_with_combat(
        make_ball(target_id, 606, DVec3::new(5_000.0, 2_000.0, 3_000.0)),
        make_combat_state(500.0, 500.0, 500.0, 200.0),
    ).await.unwrap();

    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let db_hold = Arc::clone(&ctx.db);
    let writer_thread = std::thread::spawn(move || {
        db_hold.with_mut_snapshot(|_| {
            held_tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(1_500));
        });
    });
    held_rx.recv().unwrap();

    let new_pos = DVec3::new(12_345.0, 67_890.0, 11_111.0);
    let op_start = std::time::Instant::now();
    let _ = sys.ask_step_tick_only(1.0).await.unwrap();
    let _ = sys.set_speed_fraction(ship_id, 0.5).await.unwrap();
    sys.add_target_lock(ship_id, TargetLock {
        target_id, lock_time_ms: 1000.0, remaining_lock_ms: 0.0, locked: true, max_range_m: Some(50_000.0),
    }).await.unwrap();
    let set_pos_task = tokio::spawn({ let s = sys.clone(); async move { s.set_ball_position(ship_id, new_pos).await } });
    let mem_deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(500);
    let mut mem_updated = false;
    while tokio::time::Instant::now() < mem_deadline {
        if sys.get_ball_position_sync(ship_id) == Some(new_pos) { mem_updated = true; break; }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(mem_updated, "set_ball_position must update actor ballpark memory promptly while DB writer is held");
    let op_elapsed = op_start.elapsed();
    assert!(op_elapsed < std::time::Duration::from_millis(750), "SystemActor blocked on 1.5s writer hold: {op_elapsed:?}");
    assert_eq!(sys.get_target_locks(ship_id).await.unwrap().len(), 1);
    assert!(!set_pos_task.is_finished(), "SetBallPosition reply must wait until DB commit after writer release (W4)");

    writer_thread.join().unwrap();
    assert!(set_pos_task.await.unwrap());
    assert_eq!(ctx.db.with_snapshot(|s| s.item_positions.get(&ship_id).copied()), Some([new_pos.x, new_pos.y, new_pos.z]));
}

#[test]
fn bf2_ship_combat_hp_batch_preserves_command_order_coalesces_duplicates_and_checks_system() {
    use super::super::post_unlock::{execute_post_unlock_ops, CombatHpDbUpdate, PostUnlockOps};

    let ctx = test_ctx();
    let (sys_a, sys_b, ship_id, char_id) = (30_000_142_u32, 30_000_144_u32, 777_002_001_i64, 90_000_001_i64);
    seed_test_ship_in_sys(&ctx.db, sys_a, char_id, ship_id);
    let hp_upd = |ball_id, cs, req| CombatHpDbUpdate {
        ball_id, combat_state: cs, expected_system: Some(sys_a), require_persisted_entity: req,
    };

    // 1. Command ordering: [HealCombatState(req=false, cap=100), SetCapacitor(req=true, cap=25)] -> cap=25.0.
    let mut cs_heal = make_combat_state(500.0, 500.0, 500.0, 100.0);
    cs_heal.capacitor = 100.0;
    let mut cs_cap25 = cs_heal.clone();
    cs_cap25.capacitor = 25.0;
    let mut ops_order = PostUnlockOps::default();
    ops_order.push_ship_combat_hp(hp_upd(ship_id, cs_heal.clone(), false));
    ops_order.push_ship_combat_hp(hp_upd(ship_id, cs_cap25, true));
    let _ = execute_post_unlock_ops(Some(&ctx.db), None, ops_order, None, None);
    let cap_meta = ctx.db.with_snapshot(|s| s.sp6_lifecycle.ship_combat_hp.get(&(-ship_id)).copied())
        .expect("capacitor meta should persist for cap < max_cap");
    assert!((cap_meta.shield_hp - 26.0).abs() < 1e-6);

    // 2. Duplicate ball_id coalescing: [100 -> 50 -> 100] converges to 100 (meta cleared), not 50.
    let mut cs_80 = cs_heal.clone();
    cs_80.capacitor = 80.0;
    let mut ops_seed = PostUnlockOps::default();
    ops_seed.push_ship_combat_hp(hp_upd(ship_id, cs_80, true));
    let _ = execute_post_unlock_ops(Some(&ctx.db), None, ops_seed, None, None);
    let mut cs_50 = cs_heal.clone();
    cs_50.capacitor = 50.0;
    let mut ops_dup = PostUnlockOps::default();
    ops_dup.push_ship_combat_hp(hp_upd(ship_id, cs_heal.clone(), true));
    ops_dup.push_ship_combat_hp(hp_upd(ship_id, cs_50, true));
    ops_dup.push_ship_combat_hp(hp_upd(ship_id, cs_heal.clone(), false));
    let _ = execute_post_unlock_ops(Some(&ctx.db), None, ops_dup, None, None);
    assert!(ctx.db.with_snapshot(|s| s.sp6_lifecycle.ship_combat_hp.get(&(-ship_id)).copied()).is_none());

    // 3. Cross-system stale write check: move ship to sys_b -> sys_a Heal update is ignored.
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.get_mut(&ship_id).unwrap().location_id = i64::from(sys_b);
        snap.characters.get_mut(&char_id).unwrap().solar_system_id = sys_b;
        snap.sp6_lifecycle.ship_combat_hp.insert(
            ship_id, crate::sp6_lifecycle::PersistedCombatHp { shield_hp: 10.0, armor_hp: 20.0, hull_hp: 30.0 },
        );
    });
    let mut stale_heal = PostUnlockOps::default();
    stale_heal.push_ship_combat_hp(hp_upd(ship_id, cs_heal, false));
    let _ = execute_post_unlock_ops(Some(&ctx.db), None, stale_heal, None, None);
    let persisted = ctx.db.with_snapshot(|s| s.sp6_lifecycle.ship_combat_hp.get(&ship_id).copied()).unwrap();
    assert!((persisted.shield_hp - 10.0).abs() < 1e-6, "stale sys_a update overwrote sys_b: {persisted:?}");

    // 4. Ordered execution (W5) on unpersisted synthetic ball: req=false applies, req=true rejected.
    let unpersisted_ball = 999_888_777_i64;
    let mut cs_u_heal = make_combat_state(400.0, 400.0, 400.0, 100.0);
    cs_u_heal.shield_hp = 350.0;
    let mut cs_u_cap = cs_u_heal.clone();
    cs_u_cap.capacitor = 25.0;
    let mut ops_u = PostUnlockOps::default();
    ops_u.push_ship_combat_hp(hp_upd(unpersisted_ball, cs_u_heal, false));
    ops_u.push_ship_combat_hp(hp_upd(unpersisted_ball, cs_u_cap.clone(), true));
    let _ = execute_post_unlock_ops(Some(&ctx.db), None, ops_u, None, None);
    let p_u = ctx.db.with_snapshot(|s| s.sp6_lifecycle.ship_combat_hp.get(&unpersisted_ball).copied()).unwrap();
    assert!((p_u.shield_hp - 350.0).abs() < 1e-6);
    assert!(ctx.db.with_snapshot(|s| s.sp6_lifecycle.ship_combat_hp.get(&(-unpersisted_ball)).copied()).is_none());
    let mut ops_u2 = PostUnlockOps::default();
    ops_u2.push_ship_combat_hp(hp_upd(unpersisted_ball, cs_u_cap, false));
    let _ = execute_post_unlock_ops(Some(&ctx.db), None, ops_u2, None, None);
    let p_cap = ctx.db.with_snapshot(|s| s.sp6_lifecycle.ship_combat_hp.get(&(-unpersisted_ball)).copied()).unwrap();
    assert!((p_cap.shield_hp - 26.0).abs() < 1e-6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bf3_empty_ops_db_reply_waits_behind_earlier_post_unlock_write_fifo() {
    let ctx = test_ctx();
    let sys = ctx.systems.get_or_spawn(30_000_142_u32);
    let ast_id = 777_003_001_i64;
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let db_hold = Arc::clone(&ctx.db);
    let writer_thread = std::thread::spawn(move || {
        db_hold.with_mut_snapshot(|_| { held_tx.send(()).unwrap(); let _ = release_rx.recv(); });
    });
    held_rx.recv().unwrap();

    let ast = AsteroidState {
        asteroid_id: ast_id, belt_id: 40_000_001, type_id: 1230, initial_units: 500, remaining_units: 500,
        unit_volume: 0.1, depleted: false, respawn_at_tick: None,
    };
    let ball = make_ball(ast_id, 1230, DVec3::new(100.0, 0.0, 0.0));
    let fut1 = sys.spawn_asteroid(ast.clone(), ball.clone());
    let fut2 = sys.spawn_asteroid(ast, ball);
    tokio::pin!(fut1);
    tokio::pin!(fut2);
    assert!(tokio::time::timeout(std::time::Duration::from_millis(80), &mut fut2).await.is_err());

    let _ = release_tx.send(());
    writer_thread.join().unwrap();
    assert!(fut2.await.is_ok());
    assert!(ctx.db.with_snapshot(|s| s.asteroids.contains_key(&ast_id)));
    assert!(fut1.await.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bf3_force_decloak_awaits_orphaned_db_cloak_cleanup_and_skips_deact_hook_under_world_lock() {
    use super::super::post_unlock::{
        execute_post_unlock_ops, DeferredDeactivationHookOp, PostUnlockIntent, PostUnlockOps,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let sys = ctx.systems.get_or_spawn(sys_id);
    sys.test_with_actor_state_mut_async(|st| st.sde_opt = None).await;
    let (ship_id, mod_id, char_id) = (777_004_001_i64, 777_004_002_i64, 90_000_001_i64);

    let hook_hits = Arc::new(AtomicUsize::new(0));
    let hook_hits_cb = Arc::clone(&hook_hits);
    *sys.module_deactivation_hook.write().unwrap() = Some(Arc::new(move |_sid, _cid, _cyc| {
        std::thread::sleep(std::time::Duration::from_millis(20));
        hook_hits_cb.fetch_add(1, Ordering::SeqCst);
    }));
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(ship_id, make_item(ship_id, 606, char_id, i64::from(sys_id), InventoryFlag::None, 1));
        snap.items.insert(mod_id, make_item(mod_id, 11578, char_id, ship_id, InventoryFlag::HiSlot0, 1));
        snap.module_active_states.insert(mod_id);
    });
    let mut cs = make_combat_state(500.0, 500.0, 500.0, 200.0);
    cs.is_cloaked = true;
    cs.is_covert_cloak = true;
    sys.spawn_ball_with_meta(
        make_ball(ship_id, 606, DVec3::ZERO), cs,
        SlimItemMeta { group_id: 25, category_id: 6, owner_id: char_id, char_id: Some(char_id), is_cloaked: true, ..Default::default() },
    ).await.unwrap();

    sys.force_decloak(ship_id, Some(char_id), super::super::ProtectionBreakReason::ModuleActivation, 1_000).await.unwrap();
    assert!(ctx.db.with_snapshot(|s| !s.module_active_states.contains(&mod_id)));
    assert_eq!(hook_hits.load(Ordering::SeqCst), 1);

    let unsafe_hook_hits = Arc::new(AtomicUsize::new(0));
    let unsafe_hook_cb = Arc::clone(&unsafe_hook_hits);
    let unsafe_hook: super::super::ModuleDeactivationHook = Arc::new(move |_, _, _| { unsafe_hook_cb.fetch_add(1, Ordering::SeqCst); });
    let mut unsafe_ops = PostUnlockOps::default();
    unsafe_ops.push(PostUnlockIntent::DeactivationHook(DeferredDeactivationHookOp {
        solar_system_id: sys_id, char_id: Some(char_id), fallback_owner_id: Some(char_id),
        cycle: ActiveModuleCycle { ship_id, module_id: mod_id, ..Default::default() },
    }));
    ctx.db.with_mut_snapshot(|_| { let _ = execute_post_unlock_ops(Some(&ctx.db), None, unsafe_ops, Some(&unsafe_hook), None); });
    assert_eq!(unsafe_hook_hits.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bf3_cancel_ship_nanite_repairs_under_leaf_lock_enqueues_instead_of_dropping() {
    let ctx = test_ctx();
    let sys = ctx.systems.get_or_spawn(30_000_142_u32);
    let (ship_id, mod_id, char_id) = (777_005_001_i64, 777_005_002_i64, 90_000_001_i64);
    ctx.db.with_mut_snapshot(|snap| {
        let mut m = make_item(mod_id, 2048, char_id, ship_id, InventoryFlag::LoSlot0, 1);
        m.dynamic_attributes.insert(eve_sde::attr_ids::DAMAGE, 120.0);
        snap.items.insert(mod_id, m);
    });
    sys.test_with_actor_state_mut_async(move |st| {
        st.active_nanite_repairs.push(ActiveNaniteRepair {
            ship_id, char_id, module_id: mod_id, initial_damage_hp: 40.0, duration_s: 10.0,
            elapsed_s: 0.0, paste_total_needed: 5, paste_consumed_so_far: 5,
        });
    })
    .await;
    let leaf_lock: eve_db::lock_rank::RankedRwLock<(), { eve_db::lock_rank::RANK_LEAF }> = eve_db::lock_rank::RankedRwLock::new(());
    let leaf_guard = leaf_lock.write().unwrap();
    sys.cancel_ship_nanite_repairs_sync(ship_id, true);
    drop(leaf_guard);

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut updated_dmg = None;
    while tokio::time::Instant::now() < deadline {
        updated_dmg = ctx.db.with_snapshot(|s| s.items.get(&mod_id).and_then(|it| it.dynamic_attributes.get(&eve_sde::attr_ids::DAMAGE).copied()));
        if updated_dmg.is_some_and(|v| (v - 40.0).abs() < 1e-6) { break; }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(updated_dmg.is_some_and(|v| (v - 40.0).abs() < 1e-6), "got {updated_dmg:?}");
}

#[test]
fn p2_2_execute_post_unlock_ops_enforces_rank_and_world_inner_guard() {
    use super::super::post_unlock::{execute_post_unlock_ops, PostUnlockIntent, PostUnlockOps};
    let ctx = test_ctx();
    let world_lock: eve_db::lock_rank::RankedRwLock<(), { eve_db::lock_rank::RANK_WORLD_INNER }> =
        eve_db::lock_rank::RankedRwLock::new(());
    let mut ops = PostUnlockOps::default();
    ops.push(PostUnlockIntent::ItemPosition {
        ball_id: 777_006_001,
        pos: [10.0, 20.0, 30.0],
        solar_system_id: 30_000_142,
        space_entry_epoch: None,
    });
    let emitted = {
        let _world = world_lock.read().unwrap();
        execute_post_unlock_ops(Some(&ctx.db), None, ops, None, None)
    };
    assert!(emitted.is_empty());
    assert_eq!(
        ctx.db.with_snapshot(|s| s.item_positions.get(&777_006_001).copied()),
        None,
        "execute_post_unlock_ops must skip DB commit cleanly when RANK_WORLD_INNER is held"
    );

    let leaf_lock: eve_db::lock_rank::RankedRwLock<(), { eve_db::lock_rank::RANK_LEAF }> =
        eve_db::lock_rank::RankedRwLock::new(());
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _leaf = leaf_lock.read().unwrap();
        let _ = ctx
            .db
            .tx("p2_2_leaf_inversion", |_| Ok::<_, eve_db::TxError>(()));
    }));
    assert!(res.is_err(), "WorldRepository::tx under RANK_LEAF must still panic via lock_rank");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_1342_4c_sync_writers_concurrent_mailbox_and_view_publish_multi_thread() {
    let ctx = test_ctx();
    let sys = ctx.systems.get_or_spawn(30_000_142);

    let (char_id, ship_a, ship_b, ship_warp, ship_rm, mod_cyc, mod_ext) = (
        90_000_001_i64,
        799_001_i64,
        799_002_i64,
        799_003_i64,
        799_004_i64,
        799_101_i64,
        799_102_i64,
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(mod_cyc, make_item(mod_cyc, 2048, char_id, ship_a, InventoryFlag::LoSlot0, 1));
    });

    let mut ball_a = make_ball(ship_a, 587, DVec3::new(100.0, 0.0, 0.0));
    ball_a.velocity = DVec3::ZERO;
    ball_a.mode = MovementMode::Stop;
    sys.try_spawn_ball_with_meta(
        ball_a,
        make_combat_state(100.0, 100.0, 100.0, 100.0),
        SlimItemMeta { char_id: Some(char_id), ..Default::default() },
    );
    let warp_origin = DVec3::new(1_000.0, 0.0, 0.0);
    let warp_dest = DVec3::new(100_000.0, 0.0, 0.0);
    let mut warp_ball = make_ball(ship_warp, 587, warp_origin);
    warp_ball.mode = MovementMode::Warp {
        origin: warp_origin,
        destination: warp_dest,
        warp_speed_au_s: 3.0,
        total_distance: DVec3::distance(warp_origin, warp_dest),
        phase: eve_destiny::WarpPhase::Accelerating,
        elapsed_warp_time: 0.0,
    };
    sys.try_spawn_ball_with_combat(warp_ball, make_combat_state(100.0, 100.0, 100.0, 100.0));
    sys.track_player_or_fleet_warp(ship_warp, char_id);
    sys.try_spawn_ball_with_combat(make_ball(ship_rm, 587, DVec3::ZERO), make_combat_state(50.0, 50.0, 50.0, 50.0));
    sys.add_module_cycle(ActiveModuleCycle {
        ship_id: ship_a,
        module_id: mod_cyc,
        module_type_id: 2048,
        owner_char_id: Some(char_id),
        duration_s: 10.0,
        repeat: 1,
        ..Default::default()
    })
    .await
    .unwrap();
    sys.register_external_active_module_sync(ship_a, mod_ext);
    assert!(sys.view().has_active_module(ship_a));

    let local_scram = 3_i32;
    let new_pos = DVec3::new(5_000.0, 6_000.0, 7_000.0);
    let (h1, h2, h3, h4, h5, h6, h7, h8, h9, h10) = (
        sys.clone(), sys.clone(), sys.clone(), sys.clone(), sys.clone(),
        sys.clone(), sys.clone(), sys.clone(), sys.clone(), sys.clone(),
    );
    let (r1, r2, r3, r4, r5, r6, r7, r8, r9, r10) = tokio::join!(
        tokio::task::spawn_blocking(move || h1.try_set_ball_position(ship_a, new_pos)),
        tokio::task::spawn_blocking(move || {
            let ok = h2.try_update_combat_state(ship_a, move |cs| {
                cs.warp_scramble_strength = local_scram;
            });
            assert!(ok);
        }),
        tokio::task::spawn_blocking(move || {
            h3.try_spawn_ball_with_combat(
                make_ball(ship_b, 587, DVec3::new(200.0, 0.0, 0.0)),
                make_combat_state(80.0, 80.0, 80.0, 80.0),
            );
            assert!(h3.get_ball_position_sync(ship_b).is_some());
        }),
        tokio::task::spawn_blocking(move || {
            h4.try_remove_ball(ship_rm);
            assert!(h4.view().ball(ship_rm).is_none());
        }),
        tokio::task::spawn_blocking(move || {
            assert!(h5.try_emit_destiny_event(
                ship_a,
                DestinyEvent::SetSpeedFraction { ball_id: ship_a, fraction: 0.4 },
            ));
        }),
        tokio::task::spawn_blocking(move || {
            let res = h6.finish_warp_for_dock(ship_warp, Some(DVec3::new(99_000.0, 0.0, 0.0)));
            assert!(res.is_ok());
            assert!(!h6.is_active_warp(ship_warp));
        }),
        tokio::task::spawn_blocking(move || {
            let _ = h7.flush_dirty_condition_checkpoint_sync();
        }),
        tokio::task::spawn_blocking(move || {
            let tick = h8.try_step_full_tick(1.0);
            assert_eq!(h8.view().current_tick, tick);
        }),
        tokio::task::spawn_blocking(move || {
            h9.try_remove_module_cycle(ship_a, mod_cyc);
            assert!(!h9.has_active_module_cycle_sync(ship_a, mod_cyc));
        }),
        tokio::task::spawn_blocking(move || {
            assert!(h10.unregister_external_active_module_sync(ship_a, mod_ext));
        }),
    );
    for r in [r1, r2, r3, r4, r5, r6, r7, r8, r9, r10] {
        r.unwrap();
    }
    assert_eq!(sys.view().ball(ship_a).map(|b| b.position), Some(new_pos));
    assert!(!sys.has_active_modules_or_cloak_sync(ship_a));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_1342_4c_rt101_try_remove_ball_for_db_mailbox_and_lifetime_isolation() {
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let h = ctx.systems.get_or_spawn(sys_id);
    assert_eq!(
        h.strong_handle_count(),
        3,
        "DbBallparkRegistry must never bump handle_ref_token strong count above 3"
    );

    let (b1, b2, ext_mod) = (799_201_i64, 799_202_i64, 799_203_i64);
    for bid in [b1, b2] {
        let mut cs = make_combat_state(100.0, 100.0, 100.0, 100.0);
        cs.apply_jump_cloak_and_invuln_timers(45);
        h.spawn_ball_with_meta(
            make_ball(bid, 587, DVec3::new(50.0, 0.0, 0.0)),
            cs,
            SlimItemMeta { char_id: Some(90_000_001), is_cloaked: true, ..Default::default() },
        )
        .await
        .unwrap();
    }
    h.register_external_active_module_sync(b1, ext_mod);
    assert!(h.view().has_active_module(b1));
    assert!(h.get_protection_snapshot(b1).await.unwrap().is_some());

    // Unlocked call goes through mailbox synchronously and cleans view/protection/active-module state.
    try_remove_ball_for_db(&ctx.db, sys_id, b1);
    assert!(h.view().ball(b1).is_none());
    assert!(!h.view().has_active_module(b1));
    assert!(!h.active_module_ships.read().unwrap().contains(&b1));
    assert!(h.get_protection_snapshot(b1).await.unwrap().is_none());

    // Held-lock call enqueues through mailbox without rank violation or deadlock.
    {
        let reg_lock = eve_db::lock_rank::RankedRwLock::<(), { eve_db::lock_rank::RANK_SYSTEM_REGISTRY }>::new(());
        let _reg_guard = reg_lock.write().unwrap();
        let cw_lock = eve_db::lock_rank::RankedRwLock::<(), { eve_db::lock_rank::RANK_CRIMEWATCH }>::new(());
        let _cw_guard = cw_lock.write().unwrap();
        let world_lock = eve_db::lock_rank::RankedRwLock::<(), { eve_db::lock_rank::RANK_WORLD_INNER }>::new(());
        let _world_guard = world_lock.write().unwrap();
        try_remove_ball_for_db(&ctx.db, sys_id, b2);
    }
    assert!(h.get_ball_snapshot(b2).await.unwrap().is_none());
    assert!(h.get_protection_snapshot(b2).await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_1342_4c_f01_bool_dispatchers_never_fabricate_true() {
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let h = ctx.systems.get_or_spawn(sys_id);
    let (ship_a, ship_b, missing_ball, missing_mod) = (799_301_i64, 799_302_i64, 799_399_i64, 799_400_i64);
    h.try_spawn_ball_with_combat(make_ball(ship_a, 587, DVec3::ZERO), make_combat_state(50.0, 50.0, 50.0, 50.0));
    h.register_external_active_module_sync(ship_a, 888_001);

    let mut seeded = h.snapshot_warp_state_for_test();
    seeded.pending_warp_finished.insert(ship_a);
    h.restore_warp_state_for_test(seeded);
    assert!(h.view().pending_warp_finished.contains(&ship_a));

    // Held lock: no boolean dispatcher or confirmed mutation may fabricate `true` / `Ok` / `Some`
    // for either existing or non-existent entities.
    {
        let leaf = eve_db::lock_rank::RankedRwLock::<(), { eve_db::lock_rank::RANK_LEAF }>::new(());
        let _guard = leaf.write().unwrap();
        assert!(!h.consume_warp_finished(ship_a));
        assert!(!h.try_handoff_in_space_observer(ship_a, ship_b, &[ship_b]));
        assert!(!h.try_handoff_in_space_observer(missing_ball, ship_b, &[ship_b]));
        assert!(!h.try_update_combat_state(ship_a, |_| {}));
        assert!(!h.try_update_combat_state(missing_ball, |_| {}));
        assert!(!h.try_recompute_combat_attributes(ship_a, |_| {}));
        assert!(!h.try_recompute_combat_attributes(missing_ball, |_| {}));
        assert!(!h.try_sync_ship_ballpark_stats(ship_a, &make_combat_state(10.0, 10.0, 10.0, 10.0)));
        assert!(!h.try_sync_ship_ballpark_stats(missing_ball, &make_combat_state(10.0, 10.0, 10.0, 10.0)));
        assert!(!h.try_push_set_state(ship_a));
        assert!(!h.try_push_set_state(missing_ball));
        assert!(!h.unregister_external_active_module_sync(ship_a, 888_001));
        assert!(!h.unregister_external_active_module_sync(ship_a, missing_mod));
        assert!(!h.try_emit_destiny_event(ship_a, DestinyEvent::Stop { ball_id: ship_a }));
        assert!(!h.try_emit_destiny_event(missing_ball, DestinyEvent::Stop { ball_id: missing_ball }));
        assert_eq!(h.try_apply_direct_combat_damage(ship_a, 10.0), None);
        assert_eq!(h.try_apply_direct_combat_damage(missing_ball, 10.0), None);
        assert!(h.flush_module_ewar_sync(ship_a, 888_001, false).is_err());
    }
    assert!(h.view().pending_warp_finished.contains(&ship_a));
    assert!(h.is_module_active_sync(ship_a, 888_001));
    assert!(h.consume_warp_finished(ship_a));
    assert!(!h.consume_warp_finished(ship_a));

    // Live actor (unlocked): non-existent ball/module always returns `false` / `None`.
    assert!(!h.try_handoff_in_space_observer(missing_ball, ship_b, &[ship_b]));
    assert!(!h.try_update_combat_state(missing_ball, |_| {}));
    assert!(!h.try_recompute_combat_attributes(missing_ball, |_| {}));
    assert!(!h.try_sync_ship_ballpark_stats(missing_ball, &make_combat_state(10.0, 10.0, 10.0, 10.0)));
    assert!(!h.try_push_set_state(missing_ball));
    assert!(!h.unregister_external_active_module_sync(ship_a, missing_mod));
    assert!(!h.try_emit_destiny_event(missing_ball, DestinyEvent::Stop { ball_id: missing_ball }));
    assert_eq!(h.try_apply_direct_combat_damage(missing_ball, 10.0), None);

    // Stopped/closed actor: never fabricate `true` / `Some` / `Ok`.
    assert!(ctx.systems.stop_system(sys_id).await);
    assert!(!h.consume_warp_finished(ship_a));
    assert!(!h.try_handoff_in_space_observer(ship_a, ship_b, &[ship_b]));
    assert!(!h.try_update_combat_state(ship_a, |_| {}));
    assert!(!h.try_recompute_combat_attributes(ship_a, |_| {}));
    assert!(!h.try_sync_ship_ballpark_stats(ship_a, &make_combat_state(10.0, 10.0, 10.0, 10.0)));
    assert!(!h.try_push_set_state(ship_a));
    assert!(!h.unregister_external_active_module_sync(ship_a, 888_001));
    assert!(!h.try_emit_destiny_event(ship_a, DestinyEvent::Stop { ball_id: ship_a }));
    assert_eq!(h.try_apply_direct_combat_damage(ship_a, 10.0), None);
    assert!(h.flush_module_ewar_sync(ship_a, 888_001, false).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_1342_4c_f02_closed_post_unlock_deact_hook_guards_actor_flush_thread() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let (char_id, ship_id, alive_ship_id, target_id, module_id) =
        (90_000_302_i64, 799_311_i64, 799_314_i64, 799_312_i64, 799_313_i64);
    let h = ctx.systems.get_or_spawn(sys_id);
    h.try_spawn_ball_with_meta(
        make_ball(ship_id, 587, DVec3::ZERO),
        make_combat_state(100.0, 100.0, 100.0, 100.0),
        SlimItemMeta { char_id: Some(char_id), ..Default::default() },
    );
    h.try_spawn_ball_with_combat(
        make_ball(alive_ship_id, 587, DVec3::new(100.0, 0.0, 0.0)),
        make_combat_state(100.0, 100.0, 100.0, 100.0),
    );
    h.record_active_ewar_start_sync(ship_id, module_id, target_id, "web").unwrap();
    h.add_module_cycle(ActiveModuleCycle {
        ship_id,
        module_id,
        module_type_id: 1978,
        owner_char_id: Some(char_id),
        duration_s: 10.0,
        repeat: 1,
        ..Default::default()
    })
    .await
    .unwrap();

    let actor_tid = Arc::new(std::sync::OnceLock::new());
    let actor_tid_cap = Arc::clone(&actor_tid);
    assert!(h.try_update_combat_state(alive_ship_id, move |_| {
        let _ = actor_tid_cap.set(std::thread::current().id());
    }));

    let hook_done = Arc::new(AtomicBool::new(false));
    let flush_thread_ok = Arc::new(AtomicBool::new(false));
    let ewar_ok = Arc::new(AtomicBool::new(false));
    let ewar_view_cleared_immediately = Arc::new(AtomicBool::new(false));
    let second_ewar_empty = Arc::new(AtomicBool::new(false));
    let removed_destiny_false = Arc::new(AtomicBool::new(false));
    let alive_destiny_true_and_visible = Arc::new(AtomicBool::new(false));
    let (hd, ftok, eok, evc, see, rdf, adtv, h_hook, actor_tid_hook) = (
        Arc::clone(&hook_done),
        Arc::clone(&flush_thread_ok),
        Arc::clone(&ewar_ok),
        Arc::clone(&ewar_view_cleared_immediately),
        Arc::clone(&second_ewar_empty),
        Arc::clone(&removed_destiny_false),
        Arc::clone(&alive_destiny_true_and_visible),
        h.clone(),
        Arc::clone(&actor_tid),
    );
    ctx.systems.set_module_deactivation_hook(Arc::new(move |_sid, _cid, _cyc| {
        let cur_tid = std::thread::current().id();
        let on_fallback = h_hook.is_on_post_unlock_fallback_thread()
            && std::thread::current()
                .name()
                .is_some_and(|n| n.starts_with("post-unlock-fallback-"))
            && tokio::runtime::Handle::try_current().is_err()
            && actor_tid_hook.get() != Some(&cur_tid);
        ftok.store(on_fallback, Ordering::Release);
        if let Ok(snap) = h_hook.flush_module_ewar_sync(ship_id, module_id, false) {
            if !snap.started_targets.is_empty() {
                eok.store(true, Ordering::Release);
            }
        }
        evc.store(
            !h_hook.view().ewar.active_ewar_starts.contains_key(&(ship_id, module_id)),
            Ordering::Release,
        );
        if let Ok(snap2) = h_hook.flush_module_ewar_sync(ship_id, module_id, false) {
            see.store(snap2.started_targets.is_empty() && snap2.projected_targets.is_empty(), Ordering::Release);
        }
        rdf.store(!h_hook.try_emit_destiny_event(ship_id, DestinyEvent::Stop { ball_id: ship_id }), Ordering::Release);
        let ok_alive = h_hook.try_emit_destiny_event(
            alive_ship_id,
            DestinyEvent::SetSpeedFraction { ball_id: alive_ship_id, fraction: 0.25 },
        );
        let speed_now = h_hook.view().ball(alive_ship_id).map(|b| b.speed_fraction).unwrap_or(-1.0);
        adtv.store(ok_alive && (speed_now - 0.25).abs() < 1e-6, Ordering::Release);
        hd.store(true, Ordering::Release);
    }));

    let _ = h
        .post_unlock_tx
        .send(crate::system_actor::post_unlock::PostUnlockMsg::Shutdown);
    for _ in 0..100 {
        if h.post_unlock_tx.is_closed() { break; }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(h.post_unlock_tx.is_closed());

    let started = std::time::Instant::now();
    h.try_remove_ball(ship_id);
    assert!(started.elapsed() < std::time::Duration::from_secs(2), "off-actor fallback hook must not self-deadlock");
    assert!(hook_done.load(Ordering::Acquire));
    assert!(flush_thread_ok.load(Ordering::Acquire));
    assert!(ewar_ok.load(Ordering::Acquire));
    assert!(ewar_view_cleared_immediately.load(Ordering::Acquire));
    assert!(second_ewar_empty.load(Ordering::Acquire));
    assert!(removed_destiny_false.load(Ordering::Acquire));
    assert!(alive_destiny_true_and_visible.load(Ordering::Acquire));
    assert!(!h.is_on_post_unlock_callback_thread());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_1342_4c_f03_dropped_reply_returns_full_or_closed_and_f04_mutator_safety() {
    use std::sync::atomic::Ordering;
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let h = ctx.systems.get_or_spawn(sys_id);
    let ship_id = 799_321_i64;
    let mut cs = make_combat_state(100.0, 100.0, 100.0, 100.0);
    cs.shield_hp = 50.0;
    h.try_spawn_ball_with_combat(make_ball(ship_id, 587, DVec3::ZERO), cs);

    // F-03: actor panic drops reply sender without timing out -> FullOrClosed / NeedsAsyncFallback / false.
    h.panic_next_command_for_test.store(true, Ordering::SeqCst);
    assert_eq!(
        h.try_repair_combat_state_sync(ship_id, 0.0, 0.0, 25.0),
        crate::system_actor::TryRepairCombatOutcome::NeedsAsyncFallback
    );
    h.panic_next_command_for_test.store(true, Ordering::SeqCst);
    assert!(!h.try_emit_destiny_event(ship_id, DestinyEvent::Stop { ball_id: ship_id }));

    // F-04: held lock returns false without rank panic or silent mutation; unlocked mutates cleanly;
    // closure panic returns false without stalling the actor; direct combat damage returns confirmed Some(dead).
    {
        let leaf = eve_db::lock_rank::RankedRwLock::<(), { eve_db::lock_rank::RANK_LEAF }>::new(());
        let _guard = leaf.write().unwrap();
        assert!(!h.try_update_combat_state(ship_id, |c| c.capacitor = 99.0));
        assert_eq!(h.try_apply_direct_combat_damage(ship_id, 10.0), None);
    }
    assert!((h.view().combat_state(ship_id).unwrap().capacitor - 100.0).abs() < 1e-6);
    assert!(h.try_update_combat_state(ship_id, |c| c.capacitor = 42.0));
    let panics_before = h.command_panics.load(Ordering::Acquire);
    assert!(!h.try_update_combat_state(ship_id, |_c| panic!("injected mutator panic for f04")));
    assert!(h.command_panics.load(Ordering::Acquire) > panics_before);
    assert!(h.try_update_combat_state(ship_id, |c| c.is_cloaked = true));
    let view = h.view();
    let view_cs = view.combat_state(ship_id).expect("ship combat state present");
    assert!((view_cs.capacitor - 42.0).abs() < 1e-6 && view_cs.is_cloaked);
    assert_eq!(h.try_apply_direct_combat_damage(ship_id, 60.0), Some(false));
    assert_eq!(h.try_apply_direct_combat_damage(ship_id, 500.0), Some(true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_1342_4c_r2_p1_01_actor_flush_thread_ewar_end_clears_view_before_fit_projection() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let ctx = Arc::new(test_ctx());
    let sys_id = 30_000_142_u32;
    let (char1, ship1, char2, ship2, mod_tp) =
        (90_000_001_i64, 799_411_i64, 90_000_402_i64, 799_412_i64, 799_413_i64);
    let tp_tid = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 379 && t.published)
        .map(|t| t.type_id)
        .unwrap_or(528);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c1) = snap.characters.get_mut(&char1) {
            c1.solar_system_id = sys_id;
            c1.station_id = None;
            c1.structure_id = None;
            c1.active_ship_id = ship1;
        }
        if let Some(template) = snap.characters.get(&char1).cloned() {
            let mut c2 = template;
            c2.character_id = char2;
            c2.user_id = 2;
            c2.name = "TP Pilot 2".into();
            c2.solar_system_id = sys_id;
            c2.station_id = None;
            c2.structure_id = None;
            c2.active_ship_id = ship2;
            snap.characters.insert(char2, c2);
        }
        snap.items.insert(ship1, make_item(ship1, 587, char1, sys_id as i64, InventoryFlag::None, 1));
        snap.items.insert(ship2, make_item(ship2, 587, char2, sys_id as i64, InventoryFlag::None, 1));
        snap.items.insert(mod_tp, make_item(mod_tp, tp_tid, char1, ship1, InventoryFlag::MedSlot0, 1));
    });
    let now_unix = ctx.db.clock().now_unix_secs();
    ctx.db.acquire_online_lock(1, 1401, Some(char1), true, now_unix).unwrap();
    ctx.db.acquire_online_lock(2, 1402, Some(char2), true, now_unix).unwrap();
    let h = ctx.systems.get_or_spawn(sys_id);
    h.try_spawn_ball_with_meta(
        make_ball(ship1, 587, DVec3::ZERO),
        make_combat_state(100.0, 100.0, 100.0, 100.0),
        SlimItemMeta { char_id: Some(char1), ..Default::default() },
    );
    h.try_spawn_ball_with_meta(
        make_ball(ship2, 587, DVec3::new(1_000.0, 0.0, 0.0)),
        ctx.build_ship_combat_state(char2, ship2, 587),
        SlimItemMeta { char_id: Some(char2), ..Default::default() },
    );
    let mut tp_eff = eve_dogma::DogmaItemState::from_sde(mod_tp, tp_tid, &ctx.sde);
    tp_eff.base_attributes.insert(54, 50_000.0);
    tp_eff.base_attributes.insert(554, 30.0);
    let eff = eve_dogma::ProjectedEwarEffect {
        source_module_id: mod_tp,
        source_module_type_id: tp_tid,
        charge_type_id: None,
        distance: 5_000.0,
        overloaded: false,
        effective_module: tp_eff,
    };
    h.upsert_projected_ewar(ship1, ship2, eff).await.unwrap();
    h.record_active_ewar_start_sync(ship1, mod_tp, ship2, "targetPainter").unwrap();
    let _ = ctx.push_fit_projection_for_ship(ship2);
    let _ = h.query_current_tick().await.unwrap();
    assert!(!ctx.systems.ship_ewar_projections(ship2).is_empty());
    let tp_mult_before = ctx.effective_target_painter_multiplier(ship2);
    assert!(
        tp_mult_before > 1.1,
        "expected target painter multiplier > 1.1 before removal, got {tp_mult_before}"
    );
    let unpainted_sig_pre = ctx
        .build_ship_combat_state(char2, ship2, 587)
        .base_signature_radius
        .expect("ship2 base_signature_radius");
    let baseline_before = h.view().fit_projections[&ship2].baseline.signature_radius;
    assert!(
        (baseline_before - unpainted_sig_pre).abs() < 1e-3,
        "expected FitProjection baseline signature_radius ({unpainted_sig_pre}) while consistent, got {baseline_before}"
    );

    h.add_module_cycle(ActiveModuleCycle {
        ship_id: ship1,
        module_id: mod_tp,
        module_type_id: tp_tid,
        owner_char_id: Some(char1),
        duration_s: 5.0,
        repeat: 1,
        ..Default::default()
    })
    .await
    .unwrap();
    let _ = ctx.drain_notifications_for_char(char1);
    let _ = ctx.drain_notifications_for_char(char2);

    let cleared_before_return = Arc::new(AtomicBool::new(false));
    let ctx_hook = Arc::clone(&ctx);
    let cbr = Arc::clone(&cleared_before_return);
    ctx.systems.set_module_deactivation_hook(Arc::new(move |_sid, cid, cyc| {
        let aff = crate::services::notify_emitters_space_dungeons::flush_module_ewar_end(
            &ctx_hook,
            cid,
            Some(sys_id),
            cyc.ship_id,
            cyc.module_id,
        );
        let ewar_empty = ctx_hook.systems.ship_ewar_projections(ship2).is_empty();
        // Second immediate flush must emit zero duplicate `OnEwarEnd`.
        let aff2 = crate::services::notify_emitters_space_dungeons::flush_module_ewar_end(
            &ctx_hook,
            cid,
            Some(sys_id),
            cyc.ship_id,
            cyc.module_id,
        );
        cbr.store(ewar_empty && aff.contains(&ship2) && aff2.is_empty(), Ordering::Release);
    }));

    let _ = h.post_unlock_tx.send(crate::system_actor::post_unlock::PostUnlockMsg::Shutdown);
    for _ in 0..100 {
        if h.post_unlock_tx.is_closed() { break; }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(h.post_unlock_tx.is_closed());

    h.try_remove_ball(ship1);
    let _ = h.query_current_tick().await.unwrap();
    assert!(cleared_before_return.load(Ordering::Acquire));
    assert!(ctx.systems.ship_ewar_projections(ship2).is_empty());
    let proj_after = h.view().fit_projections.get(&ship2).cloned().expect("ship2 FitProjection pushed");
    let unpainted_sig = ctx
        .build_ship_combat_state(char2, ship2, 587)
        .base_signature_radius
        .expect("ship2 base_signature_radius");
    assert!(
        (proj_after.baseline.signature_radius - unpainted_sig).abs() < 1e-3,
        "FitProjection must reflect un-painted signature_radius ({unpainted_sig}), got {}",
        proj_after.baseline.signature_radius
    );
    let notifs1: Vec<_> = ctx
        .drain_notifications_for_char(char1)
        .into_iter()
        .filter(|n| n.event == "OnEwarEnd")
        .collect();
    assert_eq!(notifs1.len(), 1, "expected exactly 1 OnEwarEnd for attacker without duplicates");
    let notifs2: Vec<_> = ctx
        .drain_notifications_for_char(char2)
        .into_iter()
        .filter(|n| n.event == "OnEwarEnd")
        .collect();
    assert_eq!(notifs2.len(), 1, "expected exactly 1 OnEwarEnd for target without duplicates");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_1342_4c_r2_p1_02_step_full_tick_finalizes_deact_and_view_before_tick_broadcast() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let (char_id, ship_id, target_id, cloak_mod_id) =
        (90_000_501_i64, 799_511_i64, 799_512_i64, 799_513_i64);
    let h = ctx.systems.get_or_spawn(sys_id);
    let mut cloak_cs = make_combat_state(100.0, 100.0, 100.0, 100.0);
    cloak_cs.is_cloaked = true;
    cloak_cs.is_covert_cloak = true;
    cloak_cs.cloak_velocity_multiplier = Some(0.25);
    h.try_spawn_ball_with_meta(
        make_ball(ship_id, 587, DVec3::ZERO),
        cloak_cs.clone(),
        SlimItemMeta { char_id: Some(char_id), is_cloaked: true, ..Default::default() },
    );
    h.record_active_ewar_start_sync(ship_id, cloak_mod_id, target_id, "webify").unwrap();
    h.add_module_cycle(ActiveModuleCycle {
        ship_id,
        module_id: cloak_mod_id,
        module_type_id: 11578,
        effect_name: "cloakingWarpSafe".into(),
        owner_char_id: Some(char_id),
        duration_s: 1.0,
        elapsed_s: 0.5,
        repeat: 0,
        reactivation_delay_s: 15.0,
        ..Default::default()
    })
    .await
    .unwrap();

    let post_hook_hits = Arc::new(AtomicUsize::new(0));
    let phi = Arc::clone(&post_hook_hits);
    ctx.systems.set_module_deactivation_post_unlock_hook((
        Arc::new(|_, _, _| {}),
        Arc::new(move |_, _, _, _| {
            phi.fetch_add(1, Ordering::SeqCst);
        }),
    ));

    let mut rx = h.subscribe();
    let h_step = h.clone();
    let step_join = tokio::task::spawn_blocking(move || h_step.try_step_full_tick(1.0));
    let _bcast = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .expect("TickBroadcast arrived")
        .expect("TickBroadcast ok");
    let view_on_broadcast = h.view();
    assert!(
        !view_on_broadcast
            .ewar
            .active_ewar_starts
            .contains_key(&(ship_id, cloak_mod_id)),
        "TickBroadcast subscribers must see EWAR finalized before TickBroadcast: tick={} cycles={} ewar={:?} cooldowns={:?}",
        view_on_broadcast.current_tick,
        view_on_broadcast.active_module_cycles.len(),
        view_on_broadcast.ewar.active_ewar_starts,
        view_on_broadcast.module_cooldowns.reactivation_cooldowns
    );
    assert!(
        view_on_broadcast
            .module_cooldowns
            .reactivation_cooldowns
            .contains_key(&(ship_id, cloak_mod_id, 11578)),
        "TickBroadcast subscribers must see reactivation cooldown recorded before TickBroadcast"
    );
    step_join.await.unwrap();
    for _ in 0..100 {
        if post_hook_hits.load(Ordering::SeqCst) >= 1 { break; }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(post_hook_hits.load(Ordering::SeqCst), 1);

    // CurrentThread path (`TickEnvRefs::from_handle`) must honor `module_deactivation_post_unlock_hook`
    // directly even when `set_module_deactivation_hook` was not installed separately.
    let ct_hits = Arc::new(AtomicUsize::new(0));
    let ct_hits_hook = Arc::clone(&ct_hits);
    let view_ewar_cleared_ct = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let ctx_ct = test_ctx();
            let h_ct = ctx_ct.systems.get_or_spawn(sys_id);
            h_ct.try_spawn_ball_with_meta(
                make_ball(ship_id, 587, DVec3::ZERO),
                cloak_cs,
                SlimItemMeta { char_id: Some(char_id), is_cloaked: true, ..Default::default() },
            );
            h_ct.record_active_ewar_start_sync(ship_id, cloak_mod_id, target_id, "webify").unwrap();
            h_ct.add_module_cycle(ActiveModuleCycle {
                ship_id,
                module_id: cloak_mod_id,
                module_type_id: 11578,
                effect_name: "cloakingWarpSafe".into(),
                owner_char_id: Some(char_id),
                duration_s: 1.0,
                elapsed_s: 0.5,
                repeat: 0,
                reactivation_delay_s: 15.0,
                ..Default::default()
            })
            .await
            .unwrap();
            ctx_ct.systems.set_module_deactivation_post_unlock_hook((
                Arc::new(|_, _, _| {}),
                Arc::new(move |_, _, _, _| {
                    ct_hits_hook.fetch_add(1, Ordering::SeqCst);
                }),
            ));
            let mut rx_ct = h_ct.subscribe();
            let _ = h_ct.try_step_full_tick(1.0);
            let _ = rx_ct.try_recv().expect("TickBroadcast emitted on current_thread");
            !h_ct.view().ewar.active_ewar_starts.contains_key(&(ship_id, cloak_mod_id))
        })
    })
    .join()
    .unwrap();
    assert!(view_ewar_cleared_ct);
    assert_eq!(ct_hits.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_1342_4c_r2_p1_03_closed_worker_direct_flush_panic_keeps_actor_alive_and_delivers_replies() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let (char_id, ship_id, mod_id) = (90_000_601_i64, 799_611_i64, 799_612_i64);
    let h = ctx.systems.get_or_spawn(sys_id);
    h.try_spawn_ball_with_meta(
        make_ball(ship_id, 587, DVec3::ZERO),
        make_combat_state(100.0, 100.0, 100.0, 100.0),
        SlimItemMeta { char_id: Some(char_id), ..Default::default() },
    );
    h.add_module_cycle(ActiveModuleCycle {
        ship_id,
        module_id: mod_id,
        module_type_id: 1978,
        owner_char_id: Some(char_id),
        duration_s: 10.0,
        repeat: 1,
        ..Default::default()
    })
    .await
    .unwrap();

    ctx.systems.set_module_deactivation_hook(Arc::new(|_sid, _cid, _cyc| {
        panic!("injected deact hook panic during closed-worker actor flush");
    }));
    let _ = h.post_unlock_tx.send(crate::system_actor::post_unlock::PostUnlockMsg::Shutdown);
    for _ in 0..100 {
        if h.post_unlock_tx.is_closed() { break; }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(h.post_unlock_tx.is_closed());

    let panics_before = h.command_panics.load(Ordering::Acquire);
    let (rm_tx, rm_rx) = tokio::sync::oneshot::channel();
    h.cmd_sender()
        .send(crate::system_actor::SystemCommand::RemoveBallSync {
            ball_id: ship_id,
            emit_destruction_fx: false,
            wait_for_post_unlock: true,
            reply: rm_tx,
        })
        .await
        .unwrap();
    rm_rx.await.expect("batch_deferred_db_replies must still deliver after direct flush panic");
    assert!(h.command_panics.load(Ordering::Acquire) > panics_before);
    assert!(!h.cmd_sender().is_closed());

    // Also verify off-actor `post_unlock_actions` fallback catches individual panics without killing actor
    // and still executes subsequent queued actions.
    let panics_mid = h.command_panics.load(Ordering::Acquire);
    let second_action_ran = Arc::new(AtomicBool::new(false));
    let second_cl = Arc::clone(&second_action_ran);
    h.enqueue_post_unlock_action(Box::new(|| {
        panic!("injected post_unlock_action panic");
    }));
    h.enqueue_post_unlock_action(Box::new(move || {
        second_cl.store(true, Ordering::Release);
    }));
    assert!(h.query_current_tick().await.is_ok());
    assert!(second_action_ran.load(Ordering::Acquire));
    assert!(h.command_panics.load(Ordering::Acquire) > panics_mid);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_1342_4d5_post_unlock_actions_callback_runs_on_worker_via_mailbox_mt_and_ct() {
    async fn run_case(ctx: ServerContext) {
        use std::sync::atomic::{AtomicBool, Ordering};
        let sys_id = 30_000_142_u32;
        let (char_id, ship_id, target_id, mod_id) =
            (90_000_701_i64, 799_711_i64, 799_712_i64, 799_713_i64);
        let h = ctx.systems.get_or_spawn(sys_id);
        h.try_spawn_ball_with_meta(
            make_ball(ship_id, 587, DVec3::ZERO),
            make_combat_state(100.0, 100.0, 100.0, 100.0),
            SlimItemMeta { char_id: Some(char_id), ..Default::default() },
        );
        h.record_active_ewar_start_sync(ship_id, mod_id, target_id, "web").unwrap();

        let actor_tid = Arc::new(std::sync::OnceLock::new());
        let actor_tid_cap = Arc::clone(&actor_tid);
        assert!(h.try_update_combat_state(ship_id, move |_| {
            let _ = actor_tid_cap.set(std::thread::current().id());
        }));

        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
        let ran_on_worker = Arc::new(AtomicBool::new(false));
        let second_ran = Arc::new(AtomicBool::new(false));
        let (row_c, sec_c, h_cb, actor_tid_c) = (
            Arc::clone(&ran_on_worker),
            Arc::clone(&second_ran),
            h.clone(),
            Arc::clone(&actor_tid),
        );
        let started = std::time::Instant::now();
        h.enqueue_post_unlock_action(Box::new(move || {
            let cur_tid = std::thread::current().id();
            let on_worker = h_cb.is_on_post_unlock_worker_thread()
                && h_cb.post_unlock_worker_thread_id.get() == Some(&cur_tid)
                && actor_tid_c.get() != Some(&cur_tid)
                && tokio::runtime::Handle::try_current().is_err()
                && eve_db::lock_rank::held_lock_ranks().is_empty();
            let ewar_snap = h_cb.flush_module_ewar_sync(ship_id, mod_id, false).unwrap();
            let destiny_ok = h_cb.try_emit_destiny_event(
                ship_id,
                DestinyEvent::SetSpeedFraction { ball_id: ship_id, fraction: 0.42 },
            );
            let view = h_cb.view();
            let view_ok = !view.ewar.active_ewar_starts.contains_key(&(ship_id, mod_id))
                && view.ball(ship_id).is_some_and(|b| (b.speed_fraction - 0.42).abs() < 1e-6);
            row_c.store(
                on_worker && !ewar_snap.started_targets.is_empty() && destiny_ok && view_ok,
                Ordering::Release,
            );
        }));
        h.enqueue_post_unlock_action(Box::new(move || {
            sec_c.store(true, Ordering::Release);
            let _ = done_tx.send(());
        }));
        tokio::time::timeout(std::time::Duration::from_secs(2), done_rx)
            .await
            .expect("post_unlock_actions callback must complete without deadlock")
            .expect("done_tx must fire");
        assert!(h.wait_for_post_unlock_barrier().await);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert!(ran_on_worker.load(Ordering::Acquire));
        assert!(second_ran.load(Ordering::Acquire));
        assert_eq!(h.command_panics.load(Ordering::Acquire), 0);
    }

    run_case(test_ctx()).await;

    let ct_join = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            run_case(test_ctx()).await;
        });
    })
    .join();
    assert!(
        ct_join.is_ok(),
        "CurrentThread post_unlock_actions callback test must complete without deadlock"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_1342_4d5_shutdown_with_sync_post_unlock_actions_fails_fast_mt_and_ct() {
    async fn run_case(ctx: ServerContext) {
        use std::sync::atomic::{AtomicBool, Ordering};
        let sys_a = 30_000_142_u32;
        let sys_b = 30_002_187_u32;
        let (ship_a, ship_b) = (799_811_i64, 799_812_i64);

        // Part A: `post_unlock_worker` executing sync `SystemHandle` commands during `stop_system`
        // completes via `worker_cb_tx` without hitting the 5s `ACTOR_CMD_TIMEOUT` / `shutdown_deadline`.
        let h_a = ctx.systems.get_or_spawn(sys_a);
        let fresh_a = make_combat_state(150.0, 150.0, 150.0, 150.0);
        h_a.try_spawn_ball_with_meta(
            make_ball(ship_a, 587, DVec3::ZERO),
            make_combat_state(100.0, 100.0, 100.0, 100.0),
            SlimItemMeta::default(),
        );
        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
        let worker_sync_ok = Arc::new(AtomicBool::new(false));
        let (h_a_cb, worker_sync_cl, fresh_a_cb) =
            (h_a.clone(), Arc::clone(&worker_sync_ok), fresh_a.clone());
        h_a.enqueue_post_unlock_action(Box::new(move || {
            let _ = entered_tx.send(());
            let _ = release_rx.lock().unwrap().recv();
            let stats_ok = h_a_cb.try_sync_ship_ballpark_stats(ship_a, &fresh_a_cb);
            let destiny_ok = h_a_cb.try_emit_destiny_event(
                ship_a,
                DestinyEvent::SetSpeedFraction { ball_id: ship_a, fraction: 0.25 },
            );
            worker_sync_cl.store(stats_ok && destiny_ok, Ordering::Release);
        }));
        tokio::task::spawn_blocking(move || {
            entered_rx.recv_timeout(std::time::Duration::from_secs(2)).expect("worker entered");
        })
        .await
        .unwrap();

        let started_a = std::time::Instant::now();
        let stop_a = tokio::spawn({
            let reg = Arc::clone(&ctx.systems);
            async move { reg.stop_system(sys_a).await }
        });
        for _ in 0..200 {
            if h_a.is_actor_closed() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(h_a.is_actor_closed());
        // External sync calls while `ShutdownActor` waits on `post_unlock_worker` must fail fast.
        let ext_stats = h_a.try_sync_ship_ballpark_stats(ship_a, &fresh_a);
        let ext_destiny = h_a.try_emit_destiny_event(
            ship_a,
            DestinyEvent::SetSpeedFraction { ball_id: ship_a, fraction: 0.1 },
        );
        assert!(!ext_stats && !ext_destiny);
        release_tx.send(()).unwrap();
        let stopped_a = tokio::time::timeout(std::time::Duration::from_secs(2), stop_a)
            .await
            .expect("Part A stop_system must complete well under ACTOR_CMD_TIMEOUT")
            .unwrap();
        assert!(stopped_a);
        assert!(started_a.elapsed() < std::time::Duration::from_secs(2));
        assert!(worker_sync_ok.load(Ordering::Acquire));

        // Part B: Post-worker actor-exit drain (`flush_post_unlock_actions_catching` on actor exit)
        // must fail fast on sync `SystemHandle` commands after `cmd_rx` and `worker_cb_rx` closed.
        let h_b = ctx.systems.get_or_spawn(sys_b);
        let fresh_b = make_combat_state(150.0, 150.0, 150.0, 150.0);
        h_b.try_spawn_ball_with_meta(
            make_ball(ship_b, 587, DVec3::ZERO),
            make_combat_state(100.0, 100.0, 100.0, 100.0),
            SlimItemMeta::default(),
        );
        let _ = h_b.post_unlock_tx.send(crate::system_actor::post_unlock::PostUnlockMsg::Shutdown);
        for _ in 0..100 {
            if h_b.post_unlock_tx.is_closed() { break; }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(h_b.post_unlock_tx.is_closed());
        let shutdown_action_failed_fast = Arc::new(AtomicBool::new(false));
        let (h_b_cb, dead_cl) = (h_b.clone(), Arc::clone(&shutdown_action_failed_fast));
        h_b.post_unlock_actions.lock().unwrap().push(Box::new(move || {
            let t0 = std::time::Instant::now();
            let stats = h_b_cb.try_sync_ship_ballpark_stats(ship_b, &fresh_b);
            let destiny = h_b_cb.try_emit_destiny_event(
                ship_b,
                DestinyEvent::SetSpeedFraction { ball_id: ship_b, fraction: 0.5 },
            );
            dead_cl.store(
                !stats && !destiny && t0.elapsed() < std::time::Duration::from_secs(1),
                Ordering::Release,
            );
        }));
        let started_b = std::time::Instant::now();
        let stopped_b = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            ctx.systems.stop_system(sys_b),
        )
        .await
        .expect("Part B stop_system must complete well under ACTOR_CMD_TIMEOUT");
        assert!(stopped_b);
        assert!(started_b.elapsed() < std::time::Duration::from_secs(2));
        assert!(shutdown_action_failed_fast.load(Ordering::Acquire));
    }

    run_case(test_ctx()).await;

    let ct_join = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            run_case(test_ctx()).await;
        });
    })
    .join();
    assert!(
        ct_join.is_ok(),
        "CurrentThread shutdown post_unlock_actions test must complete without deadlock"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_1342_4d5_callback_barrier_reentrancy_and_external_isolation_mt_and_ct() {
    async fn run_case(ctx: ServerContext) {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let sys_id = 30_000_142_u32;
        let (char_id, ship_live, ship_fb, ship_ext, mod_id, target_id) = (
            90_000_801_i64,
            799_911_i64,
            799_912_i64,
            799_913_i64,
            799_914_i64,
            799_915_i64,
        );
        let h = ctx.systems.get_or_spawn(sys_id);
        for sid in [ship_live, ship_fb, ship_ext] {
            h.try_spawn_ball_with_meta(
                make_ball(sid, 587, DVec3::ZERO),
                make_combat_state(100.0, 100.0, 100.0, 100.0),
                SlimItemMeta { char_id: Some(char_id), ..Default::default() },
            );
        }
        h.record_active_ewar_start_sync(ship_fb, mod_id, target_id, "web").unwrap();

        // Part A: Live worker calls barrier command `remove_ball_sync` without deadlocking AND
        // without causing concurrent external callers to bypass pending `post_unlock_actions`.
        let (live_entered_tx, live_entered_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let (live_release_tx, live_release_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let live_release_rx = Arc::new(std::sync::Mutex::new(live_release_rx));
        let worker_rm_ok = Arc::new(AtomicBool::new(false));
        let action_two_ran = Arc::new(AtomicBool::new(false));
        let (h_cb, rm_ok_cl, act2_cl) = (h.clone(), Arc::clone(&worker_rm_ok), Arc::clone(&action_two_ran));
        h.enqueue_post_unlock_action(Box::new(move || {
            let t0 = std::time::Instant::now();
            let removed = h_cb.remove_ball_sync(ship_live);
            let _ = live_entered_tx.send(());
            let _ = live_release_rx.lock().unwrap().recv();
            rm_ok_cl.store(
                removed.is_ok_and(|b| b.is_some()) && t0.elapsed() < std::time::Duration::from_secs(2),
                Ordering::Release,
            );
        }));
        h.enqueue_post_unlock_action(Box::new(move || {
            act2_cl.store(true, Ordering::Release);
        }));
        tokio::task::spawn_blocking(move || {
            live_entered_rx.recv_timeout(std::time::Duration::from_secs(2)).expect("worker entered");
        })
        .await
        .unwrap();
        let ext_tick_fut = tokio::spawn({
            let h_ext = h.clone();
            async move { h_ext.query_current_tick().await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        assert!(
            !ext_tick_fut.is_finished(),
            "external query_current_tick must still observe post_unlock_actions barrier"
        );
        live_release_tx.send(()).unwrap();
        let tick_res = tokio::time::timeout(std::time::Duration::from_secs(2), ext_tick_fut)
            .await
            .expect("external tick must complete promptly")
            .unwrap();
        assert!(tick_res.is_ok());
        assert!(action_two_ran.load(Ordering::Acquire));
        assert!(worker_rm_ok.load(Ordering::Acquire));

        // Part B: Closed-worker fallback thread calls barrier command `remove_ball_sync` (which
        // also queues `batch_unsent_direct_items` / fallback #2) + `flush_module_ewar_sync` while
        // holding `fallback_drain_lock` without AB-BA deadlock, and `step_manual` waits for fallback.
        let _ = h.post_unlock_tx.send(crate::system_actor::post_unlock::PostUnlockMsg::Shutdown);
        for _ in 0..100 {
            if h.post_unlock_tx.is_closed() { break; }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert!(h.post_unlock_tx.is_closed());

        let (fb_entered_tx, fb_entered_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let (fb_release_tx, fb_release_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let fb_release_rx = Arc::new(std::sync::Mutex::new(fb_release_rx));
        let fb_reentry_ok = Arc::new(AtomicBool::new(false));
        let coalesced_count = Arc::new(AtomicUsize::new(0));
        let (h_fb, fb_ok_cl) = (h.clone(), Arc::clone(&fb_reentry_ok));
        h.enqueue_post_unlock_action(Box::new(move || {
            let _ = fb_entered_tx.send(());
            let _ = fb_release_rx.lock().unwrap().recv();
            let on_fb = h_fb.is_on_post_unlock_fallback_thread()
                && h_fb.is_on_post_unlock_callback_thread();
            let t0 = std::time::Instant::now();
            let rm_res = h_fb.remove_ball_sync(ship_fb);
            let ewar_res = h_fb.flush_module_ewar_sync(ship_fb, mod_id, false);
            fb_ok_cl.store(
                on_fb
                    && rm_res.is_ok_and(|b| b.is_some())
                    && ewar_res.is_ok_and(|s| !s.started_targets.is_empty())
                    && t0.elapsed() < std::time::Duration::from_secs(2),
                Ordering::Release,
            );
        }));
        tokio::task::spawn_blocking(move || {
            fb_entered_rx.recv_timeout(std::time::Duration::from_secs(2)).expect("fallback entered");
        })
        .await
        .unwrap();
        for _ in 0..6 {
            let c = Arc::clone(&coalesced_count);
            h.enqueue_post_unlock_action(Box::new(move || {
                c.fetch_add(1, Ordering::SeqCst);
            }));
        }
        let step_fut = tokio::spawn({
            let h_step = h.clone();
            async move { h_step.step_manual(0.1).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        assert!(
            !step_fut.is_finished(),
            "step_manual must wait for closed-worker fallback post_unlock_actions drain"
        );
        fb_release_tx.send(()).unwrap();
        let step_res = tokio::time::timeout(std::time::Duration::from_secs(2), step_fut)
            .await
            .expect("step_manual must complete after fallback unblocks")
            .unwrap();
        assert!(step_res.is_ok());
        assert!(fb_reentry_ok.load(Ordering::Acquire));
        assert_eq!(coalesced_count.load(Ordering::SeqCst), 6);
        assert!(h.view().ball(ship_fb).is_none() && h.view().ball(ship_ext).is_some());
    }

    run_case(test_ctx()).await;

    let ct_join = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            run_case(test_ctx()).await;
        });
    })
    .join();
    assert!(
        ct_join.is_ok(),
        "CurrentThread callback reentrancy test must complete without deadlock"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_1342_4d5_closed_worker_fifo_fallback_and_barrier_ordering_without_pre_sync() {
    use std::sync::atomic::Ordering;

    let ctx = test_ctx();
    let h = ctx.systems.get_or_spawn(30_000_142);
    let ball_a = 799_921_i64;
    h.try_spawn_ball_with_meta(
        make_ball(ball_a, 587, DVec3::ZERO),
        make_combat_state(100.0, 100.0, 100.0, 100.0),
        SlimItemMeta {
            char_id: Some(90_000_802),
            ..Default::default()
        },
    );

    let _ = h.post_unlock_tx.send(crate::system_actor::post_unlock::PostUnlockMsg::Shutdown);
    for _ in 0..100 {
        if h.post_unlock_tx.is_closed() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(h.post_unlock_tx.is_closed());

    let (gate_tx, gate_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let gate_rx = Arc::new(std::sync::Mutex::new(gate_rx));
    let order = Arc::new(std::sync::Mutex::new(Vec::<u32>::new()));

    // Intentionally do NOT pre-sync on fallback worker entry (`entered_rx`) so we also
    // exercise `InFlightActionsGuard` / `FallbackCoordinator` ordering before thread startup.
    let order_1 = Arc::clone(&order);
    let gate_1 = Arc::clone(&gate_rx);
    h.enqueue_post_unlock_action(Box::new(move || {
        order_1.lock().unwrap().push(1);
        let _ = gate_1.lock().unwrap().recv();
    }));

    let order_2 = Arc::clone(&order);
    h.enqueue_post_unlock_action(Box::new(move || {
        order_2.lock().unwrap().push(2);
    }));

    let rm_fut = tokio::task::spawn_blocking({
        let h_rm = h.clone();
        move || h_rm.remove_ball_sync(ball_a)
    });
    let barrier_fut = tokio::spawn({
        let h_bar = h.clone();
        async move { h_bar.wait_for_post_unlock_barrier().await }
    });
    let step_fut = tokio::spawn({
        let h_step = h.clone();
        async move { h_step.step_manual(0.1).await }
    });

    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert!(
        !rm_fut.is_finished(),
        "remove_ball_sync barrier must not overtake blocked closed-worker fallback"
    );
    assert!(
        !barrier_fut.is_finished(),
        "wait_for_post_unlock_barrier must wait for fallback runner completion"
    );
    assert!(
        !step_fut.is_finished(),
        "step_manual must wait for closed-worker fallback drain"
    );

    let order_3 = Arc::clone(&order);
    h.enqueue_post_unlock_action(Box::new(move || {
        order_3.lock().unwrap().push(3);
    }));

    gate_tx.send(()).unwrap();
    let rm_res = tokio::time::timeout(std::time::Duration::from_secs(2), rm_fut)
        .await
        .expect("remove_ball_sync must finish after fallback unblocks")
        .unwrap();
    assert!(rm_res.is_ok_and(|b| b.is_some()));
    let barrier_res = tokio::time::timeout(std::time::Duration::from_secs(2), barrier_fut)
        .await
        .expect("barrier must finish after fallback unblocks")
        .unwrap();
    assert!(!barrier_res);
    let step_res = tokio::time::timeout(std::time::Duration::from_secs(2), step_fut)
        .await
        .expect("step_manual must finish after fallback unblocks")
        .unwrap();
    assert!(step_res.is_ok());

    let observed = order.lock().unwrap().clone();
    assert_eq!(observed, vec![1, 2, 3]);
    assert_eq!(h.post_unlock_actions_in_flight.load(Ordering::SeqCst), 0);
    assert!(h.view().ball(ball_a).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_1342_4d5_mid_shutdown_worker_drain_serializes_fallback_and_barrier() {
    use std::sync::atomic::Ordering;

    let ctx = test_ctx();
    let h = ctx.systems.get_or_spawn(30_000_142);
    let log = Arc::new(std::sync::Mutex::new(Vec::<u32>::new()));

    let (act1_entered_tx, act1_entered_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (act1_release_tx, act1_release_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let act1_release_rx = Arc::new(std::sync::Mutex::new(act1_release_rx));

    let (drain_entered_tx, drain_entered_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (drain_release_tx, drain_release_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let drain_release_rx = Arc::new(std::sync::Mutex::new(drain_release_rx));

    // Action #1 pauses the worker while handling FlushActions.
    let log_1 = Arc::clone(&log);
    h.enqueue_post_unlock_action(Box::new(move || {
        log_1.lock().unwrap().push(1);
        let _ = act1_entered_tx.send(());
        let _ = act1_release_rx.lock().unwrap().recv();
    }));
    tokio::task::spawn_blocking(move || {
        act1_entered_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("action 1 entered worker");
    })
    .await
    .unwrap();

    // Queue Shutdown BEFORE Work(#2) while Action #1 blocks FlushActions, so Shutdown runs first,
    // acquires `drain_lock`, sets `worker_draining`, closes `post_unlock_rx`, and then drains
    // Work(#2) from `try_recv()` while holding `drain_lock` with `post_unlock_tx.is_closed()`.
    h.post_unlock_tx
        .send(crate::system_actor::post_unlock::PostUnlockMsg::Shutdown)
        .unwrap();
    let log_2 = Arc::clone(&log);
    h.post_unlock_tx
        .send(crate::system_actor::post_unlock::PostUnlockMsg::Work(
            crate::system_actor::post_unlock::PostUnlockWorkItem {
                db_opt: None,
                sde_opt: None,
                ops: crate::system_actor::post_unlock::PostUnlockOps::default(),
                replies: vec![Box::new(move || {
                    log_2.lock().unwrap().push(2);
                    let _ = drain_entered_tx.send(());
                    let _ = drain_release_rx.lock().unwrap().recv();
                })],
                in_flight_guard: None,
                work_seq: 0,
            },
        ))
        .unwrap();
    act1_release_tx.send(()).unwrap();

    tokio::task::spawn_blocking(move || {
        drain_entered_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("worker entered Shutdown drain action 2");
    })
    .await
    .unwrap();
    assert!(h.post_unlock_tx.is_closed());
    assert!(h.has_in_flight_post_unlock());

    // Enqueue Action #3 via public handle while worker is mid-shutdown-drain (`drain_lock` held).
    let log_3 = Arc::clone(&log);
    h.enqueue_post_unlock_action(Box::new(move || {
        log_3.lock().unwrap().push(3);
    }));
    let barrier_fut = tokio::spawn({
        let h_bar = h.clone();
        async move { h_bar.wait_for_post_unlock_barrier().await }
    });

    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert_eq!(
        *log.lock().unwrap(),
        vec![1, 2],
        "fallback runner must wait on drain_lock until worker finishes Shutdown drain"
    );
    assert!(
        !barrier_fut.is_finished(),
        "wait_for_post_unlock_barrier must block while worker is mid-shutdown-drain"
    );

    drain_release_tx.send(()).unwrap();
    let bar_ok = tokio::time::timeout(std::time::Duration::from_secs(2), barrier_fut)
        .await
        .expect("barrier must finish after Shutdown drain completes")
        .unwrap();
    assert!(!bar_ok);
    assert_eq!(*log.lock().unwrap(), vec![1, 2, 3]);
    assert_eq!(h.post_unlock_actions_in_flight.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_1342_4d5_has_in_flight_post_unlock_covers_action_draining_mid_flush_mt() {
    use std::sync::atomic::Ordering;

    let ctx = test_ctx();
    let h = ctx.systems.get_or_spawn(30_000_142);

    let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));

    // Park inside `flush_post_unlock_actions_tracked` AFTER `post_unlock_actions` Vec has been
    // `mem::take`n empty, so `post_unlock_actions.is_empty()` is true while `in_flight > 0`.
    h.enqueue_post_unlock_action(Box::new(move || {
        let _ = entered_tx.send(());
        let _ = release_rx.lock().unwrap().recv();
    }));
    tokio::task::spawn_blocking(move || {
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("action entered flush_post_unlock_actions_tracked");
    })
    .await
    .unwrap();

    assert!(
        h.post_unlock_actions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    );
    assert!(h.post_unlock_actions_in_flight.load(Ordering::SeqCst) > 0);
    assert!(
        h.has_in_flight_post_unlock(),
        "has_in_flight_post_unlock must stay true while FlushActions executes"
    );

    let step_fut = tokio::spawn({
        let h_step = h.clone();
        async move { h_step.step_manual(0.1).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    assert!(
        !step_fut.is_finished(),
        "step_manual / apply_step_output must wait while FlushActions action is still running"
    );

    release_tx.send(()).unwrap();
    let step_res = tokio::time::timeout(std::time::Duration::from_secs(2), step_fut)
        .await
        .expect("step_manual must complete after action releases")
        .unwrap();
    assert!(step_res.is_ok());
    assert!(!h.has_in_flight_post_unlock());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_1342_4d5_closed_worker_actions_run_before_later_work_item_hooks_and_keep_rt_handle() {
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let (char_id, ship_id, mod_id) = (90_000_805_i64, 799_941_i64, 799_942_i64);
    let h = ctx.systems.get_or_spawn(sys_id);
    h.try_spawn_ball_with_meta(
        make_ball(ship_id, 587, DVec3::ZERO),
        make_combat_state(100.0, 100.0, 100.0, 100.0),
        SlimItemMeta {
            char_id: Some(char_id),
            ..Default::default()
        },
    );
    h.add_module_cycle(ActiveModuleCycle {
        ship_id,
        module_id: mod_id,
        module_type_id: 1978,
        owner_char_id: Some(char_id),
        duration_s: 10.0,
        repeat: 1,
        ..Default::default()
    })
    .await
    .unwrap();

    let order = Arc::new(std::sync::Mutex::new(Vec::<u32>::new()));
    let order_hook = Arc::clone(&order);
    ctx.systems.set_module_deactivation_hook(Arc::new(move |_sid, _cid, _cyc| {
        order_hook.lock().unwrap().push(2);
    }));

    let _ = h.post_unlock_tx.send(crate::system_actor::post_unlock::PostUnlockMsg::Shutdown);
    for _ in 0..100 {
        if h.post_unlock_tx.is_closed() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(h.post_unlock_tx.is_closed());

    // Hold `drain_lock` BEFORE `ensure_actions_runner` spawns the fallback runner so both
    // `A1` (`ensure_actions_runner`) and coalesced `W2` (`enqueue_unsent_or_barrier`) enter
    // `st.queue` before the runner starts popping items.
    let (held_tx, mut held_rx) = tokio::sync::oneshot::channel::<()>();
    let (rel_tx, rel_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let h_drain = h.clone();
    let drain_holder = tokio::task::spawn_blocking(move || {
        let _drain_guard = h_drain
            .post_unlock_fallback
            .drain_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _ = held_tx.send(());
        let _ = rel_rx.recv();
    });
    tokio::time::timeout(std::time::Duration::from_secs(2), &mut held_rx)
        .await
        .expect("acquired drain_lock")
        .unwrap();

    let order_act = Arc::clone(&order);
    h.enqueue_post_unlock_action(Box::new(move || {
        order_act.lock().unwrap().push(1);
    }));

    let (rm_tx, mut rm_rx) = tokio::sync::oneshot::channel();
    h.cmd_sender()
        .send(crate::system_actor::SystemCommand::RemoveBallSync {
            ball_id: ship_id,
            emit_destruction_fx: false,
            wait_for_post_unlock: true,
            reply: rm_tx,
        })
        .await
        .unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert!(order.lock().unwrap().is_empty());
    assert!(rm_rx.try_recv().is_err());
    assert!(
        h.post_unlock_fallback.queued_ctx_has_rt_handle(),
        "coalesced PostUnlockWorkItem must retain actor_rt_handle on UnsentFallbackCtx"
    );

    rel_tx.send(()).unwrap();
    drain_holder.await.unwrap();
    let () = tokio::time::timeout(std::time::Duration::from_secs(2), rm_rx)
        .await
        .expect("RemoveBallSync barrier must complete")
        .unwrap();
    assert!(h.view().ball(ship_id).is_none());
    assert_eq!(
        *order.lock().unwrap(),
        vec![1, 2],
        "earlier post_unlock_action must run strictly before later PostUnlockWorkItem deactivation hook"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_1342_4d5_current_thread_last_handle_drop_on_fallback_during_shutdown_no_deadlock() {
    let ctx = test_ctx();
    let reg = Arc::new(crate::system_actor::SystemRegistry::with_sde(Arc::clone(&ctx.sde)));
    let (h_tx, h_rx) = std::sync::mpsc::sync_channel(1);
    let (drop_rt_tx, drop_rt_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let reg_ct = Arc::clone(&reg);
    let ct_join = std::thread::spawn(move || {
        let ct_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build CurrentThread runtime");
        let h = {
            let _enter = ct_rt.enter();
            reg_ct.get_or_spawn(30_000_148)
        };
        let _ = h_tx.send(h);
        let _ = drop_rt_rx.recv();
        drop(ct_rt);
    });
    let h = h_rx.recv().unwrap();
    let driver_weak = Arc::downgrade(
        h.ct_driver
            .as_ref()
            .expect("CurrentThread actor attaches CtActorDriver"),
    );

    let _ = h.post_unlock_tx.send(crate::system_actor::post_unlock::PostUnlockMsg::Shutdown);
    for _ in 0..100 {
        if h.post_unlock_tx.is_closed() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(h.post_unlock_tx.is_closed());

    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (action_tx, action_rx) = tokio::sync::oneshot::channel::<()>();
    let h_cap = h.clone();
    h.enqueue_post_unlock_action(Box::new(move || {
        let _ = entered_tx.send(());
        let _ = ready_rx.recv();
        // Verify re-entrant `drain_closed_worker_blocking` from fallback owner returns immediately.
        h_cap.post_unlock_fallback.drain_closed_worker_blocking(
            h_cap.solar_system_id,
            &h_cap.post_unlock_actions,
            &h_cap.post_unlock_actions_in_flight,
            &h_cap.command_panics,
        );
        // Drop the very last `SystemHandle` (`Arc<CtActorDriver>`) from `post-unlock-fallback`.
        drop(h_cap);
        let _ = action_tx.send(());
    }));

    tokio::time::timeout(std::time::Duration::from_secs(2), entered_rx)
        .await
        .expect("fallback runner entered closure")
        .unwrap();

    // Initiate actor shutdown so the actor task reaches `spawn_blocking(drain_synchronously_on_shutdown)`
    // while `post-unlock-fallback` still holds `drain_lock`, then drop external `h` & `reg`.
    let (shut_tx, shut_rx) = tokio::sync::oneshot::channel();
    h.cmd_sender()
        .try_send(crate::system_actor::SystemCommand::ShutdownActor { reply: shut_tx })
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    drop(h);
    drop(reg);

    ready_tx.send(()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), action_rx)
        .await
        .expect("fallback action dropping last CtActorDriver must not deadlock")
        .unwrap();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), shut_rx)
        .await
        .expect("actor shutdown must finish after fallback drain unblocks");
    let _ = drop_rt_tx.send(());
    let join_res = tokio::task::spawn_blocking(move || ct_join.join())
        .await
        .unwrap();
    assert!(join_res.is_ok());
    for _ in 0..100 {
        if driver_weak.strong_count() == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(driver_weak.strong_count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_1342_4d5_shutdown_worker_drain_owner_reentrancy_no_deadlock() {
    use std::sync::atomic::{AtomicBool, Ordering};

    // Part A: `PostUnlockMsg::Work` draining inside `PostUnlockMsg::Shutdown` enters
    // `FallbackOwnerGuard`, so re-entrant `drain_closed_worker_blocking` returns immediately
    // both standalone and after `enqueue_post_unlock_action` spawns a waiting fallback runner.
    let ctx1 = test_ctx();
    let h1 = ctx1.systems.get_or_spawn(30_000_142);

    let (act1_entered_tx, act1_entered_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (act1_release_tx, act1_release_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let act1_release_rx = Arc::new(std::sync::Mutex::new(act1_release_rx));
    h1.enqueue_post_unlock_action(Box::new(move || {
        let _ = act1_entered_tx.send(());
        let _ = act1_release_rx.lock().unwrap().recv();
    }));
    tokio::task::spawn_blocking(move || {
        act1_entered_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("action 1 entered worker");
    })
    .await
    .unwrap();

    let (work_done_tx, work_done_rx) = tokio::sync::oneshot::channel::<()>();
    let nested_a = Arc::new(AtomicBool::new(false));
    let nested_a_cl = Arc::clone(&nested_a);
    let h1_cb = h1.clone();
    h1.post_unlock_tx
        .send(crate::system_actor::post_unlock::PostUnlockMsg::Shutdown)
        .unwrap();
    h1.post_unlock_tx
        .send(crate::system_actor::post_unlock::PostUnlockMsg::Work(
            crate::system_actor::post_unlock::PostUnlockWorkItem {
                db_opt: None,
                sde_opt: None,
                ops: crate::system_actor::post_unlock::PostUnlockOps::default(),
                replies: vec![Box::new(move || {
                    assert!(h1_cb.post_unlock_tx.is_closed());
                    assert!(h1_cb.post_unlock_fallback.is_current_thread_owner());
                    h1_cb.post_unlock_fallback.drain_closed_worker_blocking(
                        h1_cb.solar_system_id,
                        &h1_cb.post_unlock_actions,
                        &h1_cb.post_unlock_actions_in_flight,
                        &h1_cb.command_panics,
                    );
                    let nested_inner = Arc::clone(&nested_a_cl);
                    h1_cb.enqueue_post_unlock_action(Box::new(move || {
                        nested_inner.store(true, Ordering::Release);
                    }));
                    h1_cb.post_unlock_fallback.drain_closed_worker_blocking(
                        h1_cb.solar_system_id,
                        &h1_cb.post_unlock_actions,
                        &h1_cb.post_unlock_actions_in_flight,
                        &h1_cb.command_panics,
                    );
                    let _ = work_done_tx.send(());
                })],
                in_flight_guard: None,
                work_seq: 0,
            },
        ))
        .unwrap();
    act1_release_tx.send(()).unwrap();

    tokio::time::timeout(std::time::Duration::from_secs(2), work_done_rx)
        .await
        .expect("Shutdown Work callback re-entrant drain must not deadlock")
        .unwrap();
    assert!(!h1.wait_for_post_unlock_barrier().await);
    assert!(nested_a.load(Ordering::Acquire));
    assert_eq!(h1.post_unlock_actions_in_flight.load(Ordering::SeqCst), 0);
    assert!(!h1.post_unlock_fallback.is_current_thread_owner());

    // Part B: `PostUnlockMsg::FlushActions` draining inside `PostUnlockMsg::Shutdown` likewise
    // skips re-entrant `drain_closed_worker_blocking` both standalone and with a queued fallback runner.
    let ctx2 = test_ctx();
    let h2 = ctx2.systems.get_or_spawn(30_000_144);
    let (pause_entered_tx, pause_entered_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (pause_release_tx, pause_release_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let pause_release_rx = Arc::new(std::sync::Mutex::new(pause_release_rx));
    h2.post_unlock_tx
        .send(crate::system_actor::post_unlock::PostUnlockMsg::Work(
            crate::system_actor::post_unlock::PostUnlockWorkItem {
                db_opt: None,
                sde_opt: None,
                ops: crate::system_actor::post_unlock::PostUnlockOps::default(),
                replies: vec![Box::new(move || {
                    let _ = pause_entered_tx.send(());
                    let _ = pause_release_rx.lock().unwrap().recv();
                })],
                in_flight_guard: None,
                work_seq: 0,
            },
        ))
        .unwrap();
    tokio::task::spawn_blocking(move || {
        pause_entered_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("pause Work reply entered worker");
    })
    .await
    .unwrap();

    let (flush_done_tx, flush_done_rx) = tokio::sync::oneshot::channel::<()>();
    let nested_b = Arc::new(AtomicBool::new(false));
    let nested_b_cl = Arc::clone(&nested_b);
    let h2_cb = h2.clone();
    h2.post_unlock_actions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Box::new(move || {
            assert!(h2_cb.post_unlock_tx.is_closed());
            assert!(h2_cb.post_unlock_fallback.is_current_thread_owner());
            h2_cb.post_unlock_fallback.drain_closed_worker_blocking(
                h2_cb.solar_system_id,
                &h2_cb.post_unlock_actions,
                &h2_cb.post_unlock_actions_in_flight,
                &h2_cb.command_panics,
            );
            let nested_inner = Arc::clone(&nested_b_cl);
            h2_cb.enqueue_post_unlock_action(Box::new(move || {
                nested_inner.store(true, Ordering::Release);
            }));
            h2_cb.post_unlock_fallback.drain_closed_worker_blocking(
                h2_cb.solar_system_id,
                &h2_cb.post_unlock_actions,
                &h2_cb.post_unlock_actions_in_flight,
                &h2_cb.command_panics,
            );
            let _ = flush_done_tx.send(());
        }));
    h2.post_unlock_tx
        .send(crate::system_actor::post_unlock::PostUnlockMsg::Shutdown)
        .unwrap();
    h2.post_unlock_tx
        .send(crate::system_actor::post_unlock::PostUnlockMsg::FlushActions)
        .unwrap();
    pause_release_tx.send(()).unwrap();

    tokio::time::timeout(std::time::Duration::from_secs(2), flush_done_rx)
        .await
        .expect("Shutdown FlushActions callback re-entrant drain must not deadlock")
        .unwrap();
    assert!(!h2.wait_for_post_unlock_barrier().await);
    assert!(nested_b.load(Ordering::Acquire));
    assert_eq!(h2.post_unlock_actions_in_flight.load(Ordering::SeqCst), 0);
    assert!(!h2.post_unlock_fallback.is_current_thread_owner());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_stationary_ambient_npc_allows_hibernation_while_active_entities_block() {
    let ctx = test_ctx();
    let sys = ctx.systems.get_or_spawn(30_000_144);
    assert!(sys.is_hibernated(), "freshly woken empty system starts hibernated");

    let stop_ball = |id: i64, type_id: u32, pos: DVec3| Ball {
        id,
        type_id,
        position: pos,
        velocity: DVec3::ZERO,
        max_velocity: 350.0,
        inertia: 1.0,
        mass: 2_500_000.0,
        radius: 45.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    let npc_meta = SlimItemMeta {
        category_id: 11,
        group_id: 546,
        owner_id: 500_001,
        ..Default::default()
    };

    // 1. Idle stationary ambient NPCs do not block LOD 0 hibernation.
    let npc_a = 790_001_i64;
    let npc_b = 790_002_i64;
    sys.try_spawn_ball_with_meta(
        stop_ball(npc_a, 24_001, DVec3::new(100_000.0, 0.0, 0.0)),
        make_combat_state(500.0, 500.0, 500.0, 100.0),
        npc_meta.clone(),
    );
    sys.try_spawn_ball_with_meta(
        stop_ball(npc_b, 24_001, DVec3::new(102_000.0, 0.0, 0.0)),
        make_combat_state(500.0, 500.0, 500.0, 100.0),
        npc_meta.clone(),
    );
    let _ = sys.step_manual(1.0).await;
    assert!(!sys.view().is_hibernation_blocking_ball(npc_a));
    assert_eq!(sys.dynamic_ball_count.load(std::sync::atomic::Ordering::Relaxed), 0);
    assert!(sys.is_hibernated(), "idle stationary ambient NPCs must allow hibernation");

    // 2. Non-zero velocity / moving mode blocks hibernation.
    let npc_moving = 790_003_i64;
    sys.try_spawn_ball_with_meta(
        make_ball(npc_moving, 24_001, DVec3::new(105_000.0, 0.0, 0.0)),
        make_combat_state(500.0, 500.0, 500.0, 100.0),
        npc_meta.clone(),
    );
    let _ = sys.step_manual(1.0).await;
    assert!(sys.view().is_hibernation_blocking_ball(npc_moving));
    assert!(!sys.is_hibernated());
    let _ = sys.remove_ball(npc_moving).await;
    let _ = sys.step_manual(1.0).await;
    assert!(sys.is_hibernated());

    // 3. Warp-scrambled ambient NPC blocks hibernation until scramble clears.
    assert!(sys.try_update_combat_state(npc_a, |cs| cs.warp_scramble_strength = 1));
    let _ = sys.step_manual(1.0).await;
    assert!(sys.view().is_hibernation_blocking_ball(npc_a));
    assert!(!sys.is_hibernated());
    assert!(sys.try_update_combat_state(npc_a, |cs| cs.warp_scramble_strength = 0));
    let _ = sys.step_manual(1.0).await;
    assert!(sys.is_hibernated());

    // 4. Outgoing target lock on an ambient NPC blocks hibernation until cleared.
    sys.add_target_lock(
        npc_a,
        TargetLock {
            target_id: npc_b,
            lock_time_ms: 100.0,
            remaining_lock_ms: 0.0,
            locked: true,
            max_range_m: None,
        },
    )
    .await
    .unwrap();
    let _ = sys.step_manual(1.0).await;
    assert!(sys.view().is_hibernation_blocking_ball(npc_a));
    assert!(!sys.is_hibernated());
    sys.remove_target_lock(npc_a, npc_b).await.unwrap();
    let _ = sys.step_manual(1.0).await;
    assert!(sys.is_hibernated());

    // 5. Player ship, wreck/jetcan, drone, deployable, and player container always block hibernation.
    for (bid, tid, cat, grp, max_vel) in [
        (790_010_i64, 587_u32, 6_u32, 25_u32, 350.0),
        (790_011_i64, 26_519_u32, 2_u32, 186_u32, 0.0),
        (790_012_i64, 2_454_u32, 18_u32, 100_u32, 350.0),
        (790_013_i64, 33_474_u32, 22_u32, 1_246_u32, 0.0),
        (790_014_i64, 23_u32, 2_u32, 12_u32, 0.0),
    ] {
        let mut b = stop_ball(bid, tid, DVec3::new(110_000.0, 0.0, 0.0));
        b.max_velocity = max_vel;
        sys.try_spawn_ball_with_meta(
            b,
            make_combat_state(500.0, 500.0, 500.0, 100.0),
            SlimItemMeta {
                category_id: cat,
                group_id: grp,
                owner_id: 90_000_001,
                ..Default::default()
            },
        );
        let _ = sys.step_manual(1.0).await;
        assert!(sys.view().is_hibernation_blocking_ball(bid), "cat={cat} grp={grp} must block hibernation");
        assert!(!sys.is_hibernated());
        let _ = sys.remove_ball(bid).await;
    }

    // 6. Rigid static site geometry keeps hibernation allowed.
    let mut rigid_can = stop_ball(790_020, 21_740, DVec3::new(120_000.0, 0.0, 0.0));
    rigid_can.max_velocity = 0.0;
    rigid_can.mode = MovementMode::Rigid;
    sys.try_spawn_ball_with_meta(
        rigid_can,
        CombatState::default(),
        SlimItemMeta { category_id: 2, group_id: 366, ..Default::default() },
    );
    let _ = sys.step_manual(1.0).await;
    assert!(sys.is_hibernated(), "rigid site geometry and idle ambient NPCs must allow hibernation");

    // 7. Grid-local Stop PvE props (gate cat=2,grp=366; hackable can cat=8,grp=85; owner=1) allow hibernation and stay hidden cross-grid.
    for (bid, tid, cat, grp) in [
        (790_030_i64, 17_831_u32, 2_u32, 366_u32),
        (790_031_i64, 21_740_u32, 8_u32, 85_u32),
    ] {
        let mut prop = stop_ball(bid, tid, DVec3::new(150_000.0, 0.0, 0.0));
        prop.max_velocity = 0.0;
        sys.try_spawn_ball_with_meta(
            prop,
            CombatState::default(),
            SlimItemMeta { category_id: cat, group_id: grp, owner_id: 1, ..Default::default() },
        );
        let _ = sys.step_manual(1.0).await;
        assert!(!sys.view().is_static_ball(bid), "site prop {bid} must remain grid-local, not static");
        assert!(!sys.view().is_hibernation_blocking_ball(bid), "site prop {bid} must allow hibernation");
    }
    assert!(sys.is_hibernated(), "grid-local Stop PvE site props must allow hibernation");

    let remote_obs = 790_099_i64;
    sys.try_spawn_ball_with_meta(
        stop_ball(remote_obs, 587, DVec3::new(5.0e11, 0.0, 0.0)),
        make_combat_state(500.0, 500.0, 500.0, 100.0),
        SlimItemMeta { category_id: 6, group_id: 25, owner_id: 90_000_001, char_id: Some(90_000_001), ..Default::default() },
    );
    let _ = sys.step_manual(1.0).await;
    let visible_ids: Vec<i64> = sys.view().visible_balls_for_observer(remote_obs).into_iter().map(|b| b.id).collect();
    assert!(!visible_ids.contains(&790_030) && !visible_ids.contains(&790_031), "remote grid observer must not see hidden Stop props");
}
