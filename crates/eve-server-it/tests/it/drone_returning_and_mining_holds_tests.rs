//! Semantic unit tests split from `drone_return_extra_tests`.

#![forbid(unsafe_code)]

use crate::service_test_fixtures::test_ctx;
use eve_server::router::context::ActiveFighterSquadron;
use eve_server::router::ServerContext;
use eve_server::services::combat_crimewatch::{DroneMiningState, DroneSpaceState};
use eve_server::services::drone_test_helpers;
use eve_server::sp6_lifecycle::{
    abandon_drones_and_fighters_for_ship_sync, abandon_drones_on_warp_sync,
    disconnect_drones_for_ship_on_warp_sync, step_repeating_drone_mining,
    step_returning_drones,
};
use eve_db::{AsteroidRecord, InventoryFlag, InventoryItemRecord};
use eve_destiny::{Ball, CombatState, DamageVector, MovementMode};
use glam::DVec3;

fn spawn_ball(ctx: &ServerContext, sys_id: u32, id: i64, type_id: u32, pos: DVec3) {
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    sys_handle.try_spawn_ball_with_combat(
        Ball {
            id,
            type_id,
            position: pos,
            velocity: DVec3::ZERO,
            max_velocity: 500.0,
            inertia: 1.5,
            mass: 5_000.0,
            radius: 15.0,
            speed_fraction: 1.0,
            mode: MovementMode::Stop,
        },
        CombatState::default(),
    );
}

#[allow(clippy::too_many_arguments)]
fn make_drone_state(
    ball_id: i64,
    drone_item_id: i64,
    type_id: u32,
    owner_char_id: i64,
    parent_ship_id: i64,
    solar_system_id: u32,
    is_sentry: bool,
    activity_state: i64,
) -> DroneSpaceState {
    DroneSpaceState {
        ball_id,
        drone_item_id,
        type_id,
        group_id: 100,
        owner_char_id,
        original_owner_char_id: owner_char_id,
        parent_ship_id,
        solar_system_id,
        target_id: Some(777),
        activity_state,
        assist_char_id: None,
        guard_char_id: None,
        is_abandoned: false,
        is_sentry,
        bandwidth_used: 5.0,
        max_velocity: 1_500.0,
        optimal_range: 5_000.0,
        damage_vector: DamageVector::default(),
        shield_repair_amount: 0.0,
        armor_repair_amount: 0.0,
        hull_repair_amount: 0.0,
        web_speed_factor: 1.0,
        neut_amount: 0.0,
        ecm_strength: 0.0,
        tp_sig_bonus_pct: 0.0,
    }
}

#[tokio::test]
async fn step_returning_drones_and_abandon_fighters_cover_capacity_and_tube_cleanup() {
    let ctx = test_ctx();
    let sys_id = 30_000_142;
    let other_sys = 30_000_144;
    let char_id = 90_000_001;
    let ship_id = 920_100_001;
    let ret_far = 920_100_010;
    let ret_missing_ship = 920_100_011;
    let other_sys_drone = 920_100_012;
    let fighter_in_ship = 920_100_020;
    let fighter_other_sys = 920_100_021;

    spawn_ball(&ctx, sys_id, ship_id, 587, DVec3::ZERO);
    // Exact surface_distance 2501m (2501 + 15 + 15 = 2531m center > 2500m) stays returning
    spawn_ball(&ctx, sys_id, ret_far, 2454, DVec3::new(2_531.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, ret_missing_ship, 2454, DVec3::new(500.0, 0.0, 0.0));

    drone_test_helpers::seed_active_drones(
        &ctx,
        [
            make_drone_state(ret_far, ret_far, 2454, char_id, ship_id, sys_id, false, 4),
            // parent_ship_id 999_999_888 has no ball/item -> skipped cleanly
            make_drone_state(
                ret_missing_ship,
                ret_missing_ship,
                2454,
                char_id,
                999_999_888,
                sys_id,
                false,
                4,
            ),
            // Drone in other_sys must not be abandoned when warping in sys_id
            make_drone_state(
                other_sys_drone,
                other_sys_drone,
                2454,
                0, // owner_char_id == 0, matched via parent_ship_id == ship_id
                ship_id,
                other_sys,
                false,
                1,
            ),
        ],
    );

    step_returning_drones(&ctx).await;
    assert!(drone_test_helpers::has_active_drone(&ctx, ret_far));
    assert!(drone_test_helpers::has_active_drone(&ctx, ret_missing_ship));

    // abandon_drones_on_warp_sync in sys_id does NOT touch other_sys_drone.
    abandon_drones_on_warp_sync(&ctx, char_id, ship_id, sys_id);
    assert!(
        drone_test_helpers::active_drone(&ctx, ret_far)
            .unwrap()
            .is_abandoned
    );
    assert!(
        !drone_test_helpers::active_drone(&ctx, other_sys_drone)
            .unwrap()
            .is_abandoned
    );

    // disconnect_drones_for_ship_on_warp_sync matches via parent_ship_id == ship_id even when owner_char_id == 0.
    disconnect_drones_for_ship_on_warp_sync(&ctx, char_id, ship_id, other_sys);
    assert_eq!(
        drone_test_helpers::active_drone(&ctx, other_sys_drone)
            .unwrap()
            .parent_ship_id,
        0
    );

    // Fighter tube loads and system filtering in abandon_drones_and_fighters_for_ship_sync.
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            fighter_in_ship,
            InventoryItemRecord {
                item_id: fighter_in_ship,
                type_id: 23057,
                owner_id: char_id,
                location_id: ship_id, // no ball in space, matched via location_id == ship_id
                flag: InventoryFlag::FighterBay,
                quantity: 9,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            fighter_other_sys,
            InventoryItemRecord {
                item_id: fighter_other_sys,
                type_id: 23057,
                owner_id: char_id,
                location_id: other_sys as i64,
                flag: InventoryFlag::None,
                quantity: 9,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });
    eve_server::services::fighter_test_helpers::set_fighter_tube_load(&ctx, ship_id, 2, fighter_in_ship);
    eve_server::services::fighter_test_helpers::insert_active_fighter(
        &ctx,
        fighter_in_ship,
        ActiveFighterSquadron {
            ball_id: fighter_in_ship,
            item_id: fighter_in_ship,
            type_id: 23057,
            owner_char_id: 0, // matched via parent_ship_id == ship_id
            parent_ship_id: ship_id,
            tube_index: 2,
            squadron_size: 9,
            target_id: Some(123),
            is_abandoned: false,
            mwd_active: false,
        },
    );
    eve_server::services::fighter_test_helpers::insert_active_fighter(
        &ctx,
        fighter_other_sys,
        ActiveFighterSquadron {
            ball_id: fighter_other_sys,
            item_id: fighter_other_sys,
            type_id: 23057,
            owner_char_id: char_id,
            parent_ship_id: ship_id,
            tube_index: 3,
            squadron_size: 9,
            target_id: None,
            is_abandoned: false,
            mwd_active: false,
        },
    );

    abandon_drones_and_fighters_for_ship_sync(&ctx, char_id, ship_id, sys_id);
    let in_ship_state = eve_server::services::fighter_test_helpers::active_fighter(&ctx, fighter_in_ship).unwrap();
    assert!(in_ship_state.is_abandoned);
    assert_eq!(in_ship_state.parent_ship_id, 0);
    assert!(
        !eve_server::services::fighter_test_helpers::active_fighter(&ctx, fighter_other_sys)
            .unwrap()
            .is_abandoned
    );
    assert!(!eve_server::services::fighter_test_helpers::has_fighter_tube_load(
        &ctx, ship_id, 2
    ));
}

#[tokio::test]
async fn step_repeating_drone_mining_covers_specialized_holds_waste_pct_and_invalid_states() {
    let ctx = test_ctx();
    let sys_id = 30_000_142;
    let char_id = 90_000_001;
    let venture_ship_id = 920_200_001;
    let orphan_miner_drone = 920_200_010;
    let missing_ast_drone = 920_200_011;
    let ore_hold_drone = 920_200_012;
    let future_drone = 920_200_013;
    let ast_id = 920_200_050;

    // Find a ship type with attribute 1556 (generalMiningHoldCapacity / SpecializedOreHold), e.g. Venture (32880).
    let venture_tid = if ctx
        .sde
        .types
        .get(&32880)
        .is_some_and(|t| t.default_attributes.contains_key(&1556) || t.default_attributes.contains_key(&3227))
    {
        32880
    } else {
        587
    };

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.characters.get_mut(&char_id) {
            c.active_ship_id = venture_ship_id;
            c.solar_system_id = sys_id;
            c.station_id = None;
            c.structure_id = None;
        }
        snap.items.insert(
            venture_ship_id,
            InventoryItemRecord {
                item_id: venture_ship_id,
                type_id: venture_tid,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.asteroids.insert(
            ast_id,
            AsteroidRecord {
                asteroid_id: ast_id,
                solar_system_id: sys_id,
                belt_id: 40_009_079,
                type_id: 1230,
                quantity: 500,
                initial_quantity: 500,
                position: (1_000.0, 0.0, 0.0),
                radius: 200.0,
            },
        );
    });

    let _ = ctx
        .systems
        .get_or_spawn(sys_id)
        .spawn_asteroid(
            eve_server::system_actor::AsteroidState {
                asteroid_id: ast_id,
                belt_id: 40_009_079,
                type_id: 1230,
                initial_units: 500,
                remaining_units: 500,
                unit_volume: 0.1,
                depleted: false,
                respawn_at_tick: None,
            },
            Ball {
                id: ast_id,
                type_id: 1230,
                position: DVec3::new(1_000.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 1.0,
                mass: 1_000_000.0,
                radius: 200.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
        )
        .await;

    spawn_ball(&ctx, sys_id, venture_ship_id, venture_tid, DVec3::ZERO);
    spawn_ball(&ctx, sys_id, missing_ast_drone, 32787, DVec3::new(500.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, ore_hold_drone, 32787, DVec3::new(600.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, future_drone, 32787, DVec3::new(700.0, 0.0, 0.0));

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    drone_test_helpers::seed_active_drones(
        &ctx,
        [
            // 2) missing_ast_drone targets non-existent asteroid 999_999_999 -> mine_asteroid Err branch
            make_drone_state(
                missing_ast_drone,
                missing_ast_drone,
                32787,
                char_id,
                venture_ship_id,
                sys_id,
                false,
                1,
            ),
            // 3) ore_hold_drone mines into SpecializedOreHold (flag 134) with waste_prob = 100.0 (100% waste)
            make_drone_state(
                ore_hold_drone,
                ore_hold_drone,
                32787,
                char_id,
                venture_ship_id,
                sys_id,
                false,
                1,
            ),
            // 4) future_drone has next_cycle_unix > now_unix -> untouched
            make_drone_state(
                future_drone,
                future_drone,
                32787,
                char_id,
                venture_ship_id,
                sys_id,
                false,
                1,
            ),
        ],
    );
    // 1) orphan_miner_drone has no active space drone entry -> removed
    for state in [
        DroneMiningState {
            drone_id: orphan_miner_drone,
            asteroid_id: ast_id,
            ship_id: venture_ship_id,
            owner_char_id: char_id,
            solar_system_id: sys_id,
            yield_units: 20,
            duration_secs: 60,
            next_cycle_unix: 1_000,
            waste_prob: 0.0,
            ore_type_id: 1230,
            destination_flag: InventoryFlag::Cargo,
        },
        DroneMiningState {
            drone_id: missing_ast_drone,
            asteroid_id: 999_999_999,
            ship_id: venture_ship_id,
            owner_char_id: char_id,
            solar_system_id: sys_id,
            yield_units: 20,
            duration_secs: 60,
            next_cycle_unix: 1_000,
            waste_prob: 50.0, // > 1.0 percentage branch (50.0 / 100.0)
            ore_type_id: 1230,
            destination_flag: InventoryFlag::SpecializedGasHold, // flag 135 branch
        },
        DroneMiningState {
            drone_id: ore_hold_drone,
            asteroid_id: ast_id,
            ship_id: venture_ship_id,
            owner_char_id: char_id,
            solar_system_id: sys_id,
            yield_units: 25,
            duration_secs: 45,
            next_cycle_unix: 1_000,
            waste_prob: 100.0, // > 1.0 -> eff_waste = 1.0
            ore_type_id: 1230,
            destination_flag: InventoryFlag::SpecializedOreHold, // flag 134 branch
        },
        DroneMiningState {
            drone_id: future_drone,
            asteroid_id: ast_id,
            ship_id: venture_ship_id,
            owner_char_id: char_id,
            solar_system_id: sys_id,
            yield_units: 10,
            duration_secs: 60,
            next_cycle_unix: 2_000,
            waste_prob: 0.0,
            ore_type_id: 1230,
            destination_flag: InventoryFlag::SpecializedIceHold, // flag 181
        },
    ] {
        sys_handle.upsert_drone_miner(state).await.unwrap();
    }

    step_repeating_drone_mining(&ctx, 1_000).await;

    assert_eq!(sys_handle.active_drone_miner(orphan_miner_drone), None);
    assert_eq!(sys_handle.active_drone_miner(missing_ast_drone), None);
    let missing_ast_state = drone_test_helpers::active_drone(&ctx, missing_ast_drone).unwrap();
    assert_eq!(missing_ast_state.activity_state, 0);
    assert!(missing_ast_state.target_id.is_none());
    assert_eq!(
        sys_handle.active_drone_miner(ore_hold_drone).unwrap().next_cycle_unix,
        1_045
    );
    assert_eq!(
        sys_handle.active_drone_miner(future_drone).unwrap().next_cycle_unix,
        2_000
    );
    // 25 mined + 25 wasted (from eff_waste = 1.0) -> 450 remaining
    assert_eq!(ctx.db.with_snapshot(|s| s.asteroids[&ast_id].quantity), 450);
}
