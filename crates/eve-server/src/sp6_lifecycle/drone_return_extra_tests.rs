//! Additional unit and mutation-killing tests for `drone_return`.

#![forbid(unsafe_code)]

use super::handle_cmd_return_bay;
use crate::router::ServerContext;
use crate::services::combat_crimewatch::{DroneMiningState, DroneSpaceState};
use crate::services::drone_test_helpers;
use eve_db::{InventoryFlag, InventoryItemRecord};
use eve_destiny::{Ball, CombatState, DamageVector, MovementMode};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use glam::DVec3;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

#[cfg(test)]
#[path = "drone_returning_and_mining_holds_tests.rs"]
mod drone_returning_and_mining_holds_tests;

pub(super) static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

pub(super) fn test_ctx() -> ServerContext {
    if let Some(sde) = SHARED_SDE.get() {
        ServerContext::with_sde_and_repository(
            Arc::clone(sde),
            Arc::new(eve_db::WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED)
    } else {
        let ctx = ServerContext::new();
        let _ = SHARED_SDE.set(Arc::clone(&ctx.sde));
        ctx
    }
}

pub(super) fn spawn_ball(ctx: &ServerContext, sys_id: u32, id: i64, type_id: u32, pos: DVec3) {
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

pub(super) fn make_drone_state(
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

async fn wait_for_scoop_claim(sys_handle: &crate::system_actor::SystemHandle, ball_id: i64) {
    for _ in 0..500 {
        let claimed = sys_handle
            .mutate_active_drones_with_claims(move |_, _, _, claimed| (false, claimed.contains_key(&ball_id)))
            .await
            .unwrap_or(false);
        if claimed {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    panic!("timed out waiting for scoop claim on {ball_id}");
}

async fn hold_db_lock(
    db: &Arc<eve_db::WorldRepository>,
) -> (tokio::sync::oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let db_hold = Arc::clone(db);
    let (ltx, lrx) = tokio::sync::oneshot::channel::<()>();
    let (rtx, rrx) = tokio::sync::oneshot::channel::<()>();
    let holder = tokio::task::spawn_blocking(move || {
        db_hold.with_mut_snapshot(|_| {
            let _ = ltx.send(());
            let _ = rrx.blocking_recv();
        });
    });
    lrx.await.unwrap();
    (rtx, holder)
}

fn setup_race_pilot(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    sys_id: u32,
    skill_lvl: u8,
) -> SessionState {
    let uid = ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters[&90_000_001].clone();
        let uid = ch.user_id;
        (ch.character_id, ch.solar_system_id, ch.active_ship_id, ch.station_id, ch.structure_id) =
            (char_id, sys_id, ship_id, None, None);
        snap.characters.insert(char_id, ch);
        let mut ship = InventoryItemRecord {
            item_id: ship_id, type_id: 593, owner_id: char_id, location_id: sys_id as i64,
            flag: InventoryFlag::None, quantity: 1, singleton: true, version: 1, ..Default::default()
        };
        ship.dynamic_attributes.extend([(283, 100.0), (1271, 25.0)]);
        snap.items.insert(ship_id, ship);
        snap.skills.entry(char_id).or_default().insert(3436, eve_db::TrainedSkillRecord {
            type_id: 3436, level: skill_lvl, skill_points: if skill_lvl <= 1 { 250.0 } else { 256_000.0 },
        });
        uid
    });
    spawn_ball(ctx, sys_id, ship_id, 593, DVec3::ZERO);
    SessionState {
        user_id: Some(uid), character_id: Some(char_id), ship_id: Some(ship_id),
        solar_system_id: Some(sys_id), ..Default::default()
    }
}

#[tokio::test]
async fn cmd_return_bay_error_guards_filter_variants_exact_2500m_and_capacity_check() {
    let ctx = test_ctx();
    let sys_id = 30_000_142;
    let char_id = 90_000_001;
    let ship_id = 920_000_001;

    // 1. Unauthenticated session rejected
    let mut unauth = SessionState::default();
    assert!(handle_cmd_return_bay(&ctx, &mut unauth, &[], &HashMap::new()).await.is_err());

    // 2. Character not in DB and session.ship_id is None -> NoActiveShip
    let mut no_ship_sess = SessionState {
        user_id: Some(1),
        character_id: Some(999_999_999),
        solar_system_id: Some(sys_id),
        ..Default::default()
    };
    assert_eq!(
        handle_cmd_return_bay(&ctx, &mut no_ship_sess, &[], &HashMap::new())
            .await
            .unwrap_err()
            .code,
        "NoActiveShip"
    );

    // 3. Docked in station or structure -> ShipNotInSpace
    let mut docked_station = SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        ship_id: Some(ship_id),
        station_id: Some(60_003_760),
        solar_system_id: Some(sys_id),
        ..Default::default()
    };
    let docked_station_err = handle_cmd_return_bay(&ctx, &mut docked_station, &[], &HashMap::new())
        .await
        .unwrap_err();
    assert_eq!(docked_station_err.code, "ShipNotInSpace");
    assert_eq!(
        docked_station_err.rejection_facts(),
        Some(&eve_proto::RejectionFacts::ShipNotInSpace {
            ship_id,
            char_id: Some(char_id),
            solar_system_id: Some(sys_id),
            action: "CmdReturnBay".into(),
        })
    );
    assert!(matches!(
        docked_station_err.to_client_error("entity", "CmdReturnBay"),
        eve_proto::ClientError::Rejected { key: eve_proto::UserErrorKey::CantShipNotPresent, .. }
    ));
    let mut docked_struct = SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        ship_id: Some(ship_id),
        structure_id: Some(1_000_000_000_001),
        solar_system_id: Some(sys_id),
        ..Default::default()
    };
    let docked_struct_err = handle_cmd_return_bay(&ctx, &mut docked_struct, &[], &HashMap::new())
        .await
        .unwrap_err();
    assert_eq!(docked_struct_err.code, "ShipNotInSpace");
    assert_eq!(
        docked_struct_err.rejection_facts(),
        Some(&eve_proto::RejectionFacts::ShipNotInSpace {
            ship_id,
            char_id: Some(char_id),
            solar_system_id: Some(sys_id),
            action: "CmdReturnBay".into(),
        })
    );
    assert!(matches!(
        docked_struct_err.to_client_error("entity", "CmdReturnBay"),
        eve_proto::ClientError::Rejected { key: eve_proto::UserErrorKey::CantShipNotPresent, .. }
    ));

    // 4. Missing solar_system_id -> NoSolarSystem
    let mut no_sys = SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        ship_id: Some(ship_id),
        ..Default::default()
    };
    assert_eq!(
        handle_cmd_return_bay(&ctx, &mut no_sys, &[], &HashMap::new())
            .await
            .unwrap_err()
            .code,
        "NoSolarSystem"
    );

    // Prepare ship in space and fallback session with ship_id = None (resolved from snap.characters).
    let sentry_2500 = 920_000_010;
    let sentry_item = 920_000_011;
    let out_of_ctrl_drone = 920_000_012;
    let kwarg_drone = 920_000_013;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.characters.get_mut(&char_id) {
            c.active_ship_id = ship_id;
            c.solar_system_id = sys_id;
            c.station_id = None;
            c.structure_id = None;
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 645, // Dominix with large drone bay
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        for (iid, tid) in [
            (sentry_item, 23561u32),
            (out_of_ctrl_drone, 2454u32),
            (kwarg_drone, 2454u32),
        ] {
            snap.items.insert(
                iid,
                InventoryItemRecord {
                    item_id: iid,
                    type_id: tid,
                    owner_id: char_id,
                    location_id: sys_id as i64,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });

    spawn_ball(&ctx, sys_id, ship_id, 645, DVec3::ZERO);
    // Exact 2_500.0m boundary for sentry drone (must be scooped, NOT error!)
    spawn_ball(&ctx, sys_id, sentry_2500, 23561, DVec3::new(2_500.0, 0.0, 0.0));
    // Beyond max_ctrl_range -> skipped
    spawn_ball(&ctx, sys_id, out_of_ctrl_drone, 2454, DVec3::new(500_000.0, 0.0, 0.0));
    // Disconnected drone (parent_ship_id == 0, owner_char_id == char_id) at 1_000m
    spawn_ball(&ctx, sys_id, kwarg_drone, 2454, DVec3::new(1_000.0, 0.0, 0.0));

    drone_test_helpers::seed_active_drones(
        &ctx,
        [
            make_drone_state(sentry_2500, sentry_item, 23561, char_id, ship_id, sys_id, true, 1),
            make_drone_state(
                out_of_ctrl_drone,
                out_of_ctrl_drone,
                2454,
                char_id,
                ship_id,
                sys_id,
                false,
                1,
            ),
            make_drone_state(kwarg_drone, kwarg_drone, 2454, char_id, 0, sys_id, false, 0),
        ],
    );
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    sys_handle
        .upsert_drone_miner(DroneMiningState {
            drone_id: sentry_2500,
            asteroid_id: 1,
            ship_id,
            owner_char_id: char_id,
            solar_system_id: sys_id,
            yield_units: 10,
            duration_secs: 60,
            next_cycle_unix: 99_999,
            waste_prob: 0.0,
            ore_type_id: 1230,
            destination_flag: InventoryFlag::Cargo,
        })
        .await
        .unwrap();

    let mut sess = SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        ship_id: None, // resolved from character active_ship_id
        solar_system_id: Some(sys_id),
        ..Default::default()
    };

    // Single PyRep::Integer filter matching drone_item_id (`sentry_item != sentry_2500`) at exact 2500m.
    handle_cmd_return_bay(&ctx, &mut sess, &[PyRep::Integer(sentry_item)], &HashMap::new())
        .await
        .expect("sentry at exact 2500m scooped");

    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&sentry_item].location_id, ship_id);
        assert_eq!(snap.items[&sentry_item].flag, InventoryFlag::DroneBay);
        assert_eq!(snap.items[&sentry_item].version, 2);
    });
    assert!(!drone_test_helpers::has_active_drone(&ctx, sentry_2500));
    assert_eq!(sys_handle.active_drone_miner(sentry_2500), None);

    // Recall via kwargs["droneIDs"] with Tuple filter; out_of_ctrl_drone is skipped, kwarg_drone scooped.
    let mut kw = HashMap::new();
    kw.insert(
        "droneIDs".to_string(),
        PyRep::Tuple(vec![
            PyRep::Integer(out_of_ctrl_drone),
            PyRep::Integer(kwarg_drone),
        ]),
    );
    handle_cmd_return_bay(&ctx, &mut sess, &[], &kw)
        .await
        .expect("recall via kwargs Tuple");

    let out_state = drone_test_helpers::active_drone(&ctx, out_of_ctrl_drone).unwrap();
    assert_eq!(out_state.activity_state, 1);
    assert!(!drone_test_helpers::has_active_drone(&ctx, kwarg_drone));
}

#[tokio::test]
async fn drone_scoop_bay_full_missing_items_abandon_reconnect_limits_and_mining_holds() {
    use super::{step_repeating_drone_mining, step_returning_drones};
    use crate::sp6_lifecycle::{handle_cmd_abandon_drone, handle_cmd_reconnect_to_drones};

    let ctx = test_ctx();
    let sys_id = 30_000_142u32;
    let char_id = 90_993_001i64;
    let ship_full_bay = 943_000_001i64;
    let ship_missing_drone = 943_000_002i64;
    let ghost_ship = 943_000_003i64;
    let d_bay_full = 943_000_010i64;
    let d_item_missing = 943_000_011i64;
    let d_ghost_ship = 943_000_012i64;
    let filler_drones = 943_000_013i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut c = snap.characters[&90_000_001].clone();
        c.character_id = char_id;
        c.user_id = char_id as u64;
        c.name = "DroneExtra".into();
        c.solar_system_id = sys_id;
        c.active_ship_id = ship_full_bay;
        c.station_id = None;
        c.structure_id = None;
        snap.characters.insert(char_id, c);
        snap.skills.entry(char_id).or_default().insert(
            3436,
            eve_db::TrainedSkillRecord {
                type_id: 3436,
                level: 2,
                skill_points: 1_415.0,
            },
        );
        // Rifter (587) has small/zero drone capacity or Ibis (606) / Tristan (593) with 10m3 drone bay
        for sid in [ship_full_bay, ship_missing_drone] {
            snap.items.insert(
                sid,
                InventoryItemRecord {
                    item_id: sid,
                    type_id: 593, // Tristan (40m3 drone bay)
                    owner_id: char_id,
                    location_id: sys_id as i64,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        // Fill ship_full_bay drone bay past 40m3 (10x 5m3 drones = 50m3)
        snap.items.insert(
            filler_drones,
            InventoryItemRecord {
                item_id: filler_drones,
                type_id: 2454,
                owner_id: char_id,
                location_id: ship_full_bay,
                flag: InventoryFlag::DroneBay,
                quantity: 10,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            d_bay_full,
            InventoryItemRecord {
                item_id: d_bay_full,
                type_id: 2454,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });

    spawn_ball(&ctx, sys_id, ship_full_bay, 593, DVec3::ZERO);
    spawn_ball(&ctx, sys_id, ship_missing_drone, 593, DVec3::new(100.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, ghost_ship, 593, DVec3::new(200.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, d_bay_full, 2454, DVec3::new(500.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, d_item_missing, 2454, DVec3::new(550.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, d_ghost_ship, 2454, DVec3::new(600.0, 0.0, 0.0));

    drone_test_helpers::seed_active_drones(
        &ctx,
        [
            make_drone_state(d_bay_full, d_bay_full, 2454, char_id, ship_full_bay, sys_id, false, 4),
            make_drone_state(d_item_missing, d_item_missing, 2454, char_id, ship_missing_drone, sys_id, false, 4),
            make_drone_state(d_ghost_ship, d_ghost_ship, 2454, char_id, ghost_ship, sys_id, false, 4),
        ],
    );

    // `step_returning_drones` exercises BayFull (`L179`, `196-200`) and ItemMissing (`L156`, `182`, `202-204`)
    step_returning_drones(&ctx).await;
    assert!(drone_test_helpers::has_active_drone(&ctx, d_bay_full)); // restored on BayFull
    assert!(!drone_test_helpers::has_active_drone(&ctx, d_item_missing)); // purged ItemMissing
    let abandoned_ghost = drone_test_helpers::active_drone(&ctx, d_ghost_ship)
        .expect("ghost ship drone abandoned in space rather than deleted");
    assert!(abandoned_ghost.is_abandoned);
    assert_eq!(abandoned_ghost.owner_char_id, 0);
    assert_eq!(abandoned_ghost.original_owner_char_id, char_id);
    assert_eq!(abandoned_ghost.parent_ship_id, 0);
    assert_eq!(abandoned_ghost.activity_state, 0);
    assert!(
        ctx.systems
            .get_or_spawn(sys_id)
            .get_ball_snapshot(d_ghost_ship)
            .await
            .unwrap()
            .is_some(),
        "abandoned drone ball must stay in space when parent ship disappears"
    );

    // `handle_cmd_abandon_drone` with PyRep::Integer single ID & `handle_cmd_reconnect_to_drones`
    // error branches (NoActiveShip, NoSolarSystem, empty reconnected -> finish_reconnect_drones(&[]),
    // OutOfRange > 250km, MaxDronesExceeded, InsufficientBandwidth)
    let mut sess = SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        ship_id: Some(ship_full_bay),
        solar_system_id: Some(sys_id),
        ..Default::default()
    };
    let _ = handle_cmd_abandon_drone(&ctx, &mut sess, &[PyRep::Integer(d_bay_full)], &HashMap::new())
        .await
        .unwrap();
    assert!(
        drone_test_helpers::active_drone(&ctx, d_bay_full)
            .unwrap()
            .is_abandoned
    );

    // Reconnect error guards
    let mut sess_no_ship = SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        solar_system_id: Some(sys_id),
        ..Default::default()
    };
    assert_eq!(
        handle_cmd_reconnect_to_drones(&ctx, &mut sess_no_ship, &[], &HashMap::new())
            .await
            .unwrap_err()
            .code,
        "NoActiveShip"
    );
    let mut sess_no_sys = SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        ship_id: Some(ship_full_bay),
        ..Default::default()
    };
    assert_eq!(
        handle_cmd_reconnect_to_drones(&ctx, &mut sess_no_sys, &[], &HashMap::new())
            .await
            .unwrap_err()
            .code,
        "NoSolarSystem"
    );

    // Empty candidate reconnect (`drone_reconnect_finish.rs:23`)
    let empty_rep = handle_cmd_reconnect_to_drones(
        &ctx,
        &mut sess,
        &[PyRep::Integer(999_888_777)],
        &HashMap::new(),
    )
    .await
    .unwrap();
    assert!(matches!(empty_rep, PyRep::Dict(_)));

    // Seed far abandoned drone (>250km) and active drones up to limit -> OutOfRange & MaxDronesExceeded / InsufficientBandwidth
    let d_far_aban = 943_000_020i64;
    let d_heavy_aban = 943_000_021i64;
    let d_extra_aban = 943_000_022i64;
    ctx.db.with_mut_snapshot(|snap| {
        for did in [d_far_aban, d_heavy_aban, d_extra_aban] {
            insert_drone_item(snap, did, 2454, char_id, sys_id as i64, InventoryFlag::None, 1, None);
        }
    });
    spawn_ball(&ctx, sys_id, d_far_aban, 2454, DVec3::new(300_000.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, d_heavy_aban, 2454, DVec3::new(500.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, d_extra_aban, 2454, DVec3::new(600.0, 0.0, 0.0));
    let mut st_far = make_drone_state(d_far_aban, d_far_aban, 2454, 0, 0, sys_id, false, 0);
    st_far.is_abandoned = true;
    st_far.original_owner_char_id = char_id;

    let mut st_heavy = make_drone_state(d_heavy_aban, d_heavy_aban, 2454, 0, 0, sys_id, false, 0);
    st_heavy.is_abandoned = true;
    st_heavy.original_owner_char_id = char_id;
    st_heavy.bandwidth_used = 500.0; // > Tristan ship_bw

    let mut st_ok = make_drone_state(d_extra_aban, d_extra_aban, 2454, 0, 0, sys_id, false, 0);
    st_ok.is_abandoned = true;
    st_ok.original_owner_char_id = char_id;
    drone_test_helpers::seed_active_drones(&ctx, [st_far, st_heavy, st_ok]);
    let rec_errs = handle_cmd_reconnect_to_drones(
        &ctx,
        &mut sess,
        &[PyRep::List(vec![
            PyRep::Integer(d_far_aban),
            PyRep::Integer(d_heavy_aban),
        ])],
        &HashMap::new(),
    )
    .await
    .unwrap();
    let rec_str = format!("{rec_errs:?}");
    assert!(
        rec_str.contains("OutOfRange") && rec_str.contains("InsufficientBandwidth"),
        "unexpected reconnect errs: {rec_str}"
    );

    // Saturate max_drones_allowed (2) then reconnect d_extra_aban -> MaxDronesExceeded
    drone_test_helpers::seed_active_drones(
        &ctx,
        [943_000_023i64, 943_000_024i64].into_iter().map(|active_id| {
            let mut st = make_drone_state(active_id, active_id, 2454, char_id, ship_full_bay, sys_id, false, 1);
            st.bandwidth_used = 1.0;
            st
        }),
    );
    let max_err = handle_cmd_reconnect_to_drones(
        &ctx,
        &mut sess,
        &[PyRep::List(vec![PyRep::Integer(d_extra_aban)])],
        &HashMap::new(),
    )
    .await
    .unwrap();
    assert!(format!("{max_err:?}").contains("MaxDronesExceeded"));

    // Repeating drone mining missing asteroid error branch + specialized hold flags (134, 135, 181) (`drone_return.rs:506-549`)
    let d_mine_err = 943_000_030i64;
    let d_mine_hold = 943_000_031i64;
    spawn_ball(&ctx, sys_id, d_mine_err, 32787, DVec3::new(500.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, d_mine_hold, 32787, DVec3::new(600.0, 0.0, 0.0));
    drone_test_helpers::seed_active_drones(
        &ctx,
        [
            make_drone_state(d_mine_err, d_mine_err, 32787, char_id, ship_full_bay, sys_id, false, 1),
            make_drone_state(d_mine_hold, d_mine_hold, 32787, char_id, ship_full_bay, sys_id, false, 1),
        ],
    );
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    sys_handle
        .upsert_drone_miner(DroneMiningState {
            drone_id: d_mine_err,
            asteroid_id: 999_777_666, // missing asteroid triggers mine_asteroid Err (`L536-549`)
            ship_id: ship_full_bay,
            owner_char_id: char_id,
            solar_system_id: sys_id,
            yield_units: 1,
            duration_secs: 60,
            next_cycle_unix: 1,
            waste_prob: 0.0,
            ore_type_id: 1230,
            destination_flag: InventoryFlag::Cargo,
        })
        .await
        .unwrap();
    sys_handle
        .upsert_drone_miner(DroneMiningState {
            drone_id: d_mine_hold,
            asteroid_id: 999_777_666,
            ship_id: ship_full_bay,
            owner_char_id: char_id,
            solar_system_id: sys_id,
            yield_units: 1,
            duration_secs: 60,
            next_cycle_unix: 1,
            waste_prob: 0.0,
            ore_type_id: 1230,
            destination_flag: InventoryFlag::from_u16(181),
        })
        .await
        .unwrap();
    step_repeating_drone_mining(&ctx, 5_000).await;
    assert_eq!(sys_handle.active_drone_miner(d_mine_err), None);
    assert_eq!(sys_handle.active_drone_miner(d_mine_hold), None);
    assert_eq!(
        drone_test_helpers::active_drone(&ctx, d_mine_err)
            .unwrap()
            .activity_state,
        0
    );
}

#[tokio::test]
async fn returning_drones_abandon_on_ship_death_dock_cross_system_and_scoop_rejects_invalid_targets() {
    use super::{handle_cmd_return_bay, step_returning_drones};

    let ctx = test_ctx();
    let sys_id = 30_000_142u32;
    let other_sys_id = 30_000_144u32;
    let station_id = 60_003_760i64;
    let char1 = 90_994_001i64;
    let char2 = 90_994_002i64;
    let char3 = 90_994_003i64;
    let char4 = 90_994_004i64;
    let ship1 = 944_000_001i64;
    let ship2 = 944_000_002i64;
    let ship3 = 944_000_003i64;
    let ship4 = 944_000_004i64;
    let d1 = 944_000_011i64;
    let d2 = 944_000_012i64;
    let d3 = 944_000_013i64;
    let d4 = 944_000_014i64;

    ctx.db.with_mut_snapshot(|snap| {
        for (cid, sid, st_opt, cur_sys) in [
            (char1, ship1, None, sys_id),
            (char2, ship2, Some(station_id), sys_id),
            (char3, ship3, None, other_sys_id),
            (char4, ship4, None, sys_id),
        ] {
            let mut c = snap.characters[&90_000_001].clone();
            c.character_id = cid;
            c.user_id = cid as u64;
            c.name = format!("DroneRetPilot-{cid}");
            c.solar_system_id = cur_sys;
            c.active_ship_id = sid;
            c.station_id = st_opt;
            c.structure_id = None;
            snap.characters.insert(cid, c);
        }
        // ship1 intentionally removed/absent from DB to simulate parent ship destruction mid-return
        snap.items.insert(
            ship2,
            InventoryItemRecord {
                item_id: ship2,
                type_id: 593,
                owner_id: char2,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            ship3,
            InventoryItemRecord {
                item_id: ship3,
                type_id: 593,
                owner_id: char3,
                location_id: other_sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            ship4,
            InventoryItemRecord {
                item_id: ship4,
                type_id: 593,
                owner_id: char4,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        for (did, oid) in [(d1, char1), (d2, char2), (d3, char3), (d4, char4)] {
            snap.items.insert(
                did,
                InventoryItemRecord {
                    item_id: did,
                    type_id: 2454,
                    owner_id: oid,
                    location_id: sys_id as i64,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    // Spawn ship4 (only in-space valid ship) + all 4 returning drone balls
    spawn_ball(&ctx, sys_id, ship4, 593, DVec3::ZERO);
    spawn_ball(&ctx, sys_id, d1, 2454, DVec3::new(100.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, d2, 2454, DVec3::new(200.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, d3, 2454, DVec3::new(300.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, d4, 2454, DVec3::new(10_000.0, 0.0, 0.0)); // > 2500m from ship4

    // CmdReturnBay when ship ball is absent rejects ShipNotInSpace without deleting d1
    let mut sess_destroyed = SessionState {
        user_id: Some(char1 as u64),
        character_id: Some(char1),
        ship_id: Some(ship1),
        solar_system_id: Some(sys_id),
        ..Default::default()
    };
    drone_test_helpers::seed_active_drones(
        &ctx,
        [
            make_drone_state(d1, d1, 2454, char1, ship1, sys_id, false, 4),
            make_drone_state(d2, d2, 2454, char2, ship2, sys_id, false, 4),
            make_drone_state(d3, d3, 2454, char3, ship3, sys_id, false, 4),
            make_drone_state(d4, d4, 2454, char4, ship4, sys_id, false, 4),
        ],
    );
    let destroyed_err = handle_cmd_return_bay(&ctx, &mut sess_destroyed, &[PyRep::Integer(d1)], &HashMap::new())
        .await
        .unwrap_err();
    assert_eq!(destroyed_err.code, "ShipNotInSpace");
    assert_eq!(
        destroyed_err.rejection_facts(),
        Some(&eve_proto::RejectionFacts::ShipNotInSpace {
            ship_id: ship1,
            char_id: Some(char1),
            solar_system_id: Some(sys_id),
            action: "CmdReturnBay".into(),
        })
    );
    assert!(matches!(
        destroyed_err.to_client_error("entity", "CmdReturnBay"),
        eve_proto::ClientError::Rejected { key: eve_proto::UserErrorKey::CantShipNotPresent, .. }
    ));

    // Try atomic scoop on out-of-range returning drone d4 -> keeps d4 controlled & returning
    let d4_state = drone_test_helpers::active_drone(&ctx, d4).unwrap();
    assert!(!super::try_atomic_scoop_drone(&ctx, &sys_handle, &d4_state, ship4).await);
    let cur4 = drone_test_helpers::active_drone(&ctx, d4)
        .expect("out-of-range drone restored");
    assert!(!cur4.is_abandoned);
    assert_eq!(cur4.parent_ship_id, ship4);
    assert_eq!(cur4.activity_state, 4);
    assert_eq!(ctx.db.get_item(d4).unwrap().location_id, sys_id as i64);

    // Try atomic scoop on cross-system ship d3 -> abandons d3 in space without deleting or scooping
    let d3_state = drone_test_helpers::active_drone(&ctx, d3).unwrap();
    assert!(!super::try_atomic_scoop_drone(&ctx, &sys_handle, &d3_state, ship3).await);

    // Step returning drones -> abandons d1 (destroyed ship) and d2 (docked ship), keeps d4 controlled
    step_returning_drones(&ctx).await;
    for (did, orig_owner) in [(d1, char1), (d2, char2), (d3, char3)] {
        let st = drone_test_helpers::active_drone(&ctx, did)
            .unwrap_or_else(|| panic!("drone {did} must remain abandoned in space"));
        assert!(st.is_abandoned);
        assert_eq!(st.owner_char_id, 0);
        assert_eq!(st.original_owner_char_id, orig_owner);
        assert_eq!(st.parent_ship_id, 0);
        assert_eq!(st.activity_state, 0);
        let item = ctx.db.get_item(did).unwrap();
        assert_eq!(item.location_id, sys_id as i64);
        assert_eq!(item.flag, InventoryFlag::None);
    }
    let st4 = drone_test_helpers::active_drone(&ctx, d4)
        .expect("valid far returning drone remains controlled");
    assert!(!st4.is_abandoned);
    assert_eq!(st4.parent_ship_id, ship4);
    for did in [d1, d2, d3, d4] {
        assert!(sys_handle.get_ball_snapshot(did).await.unwrap().is_some());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drone_return_and_scoop_use_surface_range_fail_closed_and_block_destroyed_resurrection() {
    use super::step_returning_drones;
    use crate::services::combat_crimewatch::combat_npcs_drones::{
        apply_damage_to_drone_in_space, handle_npcs_drones,
    };

    let ctx = test_ctx();
    let sys_id = 30_000_142u32;
    let char_id = 90_995_001i64;
    let titan_ship = 955_000_001i64;
    let d_sentry = 955_000_011i64;
    let d_mobile = 955_000_012i64;
    let d_scoop_ok = 955_000_013i64;
    let d_scoop_far = 955_000_014i64;
    let d_no_ball = 955_000_015i64;
    let d_killed_claimed_ball = 955_000_016i64;
    let d_killed_claimed_item = 955_000_116i64;
    let d_killed_direct_ball = 955_000_017i64;
    let d_killed_direct_item = 955_000_117i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut c = snap.characters[&90_000_001].clone();
        c.character_id = char_id;
        c.user_id = char_id as u64;
        c.name = "TitanDronePilot".into();
        c.solar_system_id = sys_id;
        c.active_ship_id = titan_ship;
        c.station_id = None;
        c.structure_id = None;
        snap.characters.insert(char_id, c);

        // 593 Tristan carries a 40 m3 drone bay (enough for 5 m3 test drones) while spawned with radius 3_000 m.
        snap.items.insert(
            titan_ship,
            InventoryItemRecord {
                item_id: titan_ship,
                type_id: 593,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        for (iid, tid) in [
            (d_sentry, 2454u32),
            (d_mobile, 2454u32),
            (d_scoop_ok, 2454u32),
            (d_scoop_far, 2454u32),
            (d_no_ball, 2454u32),
            (d_killed_claimed_item, 2454u32),
            (d_killed_direct_item, 2454u32),
        ] {
            snap.items.insert(
                iid,
                InventoryItemRecord {
                    item_id: iid,
                    type_id: tid,
                    owner_id: char_id,
                    location_id: sys_id as i64,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        super::super::record_drone_ball_meta_in_snap(
            snap,
            d_killed_claimed_item,
            d_killed_claimed_ball,
        );
        super::super::record_drone_ball_meta_in_snap(
            snap,
            d_killed_direct_item,
            d_killed_direct_ball,
        );
    });

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    // `get_or_spawn` auto-hydrates in-space `snap.items` into ballpark; remove `d_no_ball` so its ball is genuinely absent.
    let _ = sys_handle.remove_ball(d_no_ball).await;
    assert!(sys_handle.get_ball_snapshot(d_no_ball).await.unwrap().is_none());
    sys_handle.try_spawn_ball_with_combat(
        Ball {
            id: titan_ship,
            type_id: 593,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 100.0,
            inertia: 1.5,
            mass: 50_000_000.0,
            radius: 3_000.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
        CombatState::default(),
    );
    // All within surface_distance <= 2_500 m (center_distance = 4_500 m > 2_500 m) except d_scoop_far (surface = 2_600 m)
    spawn_ball(&ctx, sys_id, d_sentry, 2454, DVec3::new(4_500.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, d_mobile, 2454, DVec3::new(4_500.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, d_scoop_ok, 2454, DVec3::new(4_500.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, d_scoop_far, 2454, DVec3::new(5_650.0, 0.0, 0.0));
    // Give d_killed_claimed_ball and d_killed_direct_ball finite HP so apply_damage_to_drone_in_space destroys them.
    for bid in [d_killed_claimed_ball, d_killed_direct_ball] {
        sys_handle.try_spawn_ball_with_combat(
            Ball {
                id: bid,
                type_id: 2454,
                position: DVec3::new(3_500.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 500.0,
                inertia: 1.5,
                mass: 5_000.0,
                radius: 10.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState {
                shield_hp: 10.0,
                max_shield_hp: 10.0,
                armor_hp: 10.0,
                max_armor_hp: 10.0,
                structure_hp: 10.0,
                max_structure_hp: 10.0,
                ..CombatState::default()
            },
        );
    }

    drone_test_helpers::seed_active_drones(
        &ctx,
        [
            make_drone_state(d_sentry, d_sentry, 2454, char_id, titan_ship, sys_id, true, 0),
            make_drone_state(d_mobile, d_mobile, 2454, char_id, titan_ship, sys_id, false, 4),
            make_drone_state(d_scoop_ok, d_scoop_ok, 2454, char_id, titan_ship, sys_id, false, 0),
            make_drone_state(d_scoop_far, d_scoop_far, 2454, char_id, titan_ship, sys_id, false, 0),
            make_drone_state(d_no_ball, d_no_ball, 2454, char_id, titan_ship, sys_id, false, 4),
            make_drone_state(
                d_killed_direct_ball,
                d_killed_direct_item,
                2454,
                char_id,
                titan_ship,
                sys_id,
                false,
                0,
            ),
        ],
    );

    let mut sess = SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        ship_id: Some(titan_ship),
        solar_system_id: Some(sys_id),
        ..Default::default()
    };

    // 1. Capital hull surface range allows immediate sentry return + mobile step_returning_drones scoop + ScoopToDroneBay
    handle_cmd_return_bay(&ctx, &mut sess, &[PyRep::Integer(d_sentry)], &HashMap::new())
        .await
        .expect("sentry within 2500m hull surface of 3000m capital succeeds");
    step_returning_drones(&ctx).await;

    let scoop_ok_res = handle_npcs_drones(
        &ctx,
        &mut sess,
        "ship",
        "ScoopToDroneBay",
        &[PyRep::Integer(d_scoop_ok)],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .expect("ScoopToDroneBay within capital hull surface range succeeds");
    assert_eq!(scoop_ok_res.dict_get("scoopedDroneItemID").and_then(PyRep::as_i64), Some(d_scoop_ok));

    let scoop_far_err = handle_npcs_drones(
        &ctx,
        &mut sess,
        "ship",
        "ScoopToDroneBay",
        &[PyRep::Integer(d_scoop_far)],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(scoop_far_err.code, "OutOfScoopRange");

    ctx.db.with_snapshot(|snap| {
        for scooped in [d_sentry, d_mobile, d_scoop_ok] {
            let it = &snap.items[&scooped];
            assert_eq!(it.location_id, titan_ship);
            assert_eq!(it.flag, InventoryFlag::DroneBay);
        }
        assert_eq!(snap.items[&d_scoop_far].flag, InventoryFlag::None);
    });

    // 2. try_atomic_scoop_drone fails closed when drone_ball_opt is None (never moves to DroneBay)
    let no_ball_state = drone_test_helpers::active_drone(&ctx, d_no_ball)
        .expect("d_no_ball must remain in active space drones when drone ball is absent");
    assert!(!super::try_atomic_scoop_drone(&ctx, &sys_handle, &no_ball_state, titan_ship).await);
    ctx.db.with_snapshot(|snap| {
        let it = &snap.items[&d_no_ball];
        assert_eq!(it.location_id, sys_id as i64);
        assert_eq!(it.flag, InventoryFlag::None);
    });

    // 3a. Concurrent kill after active space drone claim still deletes DB item and marks item destroyed
    let (_, claimed_destroyed) = apply_damage_to_drone_in_space(
        &ctx,
        sys_id,
        d_killed_claimed_ball,
        DamageVector::new(1_000.0, 1_000.0, 1_000.0, 1_000.0),
    )
    .await;
    assert!(claimed_destroyed);
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&d_killed_claimed_item), "destroyed drone item must be deleted even if claimed from runtime map");
        assert!(snap
            .combat_crimewatch_state
            .is_recently_destroyed_item_id(d_killed_claimed_ball));
        assert!(snap
            .combat_crimewatch_state
            .is_recently_destroyed_item_id(d_killed_claimed_item));
    });

    // 3b. ScoopToDroneBay and try_atomic_scoop_drone both refuse recently destroyed drones even if a stale item row remains
    let (_, direct_destroyed) = apply_damage_to_drone_in_space(
        &ctx,
        sys_id,
        d_killed_direct_ball,
        DamageVector::new(1_000.0, 1_000.0, 1_000.0, 1_000.0),
    )
    .await;
    assert!(direct_destroyed);

    // Re-seed stale ball + item row for killed IDs to prove recently_destroyed gate rejects before DB move
    spawn_ball(&ctx, sys_id, d_killed_direct_ball, 2454, DVec3::new(3_500.0, 0.0, 0.0));
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            d_killed_direct_item,
            InventoryItemRecord {
                item_id: d_killed_direct_item,
                type_id: 2454,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        super::super::record_drone_ball_meta_in_snap(snap, d_killed_direct_item, d_killed_direct_ball);
    });
    let scoop_killed_err = handle_npcs_drones(
        &ctx,
        &mut sess,
        "ship",
        "ScoopToDroneBay",
        &[PyRep::Integer(d_killed_direct_ball)],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(scoop_killed_err.code, "DroneNotInSpace");
    ctx.db.with_snapshot(|snap| {
        assert!(
            !snap.items.contains_key(&d_killed_direct_item),
            "ScoopToDroneBay must persist destroyed drone purge rather than rolling back"
        );
        assert!(
            !snap.sp6_lifecycle.space_object_meta.contains_key(&d_killed_direct_item),
            "ScoopToDroneBay must persist destroyed drone space_object_meta purge"
        );
    });
    let fake_claimed_state = make_drone_state(
        d_killed_direct_ball,
        d_killed_direct_item,
        2454,
        char_id,
        titan_ship,
        sys_id,
        false,
        4,
    );
    assert!(!super::try_atomic_scoop_drone(&ctx, &sys_handle, &fake_claimed_state, titan_ship).await);
    ctx.db.with_snapshot(|snap| {
        assert!(
            snap.items.get(&d_killed_direct_item).is_none_or(|it| it.flag != InventoryFlag::DroneBay),
            "recently destroyed drone must never resurrect into DroneBay"
        );
    });

    // Exercise the in-transaction DestroyedPurged commit branch directly: an un-claimed/abandoned
    // drone ball whose resolved `drone_item_id` (not `drone_ball_id`) is in persisted tombstones
    // bypasses the pre-tx runtime ball check and must still commit its DB purge on `DroneNotInSpace`.
    let d_persisted_ball = d_killed_direct_ball + 10;
    let d_persisted_item = d_killed_direct_item + 10;
    spawn_ball(&ctx, sys_id, d_persisted_ball, 2454, DVec3::new(3_500.0, 0.0, 0.0));
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            d_persisted_item,
            InventoryItemRecord {
                item_id: d_persisted_item,
                type_id: 2454,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        super::super::record_drone_ball_meta_in_snap(snap, d_persisted_item, d_persisted_ball);
        snap.combat_crimewatch_state
            .record_destroyed_item_id(d_persisted_item);
    });
    let persisted_scoop_err = handle_npcs_drones(
        &ctx,
        &mut sess,
        "ship",
        "ScoopToDroneBay",
        &[PyRep::Integer(d_persisted_ball)],
        &HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(persisted_scoop_err.code, "DroneNotInSpace");
    assert!(sys_handle.get_ball_snapshot(d_persisted_ball).await.unwrap().is_none());
    ctx.db.with_snapshot(|snap| {
        assert!(
            !snap.items.contains_key(&d_persisted_item),
            "ScoopToDroneBay DestroyedPurged branch must commit destroyed drone item purge"
        );
        assert!(
            !snap.sp6_lifecycle.space_object_meta.contains_key(&d_persisted_item),
            "ScoopToDroneBay DestroyedPurged branch must commit destroyed drone meta purge"
        );
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn launched_active_drone_cannot_be_stolen_during_return_or_scoop_race() {
    use crate::services::combat_crimewatch::combat_npcs_drones::handle_npcs_drones;

    let ctx = Arc::new(test_ctx());
    let sys_id = 30_000_142u32;
    let owner_char = 90_996_001i64;
    let owner_ship = 956_000_001i64;
    let thief_char = 90_996_002i64;
    let thief_ship = 956_000_002i64;
    let drone_stack_id = 956_000_101i64;

    ctx.db.with_mut_snapshot(|snap| {
        let base_char = snap.characters[&90_000_001].clone();
        for (cid, sid, name) in [
            (owner_char, owner_ship, "ActiveDroneOwner"),
            (thief_char, thief_ship, "ActiveDroneThief"),
        ] {
            let mut ch = base_char.clone();
            ch.character_id = cid;
            ch.user_id = cid as u64;
            ch.name = name.into();
            ch.solar_system_id = sys_id;
            ch.active_ship_id = sid;
            ch.station_id = None;
            ch.structure_id = None;
            snap.characters.insert(cid, ch);

            snap.items.insert(
                sid,
                InventoryItemRecord {
                    item_id: sid,
                    type_id: 593,
                    owner_id: cid,
                    location_id: sys_id as i64,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            snap.skills.entry(cid).or_default().insert(
                3436,
                eve_db::TrainedSkillRecord {
                    type_id: 3436,
                    level: 2,
                    skill_points: 1_415.0,
                },
            );
        }
        snap.items.insert(
            drone_stack_id,
            InventoryItemRecord {
                item_id: drone_stack_id,
                type_id: 2454,
                owner_id: owner_char,
                location_id: owner_ship,
                flag: InventoryFlag::DroneBay,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    for sid in [owner_ship, thief_ship] {
        spawn_ball(&ctx, sys_id, sid, 593, DVec3::ZERO);
    }

    let mut owner_sess = SessionState {
        user_id: Some(owner_char as u64),
        character_id: Some(owner_char),
        ship_id: Some(owner_ship),
        solar_system_id: Some(sys_id),
        ..Default::default()
    };
    let mut thief_sess = SessionState {
        user_id: Some(thief_char as u64),
        character_id: Some(thief_char),
        ship_id: Some(thief_ship),
        solar_system_id: Some(sys_id),
        ..Default::default()
    };
    let kw = HashMap::new();

    // Pilot A launches active drone (`LaunchDrones` sets `space_object_meta[drone_id].drone_ball_id`)
    let PyRep::List(launched) = handle_npcs_drones(
        &ctx,
        &mut owner_sess,
        "ship",
        "LaunchDrones",
        &[PyRep::List(vec![PyRep::Integer(drone_stack_id)])],
        &kw,
    )
    .await
    .unwrap()
    .expect("LaunchDrones succeeds")
    else {
        panic!("expected LaunchDrones ID list");
    };
    let drone_bid = launched[0].as_i64().unwrap();
    let drone_item_id = drone_test_helpers::active_drone(&ctx, drone_bid)
        .unwrap()
        .drone_item_id;
    let _ = sys_handle.set_ball_position(drone_bid, DVec3::new(500.0, 0.0, 0.0)).await;

    // Confirm space_object_meta has drone_ball_id populated, yet Pilot B CANNOT scoop it as "abandoned"
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            snap.sp6_lifecycle
                .space_object_meta
                .get(&drone_item_id)
                .and_then(|m| m.drone_ball_id),
            Some(drone_bid)
        );
    });
    let thief_pre_err = handle_npcs_drones(
        &ctx,
        &mut thief_sess,
        "ship",
        "ScoopToDroneBay",
        &[PyRep::Integer(drone_bid)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(thief_pre_err.code, "DroneOwnedByOther");

    // Race Pilot A `CmdReturnBay` (calls `try_atomic_scoop_drone`) against Pilot B `ScoopToDroneBay`
    // across multiple iterations (including re-launch) — Pilot B must NEVER steal Pilot A's active drone.
    let mut cur_bid = drone_bid;
    let mut cur_item = drone_item_id;
    for iter in 0..8 {
        let _ = sys_handle.set_ball_position(cur_bid, DVec3::new(500.0, 0.0, 0.0)).await;
        let c1 = Arc::clone(&ctx);
        let c2 = Arc::clone(&ctx);
        let mut s1 = owner_sess.clone();
        let mut s2 = thief_sess.clone();
        let ret_args = [PyRep::List(vec![PyRep::Integer(cur_bid)])];
        let scoop_args = [PyRep::Integer(cur_bid)];
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let b1 = Arc::clone(&barrier);
        let b2 = Arc::clone(&barrier);
        let (ret_res, thief_res) = tokio::join!(
            async move {
                b1.wait().await;
                handle_cmd_return_bay(&c1, &mut s1, &ret_args, &HashMap::new()).await
            },
            async move {
                b2.wait().await;
                handle_npcs_drones(&c2, &mut s2, "ship", "ScoopToDroneBay", &scoop_args, &HashMap::new()).await
            }
        );
        assert!(ret_res.is_ok(), "iter {iter}: owner CmdReturnBay failed: {ret_res:?}");
        let thief_err = thief_res
            .expect("handled")
            .expect_err("thief ScoopToDroneBay must NEVER succeed against active owner return");
        assert!(
            matches!(thief_err.code.as_str(), "DroneOwnedByOther" | "DroneNotInSpace"),
            "iter {iter}: unexpected thief error {:?}",
            thief_err
        );
        ctx.db.with_snapshot(|snap| {
            let it = &snap.items[&cur_item];
            assert_eq!(it.location_id, owner_ship);
            assert_eq!(it.flag, InventoryFlag::DroneBay);
            assert_eq!(it.owner_id, owner_char);
        });

        let PyRep::List(relaunched) = handle_npcs_drones(
            &ctx,
            &mut owner_sess,
            "ship",
            "LaunchDrones",
            &[PyRep::List(vec![PyRep::Integer(cur_item)])],
            &kw,
        )
        .await
        .unwrap()
        .expect("re-launch succeeds")
        else {
            panic!("expected LaunchDrones ID list");
        };
        cur_bid = relaunched[0].as_i64().unwrap();
        cur_item = drone_test_helpers::active_drone(&ctx, cur_bid)
            .unwrap()
            .drone_item_id;
    }

    // Once Pilot A genuinely abandons the active drone (`CmdAbandonDrone`), Pilot B CAN scoop it.
    let _ = sys_handle.set_ball_position(cur_bid, DVec3::new(500.0, 0.0, 0.0)).await;
    super::handle_cmd_abandon_drone(&ctx, &mut owner_sess, &[PyRep::Integer(cur_bid)], &kw)
        .await
        .expect("CmdAbandonDrone succeeds");
    let ok_thief = handle_npcs_drones(
        &ctx,
        &mut thief_sess,
        "ship",
        "ScoopToDroneBay",
        &[PyRep::Integer(cur_bid)],
        &kw,
    )
    .await
    .unwrap()
    .expect("ScoopToDroneBay on genuinely abandoned drone succeeds");
    assert_eq!(
        ok_thief.dict_get("scoopedDroneItemID").and_then(PyRep::as_i64),
        Some(cur_item)
    );
    assert_eq!(
        ok_thief.dict_get("newOwnerID").and_then(PyRep::as_i64),
        Some(thief_char)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scoop_to_drone_bay_and_atomic_return_handle_concurrent_races_and_docking() {
    use crate::services::combat_crimewatch::combat_npcs_drones::{
        handle_npcs_drones, move_drone_item_to_bay_in_snap,
    };

    let ctx = Arc::new(test_ctx());
    let sys_id = 30_000_142u32;
    let char_id = 90_000_001i64;
    let ship_id = 920_009_001i64;
    let d_race = 920_009_101i64;
    let d_dock = 920_009_102i64;
    let d_cargo = 920_009_103i64;

    let uid = ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).expect("demo character");
        ch.active_ship_id = ship_id;
        ch.solar_system_id = sys_id;
        ch.station_id = None;
        ch.structure_id = None;
        let uid = ch.user_id;
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 645, // Dominix (large drone bay + bandwidth)
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        for id in [d_race, d_dock, d_cargo] {
            snap.items.insert(
                id,
                InventoryItemRecord {
                    item_id: id,
                    type_id: 2454,
                    owner_id: char_id,
                    location_id: sys_id as i64,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        uid
    });
    ctx.db
        .acquire_online_lock_with_computer_hash(
            uid,
            1,
            Some(char_id),
            None,
            true,
            ctx.now_unix(),
        )
        .expect("register online");

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    spawn_ball(&ctx, sys_id, ship_id, 645, DVec3::ZERO);
    for id in [d_race, d_dock, d_cargo] {
        spawn_ball(&ctx, sys_id, id, 2454, DVec3::new(500.0, 0.0, 0.0));
    }

    drone_test_helpers::seed_active_drones(
        &ctx,
        [d_race, d_dock, d_cargo]
            .into_iter()
            .map(|id| make_drone_state(id, id, 2454, char_id, ship_id, sys_id, false, 1)),
    );

    let mut owner_sess = SessionState::default();
    owner_sess.user_id = Some(uid);
    owner_sess.character_id = Some(char_id);
    owner_sess.ship_id = Some(ship_id);
    owner_sess.solar_system_id = Some(sys_id);
    let kw = HashMap::new();

    // 1. Overlapping concurrent `ScoopToDroneBay` calls gated behind `db.with_mut_snapshot` lock:
    //    exactly one succeeds, one returns `DroneNotInSpace`, and NO zombie remains in active space drones.
    {
        let db_hold = Arc::clone(&ctx.db);
        let (locked_tx, locked_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let holder = tokio::task::spawn_blocking(move || {
            db_hold.with_mut_snapshot(|_snap| {
                let _ = locked_tx.send(());
                let _ = release_rx.blocking_recv();
            });
        });
        locked_rx.await.unwrap();

        let (e1_tx, e1_rx) = tokio::sync::oneshot::channel::<()>();
        let (e2_tx, e2_rx) = tokio::sync::oneshot::channel::<()>();
        let c1 = Arc::clone(&ctx);
        let c2 = Arc::clone(&ctx);
        let mut s1 = owner_sess.clone();
        let mut s2 = owner_sess.clone();
        let k1 = kw.clone();
        let k2 = kw.clone();

        let t1 = tokio::spawn(async move {
            let _ = e1_tx.send(());
            handle_npcs_drones(&c1, &mut s1, "ship", "ScoopToDroneBay", &[PyRep::Integer(d_race)], &k1)
                .await
        });
        let t2 = tokio::spawn(async move {
            let _ = e2_tx.send(());
            handle_npcs_drones(&c2, &mut s2, "ship", "ScoopToDroneBay", &[PyRep::Integer(d_race)], &k2)
                .await
        });
        e1_rx.await.unwrap();
        e2_rx.await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let _ = sys_handle.get_ball_snapshot(ship_id).await;
        let _ = release_tx.send(());
        holder.await.unwrap();

        let r1 = t1.await.unwrap().expect("t1 handled");
        let r2 = t2.await.unwrap().expect("t2 handled");
        match (r1, r2) {
            (Ok(_), Err(e)) | (Err(e), Ok(_)) => assert_eq!(e.code, "DroneNotInSpace"),
            other => panic!("expected exactly one Ok and one DroneNotInSpace, got {other:?}"),
        }
        ctx.db.with_snapshot(|snap| {
            let it = &snap.items[&d_race];
            assert_eq!(it.location_id, ship_id);
            assert_eq!(it.flag, InventoryFlag::DroneBay);
            assert_eq!(it.owner_id, char_id);
        });
        assert!(
            !drone_test_helpers::has_active_drone(&ctx, d_race),
            "losing ScoopToDroneBay must NOT re-insert zombie active drone"
        );
        assert_eq!(sys_handle.drone_next_ready_unix(d_race), None);
    }

    // 2. Direct `F-1489-R3-02` unit check on `move_drone_item_to_bay_in_snap` + `try_atomic_scoop_drone`
    //    race where the drone item is moved to ship Cargo (ball still present in space) while returning.
    {
        ctx.db.with_mut_snapshot(|snap| {
            assert!(
                !move_drone_item_to_bay_in_snap(
                    snap,
                    d_race,
                    d_race,
                    sys_id,
                    Some(char_id),
                    ship_id,
                    false,
                ),
                "item already in DroneBay must be rejected"
            );
            assert!(
                !move_drone_item_to_bay_in_snap(
                    snap,
                    d_cargo,
                    d_cargo,
                    sys_id + 1,
                    Some(char_id),
                    ship_id,
                    false,
                ),
                "item in different solar system must be rejected"
            );
            assert_eq!(snap.items[&d_cargo].flag, InventoryFlag::None);
            assert_eq!(snap.items[&d_cargo].location_id, sys_id as i64);
        });

        let state_cargo = drone_test_helpers::active_drone(&ctx, d_cargo).unwrap();
        let db_hold = Arc::clone(&ctx.db);
        let (locked_tx, locked_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let holder = tokio::task::spawn_blocking(move || {
            db_hold.with_mut_snapshot(|snap| {
                let _ = locked_tx.send(());
                let _ = release_rx.blocking_recv();
                if let Some(it) = snap.items.get_mut(&d_cargo) {
                    it.location_id = ship_id;
                    it.flag = InventoryFlag::Cargo;
                }
            });
        });
        locked_rx.await.unwrap();
        let _ = ctx.drain_notifications_for_char(char_id);

        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let c_ret = Arc::clone(&ctx);
        let sys_ret = sys_handle.clone();
        let ret_task = tokio::spawn(async move {
            let _ = entered_tx.send(());
            super::try_atomic_scoop_drone(&c_ret, &sys_ret, &state_cargo, ship_id).await
        });
        entered_rx.await.unwrap();
        wait_for_scoop_claim(&sys_handle, d_cargo).await;
        let _ = release_tx.send(());
        holder.await.unwrap();

        let scooped = ret_task.await.unwrap();
        assert!(!scooped, "try_atomic_scoop_drone must return false when item moved to Cargo");
        ctx.db.with_snapshot(|snap| {
            let it = &snap.items[&d_cargo];
            assert_eq!(it.location_id, ship_id);
            assert_eq!(it.flag, InventoryFlag::Cargo);
        });
        assert!(
            !drone_test_helpers::has_active_drone(&ctx, d_cargo),
            "stale Cargo drone must be removed without zombie entry"
        );
        assert!(
            sys_handle.get_ball_snapshot(d_cargo).await.unwrap().is_some(),
            "NotInSpace outcome must not remove live ballpark ball"
        );
        let notifs_cargo = ctx.drain_notifications_for_char(char_id);
        assert!(
            notifs_cargo
                .iter()
                .all(|n| n.event != "OnDroneStateChange" && n.event != "OnDroneControlLost"),
            "NotInSpace return rejection must emit zero drone state notifications, got {notifs_cargo:?}"
        );
        assert!(
            !notifs_cargo.iter().any(|n| {
                n.event == "OnItemChange"
                    && format!("{n:?}").contains("DroneBay")
            }),
            "NotInSpace return rejection must emit zero OnItemChange into DroneBay, got {notifs_cargo:?}"
        );
    }

    // 3. Dock-during-scoop race gated behind `db.with_mut_snapshot`:
    //    ScoopToDroneBay passes initial snapshot/ball checks, pilot docks in DB while DB lock is held,
    //    and ScoopToDroneBay returns `DroneNotInSpace`, leaves item in space, abandons drone in runtime,
    //    and emits `OnDroneStateChange(0, 0) < OnDroneActivityChange(0) < OnDroneControlLost`.
    {
        let _ = ctx.drain_notifications_for_char(char_id);
        let db_hold = Arc::clone(&ctx.db);
        let (locked_tx, locked_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let holder = tokio::task::spawn_blocking(move || {
            db_hold.with_mut_snapshot(|snap| {
                let _ = locked_tx.send(());
                let _ = release_rx.blocking_recv();
                if let Some(ch) = snap.characters.get_mut(&char_id) {
                    ch.station_id = Some(60_003_760);
                }
                if let Some(sh) = snap.items.get_mut(&ship_id) {
                    sh.location_id = 60_003_760;
                    sh.flag = InventoryFlag::Hangar;
                }
            });
        });
        locked_rx.await.unwrap();

        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let c_dock = Arc::clone(&ctx);
        let mut s_dock = owner_sess.clone();
        let k_dock = kw.clone();
        let scoop_task = tokio::spawn(async move {
            let _ = entered_tx.send(());
            handle_npcs_drones(&c_dock, &mut s_dock, "ship", "ScoopToDroneBay", &[PyRep::Integer(d_dock)], &k_dock)
                .await
        });
        entered_rx.await.unwrap();
        wait_for_scoop_claim(&sys_handle, d_dock).await;
        let _ = sys_handle.get_ball_snapshot(ship_id).await;
        let _ = release_tx.send(());
        holder.await.unwrap();

        let dock_err = scoop_task
            .await
            .unwrap()
            .expect("handled")
            .expect_err("dock during scoop must fail");
        assert_eq!(dock_err.code, "DroneNotInSpace");

        ctx.db.with_snapshot(|snap| {
            let it = &snap.items[&d_dock];
            assert_eq!(it.location_id, sys_id as i64);
            assert_eq!(it.flag, InventoryFlag::None);
        });
        let d = drone_test_helpers::active_drone(&ctx, d_dock)
            .expect("abandoned drone stays tracked in space");
        assert!(d.is_abandoned);
        assert_eq!(d.owner_char_id, 0);
        assert_eq!(d.parent_ship_id, 0);
        assert_eq!(d.activity_state, 0);

        let dock_notifs = ctx.drain_notifications_for_char(char_id);
        let idx_state = dock_notifs
            .iter()
            .position(|n| {
                n.event == "OnDroneStateChange"
                    && n.args.first().and_then(|v| v.as_i64()) == Some(d_dock)
                    && n.args.get(1).and_then(|v| v.as_i64()) == Some(0)
                    && n.args.get(2).and_then(|v| v.as_i64()) == Some(0)
            })
            .expect("dock-during-scoop abandonment emits OnDroneStateChange(0, 0)");
        let idx_act = dock_notifs
            .iter()
            .position(|n| {
                n.event == "OnDroneActivityChange"
                    && n.args.first().and_then(|v| v.as_i64()) == Some(d_dock)
                    && n.args.get(1).and_then(|v| v.as_i64()) == Some(0)
            })
            .expect("dock-during-scoop abandonment emits OnDroneActivityChange(0)");
        let idx_lost = dock_notifs
            .iter()
            .position(|n| {
                n.event == "OnDroneControlLost"
                    && n.args.first().and_then(|v| v.as_i64()) == Some(d_dock)
            })
            .expect("dock-during-scoop abandonment emits OnDroneControlLost");
        assert!(
            idx_state < idx_act && idx_act < idx_lost,
            "OnDroneStateChange(0,0) must precede OnDroneControlLost on dock-during-scoop"
        );
    }

    // 4. Non-destructive transient scoop claim (`scoop_claimed_drones`) preserves deferred abandon across `BayFull`.
    {
        let d_bayfull = 777_990_004i64;
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&char_id) { ch.station_id = None; }
            if let Some(sh) = snap.items.get_mut(&ship_id) { (sh.location_id, sh.flag) = (sys_id as i64, InventoryFlag::None); sh.dynamic_attributes.insert(283, 0.0); }
            insert_drone_item(snap, d_bayfull, 2_454, char_id, sys_id as i64, InventoryFlag::None, 1, None);
        });
        spawn_ball(&ctx, sys_id, d_bayfull, 2_454, DVec3::new(300.0, 0.0, 0.0));
        drone_test_helpers::seed_active_drone(&ctx, make_drone_state(d_bayfull, d_bayfull, 2_454, char_id, ship_id, sys_id, false, 4));
        let ((release_tx, holder), c_full, mut s_full, k_full) = (hold_db_lock(&ctx.db).await, Arc::clone(&ctx), owner_sess.clone(), kw.clone());
        let full_task = tokio::spawn(async move { handle_npcs_drones(&c_full, &mut s_full, "ship", "ScoopToDroneBay", &[PyRep::Integer(d_bayfull)], &k_full).await });
        wait_for_scoop_claim(&sys_handle, d_bayfull).await;
        let _ = ctx.drain_notifications_for_char(char_id);
        super::handle_cmd_abandon_drone(&ctx, &mut owner_sess, &[PyRep::List(vec![PyRep::Integer(d_bayfull)])], &kw).await.unwrap();
        let live_mid = drone_test_helpers::active_drone(&ctx, d_bayfull).expect("claimed drone stays live while scoop awaits DB");
        assert!(!live_mid.is_abandoned && live_mid.owner_char_id == char_id && live_mid.parent_ship_id == ship_id && ctx.drain_notifications_for_char(char_id).iter().all(|n| n.event != "OnDroneControlLost"));
        let _ = release_tx.send(()); holder.await.unwrap();
        assert_eq!(full_task.await.unwrap().expect("handled").expect_err("zero-capacity bay must fail").code, "InsufficientDroneBayCapacity");
        let live_after = drone_test_helpers::active_drone(&ctx, d_bayfull).expect("drone stays tracked");
        assert!(live_after.is_abandoned && live_after.owner_char_id == 0 && live_after.parent_ship_id == 0);
        let notifs = ctx.drain_notifications_for_char(char_id);
        let c_state = notifs.iter().position(|n| n.event == "OnDroneStateChange" && matches!(n.args.first(), Some(PyRep::Integer(id)) if *id == d_bayfull) && matches!(n.args.get(1), Some(PyRep::Integer(0)))).expect("OnDroneStateChange(0,0)");
        let c_lost = notifs.iter().position(|n| n.event == "OnDroneControlLost" && matches!(n.args.first(), Some(PyRep::Integer(id)) if *id == d_bayfull)).expect("OnDroneControlLost");
        assert!(c_state < c_lost, "OnDroneStateChange(0,0) must precede OnDroneControlLost");
        ctx.db.with_mut_snapshot(|snap| { snap.items.get_mut(&ship_id).unwrap().dynamic_attributes.insert(283, 25.0); });
        handle_npcs_drones(&ctx, &mut owner_sess.clone(), "ship", "ScoopToDroneBay", &[PyRep::Integer(d_bayfull)], &kw).await.expect("handled").expect("retry succeeds");
    }

    // 5. Return-scoop BayFull executes deferred disconnect->abandon upgrade, and Warp & disconnected_ships reject scoops.
    {
        let (d_ret_full, d_warp_rej, bay_filler) = (777_990_005i64, 777_990_006i64, 777_990_099i64);
        ctx.db.with_mut_snapshot(|snap| { insert_drone_item(snap, bay_filler, 2_454, char_id, ship_id, InventoryFlag::DroneBay, 100, None); for did in [d_ret_full, d_warp_rej] { insert_drone_item(snap, did, 2_454, char_id, sys_id as i64, InventoryFlag::None, 1, None); } });
        for did in [d_ret_full, d_warp_rej] { spawn_ball(&ctx, sys_id, did, 2_454, DVec3::new(300.0, 0.0, 0.0)); }
        let (ret_full_state, warp_rej_state) = (make_drone_state(d_ret_full, d_ret_full, 2_454, char_id, ship_id, sys_id, false, 4), make_drone_state(d_warp_rej, d_warp_rej, 2_454, char_id, ship_id, sys_id, false, 4));
        drone_test_helpers::seed_active_drone(&ctx, ret_full_state.clone());
        let ((release_tx, holder), c_ret, h_ret) = (hold_db_lock(&ctx.db).await, Arc::clone(&ctx), sys_handle.clone());
        let ret_scoop = tokio::spawn(async move { super::try_atomic_scoop_drone(&c_ret, &h_ret, &ret_full_state, ship_id).await });
        wait_for_scoop_claim(&sys_handle, d_ret_full).await;
        let _ = ctx.drain_notifications_for_char(char_id);
        super::disconnect_drones_for_ship_on_warp_sync(&ctx, char_id, ship_id, sys_id);
        super::abandon_drones_on_warp_sync(&ctx, char_id, ship_id, sys_id);
        assert!(!drone_test_helpers::active_drone(&ctx, d_ret_full).unwrap().is_abandoned && ctx.drain_notifications_for_char(char_id).iter().all(|n| n.event != "OnDroneControlLost"));
        let _ = release_tx.send(()); holder.await.unwrap();
        assert!(!ret_scoop.await.unwrap(), "full drone bay must fail return scoop");
        let after_ret = drone_test_helpers::active_drone(&ctx, d_ret_full).unwrap();
        assert!(after_ret.is_abandoned && after_ret.owner_char_id == 0 && after_ret.parent_ship_id == 0);
        assert!(ctx.drain_notifications_for_char(char_id).iter().any(|n| n.event == "OnDroneControlLost" && matches!(n.args.first(), Some(PyRep::Integer(id)) if *id == d_ret_full)));
        drone_test_helpers::seed_active_drone(&ctx, warp_rej_state.clone());
        ctx.db.with_mut_snapshot(|snap| { snap.items.remove(&bay_filler); snap.items.get_mut(&ship_id).unwrap().dynamic_attributes.insert(283, 25.0); });
        let _ = sys_handle.set_movement_mode(ship_id, MovementMode::Warp { origin: DVec3::ZERO, destination: DVec3::new(1_000_000.0, 0.0, 0.0), warp_speed_au_s: 3.0, total_distance: 1_000_000.0, phase: eve_destiny::WarpPhase::Cruising, elapsed_warp_time: 1.0 }).await;
        assert!(!super::try_atomic_scoop_drone(&ctx, &sys_handle, &warp_rej_state, ship_id).await);
        assert_eq!(handle_npcs_drones(&ctx, &mut owner_sess.clone(), "ship", "ScoopToDroneBay", &[PyRep::Integer(d_warp_rej)], &kw).await.unwrap().unwrap_err().code, "DroneNotInSpace");
        let warp_live = drone_test_helpers::active_drone(&ctx, d_warp_rej).unwrap();
        assert!(!warp_live.is_abandoned && warp_live.owner_char_id == char_id && warp_live.parent_ship_id == ship_id);
        assert_eq!(ctx.db.with_snapshot(|s| (s.items[&d_warp_rej].location_id, s.items[&d_warp_rej].flag, s.items[&d_warp_rej].owner_id)), (sys_id as i64, InventoryFlag::None, char_id));
        let _ = sys_handle.set_movement_mode(ship_id, MovementMode::Stop).await;
        ctx.db.with_mut_snapshot(|snap| { snap.sp6_lifecycle.disconnected_ships.insert(char_id, eve_db::DisconnectedShipEntry { char_id, ship_id, ship_type_id: 645, solar_system_id: sys_id, disconnected_at_unix: 100, remove_at_unix: 200, ..Default::default() }); });
        assert!(!super::try_atomic_scoop_drone(&ctx, &sys_handle, &warp_rej_state, ship_id).await);
        assert_eq!(handle_npcs_drones(&ctx, &mut owner_sess.clone(), "ship", "ScoopToDroneBay", &[PyRep::Integer(d_warp_rej)], &kw).await.unwrap().unwrap_err().code, "DroneNotInSpace");
        assert_eq!(ctx.db.with_snapshot(|s| (s.items[&d_warp_rej].location_id, s.items[&d_warp_rej].flag)), (sys_id as i64, InventoryFlag::None));
    }
}

fn insert_drone_item(snap: &mut eve_db::WorldStateSnapshot, item_id: i64, type_id: u32, owner_id: i64, location_id: i64, flag: InventoryFlag, quantity: i32, ball_meta: Option<i64>) {
    snap.items.insert(item_id, InventoryItemRecord { item_id, type_id, owner_id, location_id, flag, quantity, singleton: quantity == 1, version: 1, ..Default::default() });
    if let Some(bid) = ball_meta { snap.sp6_lifecycle.space_object_meta.insert(item_id, eve_db::PersistedSpaceObjectMeta { drone_ball_id: Some(bid), ..Default::default() }); }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scoop_claim_blocks_reconnect_and_abandon_and_destruction_respects_drone_bay_commit() {
    use crate::services::combat_crimewatch::{apply_damage_to_drone_in_space, combat_npcs_drones::handle_npcs_drones};
    use crate::system_actor::{DroneScoopClaimAction, DroneScoopClaimOutcome};

    let ctx = Arc::new(test_ctx());
    let (sys_id, owner_char, thief_char, owner_ship, thief_ship) = (30_000_142u32, 90_000_001i64, 90_000_002i64, 100_000_001i64, 100_000_002i64);
    let (d_recon, d_ab, ball_kill_1, item_kill_1, ball_kill_2, item_kill_2, id_eq, d_dead_first) =
        (778_100_001i64, 778_100_002i64, 778_100_003i64, 778_100_103i64, 778_100_004i64, 778_100_104i64, 778_100_005i64, 778_100_006i64);

    let (owner_uid, thief_uid) = ctx.db.with_mut_snapshot(|snap| {
        let mut init = |cid: i64, sid: i64| {
            let uid = {
                let ch = snap.characters.get_mut(&cid).unwrap();
                (ch.active_ship_id, ch.solar_system_id, ch.station_id, ch.structure_id) = (sid, sys_id, None, None);
                ch.user_id
            };
            snap.skills.entry(cid).or_default().insert(3436, eve_db::TrainedSkillRecord { type_id: 3436, level: 5, skill_points: 256_000.0 });
            insert_drone_item(snap, sid, 645, cid, sys_id as i64, InventoryFlag::None, 1, None);
            uid
        };
        let (u1, u2) = (init(owner_char, owner_ship), init(thief_char, thief_ship));
        for (iid, bid) in [(d_recon, d_recon), (d_ab, d_ab), (item_kill_1, ball_kill_1), (item_kill_2, ball_kill_2), (id_eq, id_eq), (d_dead_first, d_dead_first)] {
            insert_drone_item(snap, iid, 2454, owner_char, sys_id as i64, InventoryFlag::None, 1, (iid != bid).then_some(bid));
        }
        (u1, u2)
    });
    for (uid, cid) in [(owner_uid, owner_char), (thief_uid, thief_char)] { ctx.db.acquire_online_lock_with_computer_hash(uid, 1, Some(cid), None, true, ctx.now_unix()).expect("register online"); }
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    for (id, tid, x) in [(owner_ship, 645u32, 0.0), (thief_ship, 645, 100.0), (d_recon, 2454, 200.0), (d_ab, 2454, 200.0), (ball_kill_1, 2454, 200.0), (id_eq, 2454, 200.0), (d_dead_first, 2454, 200.0)] {
        spawn_ball(&ctx, sys_id, id, tid, DVec3::new(x, 0.0, 0.0));
    }
    sys_handle.spawn_ball_with_combat(Ball {
        id: ball_kill_2, type_id: 2454, position: DVec3::new(200.0, 0.0, 0.0), velocity: DVec3::ZERO,
        max_velocity: 500.0, inertia: 1.5, mass: 5_000.0, radius: 15.0, speed_fraction: 1.0, mode: MovementMode::Stop,
    }, CombatState { shield_hp: 10.0, max_shield_hp: 10.0, armor_hp: 10.0, max_armor_hp: 10.0, structure_hp: 10.0, max_structure_hp: 10.0, ..Default::default() }).await.unwrap();
    let mut recon_drone = make_drone_state(d_recon, d_recon, 2454, 0, 0, sys_id, false, 0);
    (recon_drone.original_owner_char_id, recon_drone.is_abandoned) = (owner_char, true);
    drone_test_helpers::seed_active_drones(&ctx, [recon_drone, make_drone_state(d_ab, d_ab, 2454, owner_char, owner_ship, sys_id, false, 4)]);

    let mut owner_sess = SessionState { user_id: Some(owner_uid), character_id: Some(owner_char), ship_id: Some(owner_ship), solar_system_id: Some(sys_id), ..Default::default() };
    let mut thief_sess = SessionState { user_id: Some(thief_uid), character_id: Some(thief_char), ship_id: Some(thief_ship), solar_system_id: Some(sys_id), ..Default::default() };
    let kw = HashMap::new();

    // 1. Reconnect theft race: `ClaimPlayerScoop` held by Pilot B blocks Pilot A's `CmdReconnectToDrones`.
    assert!(matches!(sys_handle.drone_scoop_claim_op(d_recon, DroneScoopClaimAction::ClaimPlayerScoop { char_id: thief_char }).await.unwrap(), DroneScoopClaimOutcome::Claimed(Some(_))));
    let _ = ctx.drain_notifications_for_char(owner_char);
    super::handle_cmd_reconnect_to_drones(&ctx, &mut owner_sess, &[PyRep::List(vec![PyRep::Integer(d_recon)])], &kw).await.unwrap();
    let d_recon_mid = drone_test_helpers::active_drone(&ctx, d_recon).unwrap();
    assert!(d_recon_mid.is_abandoned && d_recon_mid.owner_char_id == 0 && ctx.drain_notifications_for_char(owner_char).iter().all(|n| n.event != "OnDroneStateChange"));

    sys_handle.drone_scoop_claim_op(d_recon, DroneScoopClaimAction::ReleaseClaim).await.unwrap();
    super::handle_cmd_reconnect_to_drones(&ctx, &mut owner_sess, &[PyRep::List(vec![PyRep::Integer(d_recon)])], &kw).await.unwrap();
    let d_recon_owner = drone_test_helpers::active_drone(&ctx, d_recon).unwrap();
    assert!(!d_recon_owner.is_abandoned && d_recon_owner.owner_char_id == owner_char);
    assert_eq!(handle_npcs_drones(&ctx, &mut thief_sess, "ship", "ScoopToDroneBay", &[PyRep::Integer(d_recon)], &kw).await.unwrap().unwrap_err().code, "DroneOwnedByOther");
    let _ = sys_handle.remove_active_drone(d_recon).await;

    // 2. Abandon-during-scoop race: `ClaimReturnScoop` skips `CmdAbandonDrone` & `abandon_drones_on_warp_sync`.
    {
        let (release_tx, holder) = hold_db_lock(&ctx.db).await;
        let state_ab = drone_test_helpers::active_drone(&ctx, d_ab).unwrap();
        let (c_ret, h_ret) = (Arc::clone(&ctx), sys_handle.clone());
        let scoop_handle = tokio::spawn(async move { super::try_atomic_scoop_drone(&c_ret, &h_ret, &state_ab, owner_ship).await });
        wait_for_scoop_claim(&sys_handle, d_ab).await;
        let _ = ctx.drain_notifications_for_char(owner_char);
        super::handle_cmd_abandon_drone(&ctx, &mut owner_sess, &[PyRep::List(vec![PyRep::Integer(d_ab)])], &kw).await.unwrap();
        super::abandon_drones_on_warp_sync(&ctx, owner_char, owner_ship, sys_id);
        let live_ab = drone_test_helpers::active_drone(&ctx, d_ab).unwrap();
        assert!(!live_ab.is_abandoned && live_ab.owner_char_id == owner_char && live_ab.parent_ship_id == owner_ship && ctx.drain_notifications_for_char(owner_char).iter().all(|n| n.event != "OnDroneControlLost"));
        let _ = release_tx.send(()); holder.await.unwrap();
        assert!(scoop_handle.await.unwrap());
        assert_eq!(ctx.db.with_snapshot(|s| (s.items[&d_ab].location_id, s.items[&d_ab].flag)), (owner_ship, InventoryFlag::DroneBay));
    }

    // 3. Destroy-vs-scoop race after DB move_drone_item_to_bay_in_snap and before ConsumeScoop.
    drone_test_helpers::seed_active_drones(&ctx, [
        make_drone_state(ball_kill_1, item_kill_1, 2454, owner_char, owner_ship, sys_id, false, 1),
        make_drone_state(ball_kill_2, item_kill_2, 2454, owner_char, owner_ship, sys_id, false, 1),
        make_drone_state(id_eq, id_eq, 2454, owner_char, owner_ship, sys_id, false, 1),
        make_drone_state(d_dead_first, d_dead_first, 2454, owner_char, owner_ship, sys_id, false, 1),
    ]);
    ctx.db.with_mut_snapshot(|snap| {
        for (iid, bid) in [(item_kill_1, ball_kill_1), (item_kill_2, ball_kill_2), (id_eq, id_eq)] {
            assert!(crate::services::combat_crimewatch::combat_npcs_drones::move_drone_item_to_bay_in_snap(snap, iid, bid, sys_id, Some(owner_char), owner_ship, false));
        }
    });
    let _ = ctx.drain_notifications_for_char(owner_char);
    assert!(crate::combat::death_pipeline::cleanup_destroyed_player_drone_sync(&ctx, &sys_handle, ball_kill_1));
    assert!(ctx.drain_notifications_for_char(owner_char).iter().all(|n| n.event != "OnDroneControlLost"));
    assert!(apply_damage_to_drone_in_space(&ctx, sys_id, ball_kill_2, DamageVector { em: 50_000.0, ..Default::default() }).await.1);
    let _ = sys_handle.drone_scoop_claim_op(id_eq, DroneScoopClaimAction::ConsumeScoop).await;
    crate::services::combat_crimewatch::combat_missiles_aoe::cleanup_destroyed_non_ship_ball(&ctx, sys_id, id_eq).await;
    ctx.db.with_snapshot(|snap| {
        for (iid, bid) in [(item_kill_1, ball_kill_1), (item_kill_2, ball_kill_2), (id_eq, id_eq)] {
            assert_eq!((snap.items[&iid].location_id, snap.items[&iid].flag), (owner_ship, InventoryFlag::DroneBay));
            assert!(!snap.combat_crimewatch_state.is_recently_destroyed_item_id(iid) && !snap.combat_crimewatch_state.is_recently_destroyed_item_id(bid));
        }
    });
    assert!(crate::combat::death_pipeline::cleanup_destroyed_player_drone_sync(&ctx, &sys_handle, d_dead_first));
    assert_eq!(handle_npcs_drones(&ctx, &mut owner_sess, "ship", "ScoopToDroneBay", &[PyRep::Integer(d_dead_first)], &kw).await.unwrap().unwrap_err().code, "DroneNotInSpace");
    assert!(ctx.db.with_snapshot(|s| !s.items.contains_key(&d_dead_first)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn launch_drones_reservation_isolated_from_scans_and_rollback_clean() {
    use crate::services::combat_crimewatch::combat_npcs_drones::handle_npcs_drones;
    use crate::services::inventory_fitting::fitting_dogma_ops::handle_dogma_ops;
    use crate::services::pve_abyssal_lifecycle::evacuate_abyssal_pockets_for_downtime;
    use crate::services::pve_special_sites_abyssal::with_abyssal_state;
    use crate::services::space_entity_mining::handle_mine;
    use crate::services::space_entity_ops;
    use crate::system_actor::ReserveDroneLaunchesReq;

    let ctx = Arc::new(test_ctx());
    let (sys_id, abyss_sys, fleet_id, owner_char, ally_char, owner_ship, ally_ship) =
        (30_000_142u32, 32_000_019u32, 958_100_001i64, 90_998_001i64, 90_998_002i64, 958_000_001i64, 958_000_002i64);
    let (drone_item_id, extra_drone_id, asteroid_id) = (958_200_001i64, 958_200_002i64, 958_300_001i64);

    let owner_uid = ctx.db.with_mut_snapshot(|snap| {
        let base_char = snap.characters[&90_000_001].clone();
        for (cid, sid, name) in [(owner_char, owner_ship, "LaunchResOwner"), (ally_char, ally_ship, "LaunchResAlly")] {
            let mut ch = base_char.clone();
            (ch.character_id, ch.user_id, ch.name, ch.solar_system_id, ch.active_ship_id, ch.station_id, ch.structure_id) =
                (cid, if cid == owner_char { base_char.user_id } else { cid as u64 }, name.into(), sys_id, sid, None, None);
            snap.characters.insert(cid, ch);
            insert_drone_item(snap, sid, 593, cid, sys_id as i64, InventoryFlag::None, 1, None);
            snap.skills.entry(cid).or_default().insert(3436, eve_db::TrainedSkillRecord { type_id: 3436, level: 1, skill_points: 250.0 });
        }
        for did in [drone_item_id, extra_drone_id] { insert_drone_item(snap, did, 10_246, owner_char, owner_ship, InventoryFlag::DroneBay, 1, None); }
        snap.fleets.insert(fleet_id, eve_db::FleetRecord { fleet_id, boss_id: owner_char, members: vec![owner_char, ally_char], ..Default::default() });
        base_char.user_id
    });
    ctx.db.spawn_asteroid(eve_db::AsteroidRecord { asteroid_id, solar_system_id: sys_id, belt_id: 40_000_001, type_id: 1230, quantity: 10_000, initial_quantity: 10_000, position: (1_000.0, 0.0, 0.0), radius: 50.0 });
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    spawn_ball(&ctx, sys_id, owner_ship, 593, DVec3::ZERO);
    spawn_ball(&ctx, sys_id, ally_ship, 593, DVec3::new(500.0, 0.0, 0.0));
    sys_handle.spawn_asteroid(
        crate::system_actor::AsteroidState { asteroid_id, belt_id: 40_000_001, type_id: 1230, initial_units: 10_000, remaining_units: 10_000, unit_volume: 0.1, depleted: false, respawn_at_tick: None },
        Ball { id: asteroid_id, type_id: 1230, position: DVec3::new(1_000.0, 0.0, 0.0), velocity: DVec3::ZERO, max_velocity: 0.0, inertia: 0.0, mass: 1.0e10, radius: 50.0, speed_fraction: 0.0, mode: MovementMode::Stop },
    ).await.expect("spawn_asteroid");

    let owner_sess = SessionState { user_id: Some(owner_uid), character_id: Some(owner_char), ship_id: Some(owner_ship), solar_system_id: Some(sys_id), fleet_id: Some(fleet_id), ..Default::default() };
    ctx.db.acquire_online_lock(owner_uid, 958_777, Some(owner_char), true, ctx.now_unix()).expect("register online");
    let kw = HashMap::new();
    let _ = ctx.drain_notifications_for_char(owner_char);
    let mut destiny_rx = sys_handle.subscribe();

    // Part 1: Hold live `LaunchDrones` in flight between `reserve_drone_launches` and `try_with_mut_snapshot`.
    let db_hold = Arc::clone(&ctx.db);
    let ((locked_tx, locked_rx), (release_tx, release_rx)) = (tokio::sync::oneshot::channel::<()>(), tokio::sync::oneshot::channel::<()>());
    let holder = tokio::task::spawn_blocking(move || db_hold.with_mut_snapshot(|snap| {
        assert!(locked_tx.send(()).is_ok() && release_rx.blocking_recv().is_ok());
        if let Some(ch) = snap.characters.get_mut(&owner_char) { ch.station_id = Some(60_003_760); }
    }));
    locked_rx.await.unwrap();
    let (c_launch, mut s_launch, k_launch) = (Arc::clone(&ctx), owner_sess.clone(), kw.clone());
    let launch_task = tokio::spawn(async move { handle_npcs_drones(&c_launch, &mut s_launch, "ship", "LaunchDrones", &[PyRep::List(vec![PyRep::Integer(drone_item_id)])], &k_launch).await });

    let mut reserved = false;
    for _ in 0..500 {
        if sys_handle.reserve_drone_launches(ReserveDroneLaunchesReq { ship_id: owner_ship, max_drones_allowed: 0, max_bandwidth: 1.0, partial_ok: false, drones: Vec::new() }).await.unwrap().rejected_error == Some("NoDroneManagementAbilitiesLeft") { reserved = true; break; }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(reserved);
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;

    assert!(sys_handle.active_drones_snapshot().is_empty() && ctx.systems.all_active_drones().is_empty() && ctx.systems.find_active_drone_by_item(drone_item_id).is_none());
    assert_eq!(handle_npcs_drones(&ctx, &mut owner_sess.clone(), "ship", "LaunchDrones", &[PyRep::List(vec![PyRep::Integer(extra_drone_id)])], &kw).await.unwrap().unwrap_err().code, "NoDroneManagementAbilitiesLeft");
    for method in ["CmdAssist", "CmdGuard"] {
        for cmd_args in [vec![PyRep::Integer(ally_char)], vec![PyRep::Integer(ally_char), PyRep::List(vec![PyRep::Integer(drone_item_id)])]] {
            assert_eq!(handle_npcs_drones(&ctx, &mut owner_sess.clone(), "entity", method, &cmd_args, &kw).await.unwrap().unwrap().dict_get("droneCount").and_then(PyRep::as_i64), Some(0));
        }
    }
    assert_eq!(handle_mine(&ctx, &owner_sess, None, &[PyRep::List(vec![PyRep::Integer(drone_item_id)]), PyRep::Integer(asteroid_id)]).await.unwrap_err().code, "DroneNotInSpace");
    assert_eq!(handle_mine(&ctx, &owner_sess, None, &[PyRep::List(vec![PyRep::Integer(-200_000)]), PyRep::Integer(asteroid_id)]).await.unwrap_err().code, "InvalidDroneOwner");
    assert!(sys_handle.active_drone_miners().is_empty());
    for (method, cmd_args, want_code) in [
        ("CmdReturnBay", vec![PyRep::Integer(drone_item_id)], "DroneNotFound"),
        ("CmdReturnBay", Vec::new(), "NoDronesInSpace"),
        ("CmdAbandonDrone", vec![PyRep::Integer(drone_item_id)], "DroneNotFound"),
        ("CmdReconnectToDrones", vec![PyRep::Integer(drone_item_id)], "DroneNotFound"),
    ] { assert_eq!(handle_npcs_drones(&ctx, &mut owner_sess.clone(), "entity", method, &cmd_args, &kw).await.unwrap().unwrap_err().code, want_code); }

    ctx.invalidate_ship_fitting(owner_ship);
    assert!(ctx.get_or_rebuild_ship_fitting(owner_char, owner_ship).unwrap().drones.iter().all(|&(id, _)| id > 0));
    assert_eq!(space_entity_ops::handle(&ctx, &mut owner_sess.clone(), None, "entity", "GetExtraFleetMembers", &[], &kw).await.unwrap().unwrap(), PyRep::List(Vec::new()));
    assert!(ctx.drain_notifications_for_char(owner_char).iter().all(|n| !matches!(n.event.as_str(), "OnDroneStateChange" | "OnDroneActivityChange" | "OnDroneControlLost")));
    while let Ok(tb) = destiny_rx.try_recv() {
        for ev in tb.events.iter().chain(tb.observer_events.values().flat_map(|v| v.iter())) { assert!(!matches!(ev, eve_destiny::DestinyEvent::OnDroneStateChange { drone_id, .. } if *drone_id <= 0)); }
    }

    assert!(release_tx.send(()).is_ok()); holder.await.unwrap();
    assert_eq!(launch_task.await.unwrap().unwrap().unwrap_err().code, "ShipNotInSpace");
    assert_eq!(sys_handle.reserve_drone_launches(ReserveDroneLaunchesReq { ship_id: owner_ship, max_drones_allowed: 0, max_bandwidth: 1.0, partial_ok: false, drones: Vec::new() }).await.unwrap().rejected_error, None);

    // Part 2: Hold reservation with `db.writer` free, run `ChangeDroneSettings` & `evacuate_abyssal_pockets_for_downtime` + rollback.
    ctx.db.with_mut_snapshot(|snap| if let Some(ch) = snap.characters.get_mut(&owner_char) { (ch.station_id, ch.solar_system_id) = (None, abyss_sys); });
    with_abyssal_state(&ctx, |st| { st.pockets.insert(owner_char, eve_db::AbyssalPocketSession { pocket_id: 958_001, character_id: owner_char, ship_id: owner_ship, origin_solar_system_id: sys_id, abyssal_solar_system_id: abyss_sys, tier: 1, current_room: 1, max_ships: 1, ..Default::default() }); });
    let abyss_handle = ctx.systems.get_or_spawn(abyss_sys);
    spawn_ball(&ctx, abyss_sys, owner_ship, 593, DVec3::ZERO);
    let mut abyss_sess = SessionState { solar_system_id: Some(abyss_sys), ..owner_sess.clone() };
    let res_abyss = abyss_handle.reserve_drone_launches(ReserveDroneLaunchesReq {
        ship_id: owner_ship, max_drones_allowed: 1, max_bandwidth: 25.0, partial_ok: false,
        drones: vec![(drone_item_id, make_drone_state(-200_777, drone_item_id, 10_246, owner_char, owner_ship, abyss_sys, false, 0))],
    }).await.unwrap();
    assert_eq!(res_abyss.reserved_ids, vec![-200_777]);
    assert_eq!(handle_dogma_ops(&ctx, &mut abyss_sess, None, "dogmaIM", "ChangeDroneSettings", &[PyRep::Bool(false), PyRep::Bool(true)], &kw).await.unwrap().unwrap(), PyRep::None);
    let settings_notifs = ctx.drain_notifications_for_char(owner_char);
    assert!(settings_notifs.iter().any(|n| n.event == "OnDroneSettingChanged") && settings_notifs.iter().all(|n| n.event != "OnDroneStateChange"));
    assert_eq!(evacuate_abyssal_pockets_for_downtime(&ctx), 1);
    assert_eq!(abyss_handle.finalize_drone_launches(Vec::new(), res_abyss.reserved_ids).await.unwrap(), 1);
    assert!(abyss_handle.active_drones_snapshot().is_empty());
    ctx.db.with_snapshot(|snap| {
        let it = &snap.items[&drone_item_id];
        assert_eq!((it.location_id, it.flag, it.quantity), (owner_ship, InventoryFlag::DroneBay, 1));
        assert!(!snap.combat_crimewatch_state.is_recently_destroyed_item_id(drone_item_id) && !snap.combat_crimewatch_state.is_recently_destroyed_item_id(-200_777));
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reconnect_drones_enforces_reserved_launches_and_concurrent_capacity() {
    use crate::services::combat_crimewatch::combat_npcs_drones::handle_npcs_drones;
    use crate::system_actor::ReserveDroneLaunchesReq;

    let ctx = Arc::new(test_ctx());
    let ((sys_id, owner_char, owner_ship), (bay_drone, aban_1, aban_2)) = ((30_000_142u32, 90_998_101i64, 958_100_010i64), (958_100_101i64, 958_100_102i64, 958_100_103i64));
    let owner_sess = setup_race_pilot(&ctx, owner_char, owner_ship, sys_id, 1);
    ctx.db.with_mut_snapshot(|snap| {
        insert_drone_item(snap, bay_drone, 2454, owner_char, owner_ship, InventoryFlag::DroneBay, 1, None);
        for did in [aban_1, aban_2] { insert_drone_item(snap, did, 2454, 0, sys_id as i64, InventoryFlag::None, 1, None); }
    });
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    for (did, x) in [(aban_1, 500.0), (aban_2, 600.0)] { spawn_ball(&ctx, sys_id, did, 2454, DVec3::new(x, 0.0, 0.0)); }
    drone_test_helpers::seed_active_drones(&ctx, [aban_1, aban_2].map(|id| { let mut st = make_drone_state(id, id, 2454, 0, 0, sys_id, false, 0); (st.is_abandoned, st.original_owner_char_id) = (true, owner_char); st }));
    let kw = HashMap::new();

    // (a) In-flight `LaunchDrones` reservation blocks concurrent `CmdReconnectToDrones`.
    let (rtx, holder) = hold_db_lock(&ctx.db).await;
    let (c_l, mut s_l, k_l) = (Arc::clone(&ctx), owner_sess.clone(), kw.clone());
    let launch_task = tokio::spawn(async move { handle_npcs_drones(&c_l, &mut s_l, "ship", "LaunchDrones", &[PyRep::List(vec![PyRep::Integer(bay_drone)])], &k_l).await });
    let mut reserved = false;
    for _ in 0..500 {
        if sys_handle.reserve_drone_launches(ReserveDroneLaunchesReq { ship_id: owner_ship, max_drones_allowed: 0, max_bandwidth: 1.0, partial_ok: false, drones: Vec::new() }).await.unwrap().rejected_error == Some("NoDroneManagementAbilitiesLeft") { reserved = true; break; }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    assert!(reserved);
    let rep = super::handle_cmd_reconnect_to_drones(&ctx, &mut owner_sess.clone(), &[PyRep::List(vec![PyRep::Integer(aban_1)])], &kw).await.unwrap();
    assert!(matches!(rep.dict_get("MaxDronesExceeded"), Some(PyRep::List(v)) if v == &[PyRep::Integer(aban_1)]) && drone_test_helpers::active_drone(&ctx, aban_1).unwrap().is_abandoned);
    let _ = rtx.send(()); holder.await.unwrap();
    launch_task.await.unwrap().expect("handled").expect("LaunchDrones ok");
    assert_eq!(drone_test_helpers::active_drones_for_ship(&ctx, owner_ship).len(), 1);

    // (b) Concurrent `CmdReconnectToDrones` enforces count & bandwidth caps atomically.
    drone_test_helpers::remove_active_drone(&ctx, bay_drone);
    let (mut s1, mut s2) = (owner_sess.clone(), owner_sess.clone());
    let (a1, a2) = ([PyRep::List(vec![PyRep::Integer(aban_1)])], [PyRep::List(vec![PyRep::Integer(aban_2)])]);
    let (r1, r2) = tokio::join!(super::handle_cmd_reconnect_to_drones(&ctx, &mut s1, &a1, &kw), super::handle_cmd_reconnect_to_drones(&ctx, &mut s2, &a2, &kw));
    assert_eq!((drone_test_helpers::active_drones_for_ship(&ctx, owner_ship).len(), [r1.unwrap(), r2.unwrap()].iter().filter(|r| r.dict_get("MaxDronesExceeded").is_some()).count()), (1, 1));

    ctx.db.with_mut_snapshot(|snap| { snap.skills.get_mut(&owner_char).unwrap().get_mut(&3436).unwrap().level = 5; });
    drone_test_helpers::seed_active_drones(&ctx, [aban_1, aban_2].map(|id| { let mut st = make_drone_state(id, id, 2454, 0, 0, sys_id, false, 0); (st.is_abandoned, st.original_owner_char_id, st.bandwidth_used) = (true, owner_char, 15.0); st }));
    let (b1, b2) = tokio::join!(super::handle_cmd_reconnect_to_drones(&ctx, &mut s1, &a1, &kw), super::handle_cmd_reconnect_to_drones(&ctx, &mut s2, &a2, &kw));
    let bw_controlled = drone_test_helpers::active_drones_for_ship(&ctx, owner_ship);
    assert_eq!(bw_controlled.len(), 1);
    assert!(bw_controlled.iter().map(|d| d.bandwidth_used).sum::<f64>() <= 25.0);
    assert_eq!([b1.unwrap(), b2.unwrap()].iter().filter(|r| r.dict_get("InsufficientBandwidth").is_some()).count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scoop_claim_blocks_engage_return_home_assist_guard_and_mining() {
    use crate::services::combat_crimewatch::combat_npcs_drones::handle_npcs_drones;
    use crate::services::space_entity_mining::handle_mine;

    let ctx = Arc::new(test_ctx());
    let (sys_id, fleet_id) = (30_000_142u32, 958_200_100i64);
    let (owner_char, ally_char) = (90_998_201i64, 90_998_202i64);
    let (owner_ship, npc_target, ast_id) = (958_200_001i64, 958_200_003i64, 958_200_004i64);
    let (d_combat, d_miner, d_ret) = (958_200_011i64, 958_200_012i64, 958_200_013i64);
    let mut owner_sess = setup_race_pilot(&ctx, owner_char, owner_ship, sys_id, 5);
    owner_sess.fleet_id = Some(fleet_id);
    ctx.db.with_mut_snapshot(|snap| {
        let mut ally = snap.characters[&90_000_001].clone();
        (ally.character_id, ally.user_id, ally.solar_system_id, ally.active_ship_id, ally.station_id, ally.structure_id) = (ally_char, ally_char as u64, sys_id, 958_200_002, None, None);
        snap.characters.insert(ally_char, ally);
        insert_drone_item(snap, 958_200_002, 593, ally_char, sys_id as i64, InventoryFlag::None, 1, None);
        for (did, tid) in [(d_combat, 2454u32), (d_miner, 10_246), (d_ret, 10_246)] {
            insert_drone_item(snap, did, tid, owner_char, sys_id as i64, InventoryFlag::None, 1, None);
        }
        snap.fleets.insert(fleet_id, eve_db::FleetRecord { fleet_id, boss_id: owner_char, members: vec![owner_char, ally_char], ..Default::default() });
    });
    ctx.db.spawn_asteroid(eve_db::AsteroidRecord { asteroid_id: ast_id, solar_system_id: sys_id, belt_id: 40_000_001, type_id: 1230, quantity: 10_000, initial_quantity: 10_000, position: (1_000.0, 0.0, 0.0), radius: 50.0 });
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    spawn_ball(&ctx, sys_id, 958_200_002, 593, DVec3::new(50.0, 0.0, 0.0));
    for (did, tid) in [(d_combat, 2454u32), (d_miner, 10_246), (d_ret, 10_246)] { spawn_ball(&ctx, sys_id, did, tid, DVec3::new(100.0, 0.0, 0.0)); }
    sys_handle.spawn_asteroid(
        crate::system_actor::AsteroidState { asteroid_id: ast_id, belt_id: 40_000_001, type_id: 1230, initial_units: 10_000, remaining_units: 10_000, unit_volume: 0.1, depleted: false, respawn_at_tick: None },
        Ball { id: ast_id, type_id: 1230, position: DVec3::new(1_000.0, 0.0, 0.0), velocity: DVec3::ZERO, max_velocity: 0.0, inertia: 0.0, mass: 1.0e10, radius: 50.0, speed_fraction: 0.0, mode: MovementMode::Stop },
    ).await.unwrap();
    sys_handle.spawn_ball_with_combat(
        Ball { id: npc_target, type_id: 593, position: DVec3::new(1_000.0, 0.0, 0.0), velocity: DVec3::ZERO, max_velocity: 0.0, inertia: 0.0, mass: 1.0e6, radius: 40.0, speed_fraction: 0.0, mode: MovementMode::Stop },
        CombatState { shield_hp: 500.0, max_shield_hp: 500.0, armor_hp: 500.0, max_armor_hp: 500.0, structure_hp: 500.0, max_structure_hp: 500.0, ..Default::default() },
    ).await.unwrap();
    sys_handle.add_target_lock(owner_ship, eve_destiny::TargetLock { target_id: npc_target, lock_time_ms: 0.0, remaining_lock_ms: 0.0, locked: true, max_range_m: None }).await.unwrap();

    let (mut c_st, mut m_st, mut r_st) = (make_drone_state(d_combat, d_combat, 2454, owner_char, owner_ship, sys_id, false, 0), make_drone_state(d_miner, d_miner, 10_246, owner_char, owner_ship, sys_id, false, 0), make_drone_state(d_ret, d_ret, 10_246, owner_char, owner_ship, sys_id, false, 4));
    c_st.damage_vector = DamageVector { kinetic: 50.0, ..Default::default() }; m_st.group_id = 101;
    (r_st.group_id, r_st.damage_vector) = (101, DamageVector { kinetic: 50.0, ..Default::default() });
    drone_test_helpers::seed_active_drones(&ctx, [c_st, m_st, r_st.clone()]);
    ctx.db.acquire_online_lock(owner_sess.user_id.unwrap(), 958_888, Some(owner_char), true, ctx.now_unix()).unwrap();
    let kw = HashMap::new();
    let assert_no_notifs = |c: &ServerContext| assert!(c.drain_notifications_for_char(owner_char).iter().all(|n| !matches!(n.event.as_str(), "OnDroneStateChange" | "OnDroneActivityChange")));

    // 1. `ClaimPlayerScoop` blocks `CmdEngage`, `CmdReturnHome`, `CmdAssist`, `CmdGuard`.
    let ((rtx, h1), (c1, mut s1, k1)) = (hold_db_lock(&ctx.db).await, (Arc::clone(&ctx), owner_sess.clone(), kw.clone()));
    let sc1 = tokio::spawn(async move { handle_npcs_drones(&c1, &mut s1, "ship", "ScoopToDroneBay", &[PyRep::Integer(d_combat)], &k1).await });
    wait_for_scoop_claim(&sys_handle, d_combat).await;
    let _ = ctx.drain_notifications_for_char(owner_char);
    handle_npcs_drones(&ctx, &mut owner_sess.clone(), "entity", "CmdEngage", &[PyRep::List(vec![PyRep::Integer(d_combat)]), PyRep::Integer(npc_target)], &kw).await.unwrap().unwrap();
    assert_eq!(handle_npcs_drones(&ctx, &mut owner_sess.clone(), "entity", "CmdReturnHome", &[PyRep::List(vec![PyRep::Integer(d_combat)])], &kw).await.unwrap().unwrap(), PyRep::Dict(Vec::new()));
    for m in ["CmdAssist", "CmdGuard"] { assert_eq!(handle_npcs_drones(&ctx, &mut owner_sess.clone(), "entity", m, &[PyRep::Integer(ally_char), PyRep::List(vec![PyRep::Integer(d_combat)])], &kw).await.unwrap().unwrap().dict_get("droneCount").and_then(PyRep::as_i64), Some(0)); }
    assert_eq!((sys_handle.get_combat_state(npc_target).await.unwrap().unwrap().shield_hp, drone_test_helpers::active_drone(&ctx, d_combat).unwrap().activity_state), (500.0, 0));
    assert_no_notifs(&ctx);
    let _ = rtx.send(()); h1.await.unwrap(); sc1.await.unwrap().unwrap().unwrap();

    // 2. `ClaimPlayerScoop` blocks `CmdMineRepeatedly` without orphan miners.
    let ((rtx, h2), (c2, mut s2, k2)) = (hold_db_lock(&ctx.db).await, (Arc::clone(&ctx), owner_sess.clone(), kw.clone()));
    let sc2 = tokio::spawn(async move { handle_npcs_drones(&c2, &mut s2, "ship", "ScoopToDroneBay", &[PyRep::Integer(d_miner)], &k2).await });
    wait_for_scoop_claim(&sys_handle, d_miner).await;
    let _ = ctx.drain_notifications_for_char(owner_char);
    handle_mine(&ctx, &owner_sess, None, &[PyRep::List(vec![PyRep::Integer(d_miner)]), PyRep::Integer(ast_id)]).await.unwrap();
    assert!(sys_handle.active_drone_miners().is_empty() && drone_test_helpers::active_drone(&ctx, d_miner).unwrap().activity_state == 0);
    assert_no_notifs(&ctx);
    let _ = rtx.send(()); h2.await.unwrap(); sc2.await.unwrap().unwrap().unwrap();

    // 3. `ClaimReturnScoop` blocks both `CmdEngage` and `CmdMineRepeatedly`.
    let ((rtx, h3), (c3, sh3, r_clone)) = (hold_db_lock(&ctx.db).await, (Arc::clone(&ctx), sys_handle.clone(), r_st.clone()));
    let sc3 = tokio::spawn(async move { super::try_atomic_scoop_drone(&c3, &sh3, &r_clone, owner_ship).await });
    wait_for_scoop_claim(&sys_handle, d_ret).await;
    let _ = ctx.drain_notifications_for_char(owner_char);
    handle_npcs_drones(&ctx, &mut owner_sess.clone(), "entity", "CmdEngage", &[PyRep::List(vec![PyRep::Integer(d_ret)]), PyRep::Integer(npc_target)], &kw).await.unwrap().unwrap();
    handle_mine(&ctx, &owner_sess, None, &[PyRep::List(vec![PyRep::Integer(d_ret)]), PyRep::Integer(ast_id)]).await.unwrap();
    assert_eq!((sys_handle.get_combat_state(npc_target).await.unwrap().unwrap().shield_hp, sys_handle.active_drone_miners().len(), drone_test_helpers::active_drone(&ctx, d_ret).unwrap().activity_state), (500.0, 0, 4));
    assert_no_notifs(&ctx);
    let _ = rtx.send(()); h3.await.unwrap(); assert!(sc3.await.unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn release_or_take_preserves_disconnect_and_abandon_blocks_distinct_item_resurrection() {
    use crate::services::combat_crimewatch::combat_npcs_drones::handle_npcs_drones;
    use crate::system_actor::{DroneScoopClaimAction, DroneScoopClaimOutcome, PendingScoopAbandonKind};

    let ctx = Arc::new(test_ctx());
    let ((sys_id, owner_char, thief_char, owner_ship, thief_ship), (d_disc, d_kill_ball, d_kill_item)) =
        ((30_000_142u32, 90_998_301i64, 90_998_302i64, 958_300_001i64, 958_300_002i64), (958_300_011i64, 958_300_012i64, 958_300_112i64));
    let mut owner_sess = setup_race_pilot(&ctx, owner_char, owner_ship, sys_id, 5);
    let mut thief_sess = setup_race_pilot(&ctx, thief_char, thief_ship, sys_id, 5);
    ctx.db.with_mut_snapshot(|snap| {
        insert_drone_item(snap, d_disc, 2454, owner_char, sys_id as i64, InventoryFlag::None, 1, None);
        insert_drone_item(snap, d_kill_item, 2454, owner_char, sys_id as i64, InventoryFlag::None, 1, Some(d_kill_ball));
    });
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    for id in [d_disc, d_kill_ball] { spawn_ball(&ctx, sys_id, id, 2454, DVec3::new(100.0, 0.0, 0.0)); }
    drone_test_helpers::seed_active_drones(&ctx, [make_drone_state(d_disc, d_disc, 2454, owner_char, owner_ship, sys_id, false, 4)]);

    // (a) `ReleaseOrTakeForAbandon` preserves stamped `Disconnect` (non-stealable, reconnectable).
    assert!(matches!(sys_handle.drone_scoop_claim_op(d_disc, DroneScoopClaimAction::ClaimPlayerScoop { char_id: owner_char }).await.unwrap(), DroneScoopClaimOutcome::Claimed(_)));
    super::disconnect_drones_for_ship_on_warp_sync(&ctx, owner_char, owner_ship, sys_id);
    let rel = sys_handle.drone_scoop_claim_op(d_disc, DroneScoopClaimAction::ReleaseOrTakeForAbandon { char_id_opt: Some(owner_char), ship_id: owner_ship }).await.unwrap();
    assert!(matches!(rel, DroneScoopClaimOutcome::ReleasedWithPending(p) if p.kind == PendingScoopAbandonKind::Disconnect));
    let st_disc = drone_test_helpers::active_drone(&ctx, d_disc).unwrap();
    assert!(!st_disc.is_abandoned && st_disc.owner_char_id == owner_char && st_disc.parent_ship_id == 0);
    let kw = HashMap::new();
    assert_eq!(handle_npcs_drones(&ctx, &mut thief_sess, "ship", "ScoopToDroneBay", &[PyRep::Integer(d_disc)], &kw).await.unwrap().unwrap_err().code, "DroneOwnedByOther");
    super::handle_cmd_reconnect_to_drones(&ctx, &mut owner_sess, &[PyRep::List(vec![PyRep::Integer(d_disc)])], &kw).await.unwrap();
    assert_eq!(drone_test_helpers::active_drone(&ctx, d_disc).unwrap().parent_ship_id, owner_ship);

    // (b) `TakeUnclaimedForAbandon` stays in-place and `abandon_returning_drone_in_space` blocks distinct `item_id` resurrection.
    drone_test_helpers::seed_active_drone(&ctx, make_drone_state(d_kill_ball, d_kill_item, 2454, owner_char, owner_ship, sys_id, false, 4));
    let DroneScoopClaimOutcome::TakeForAbandon(Some(taken)) = sys_handle.drone_scoop_claim_op(d_kill_ball, DroneScoopClaimAction::TakeUnclaimedForAbandon {
        expected_owner: owner_char, target_ship_id: owner_ship, require_returning: false,
    }).await.unwrap() else { panic!("expected TakeForAbandon"); };
    assert!(drone_test_helpers::active_drone(&ctx, d_kill_ball).is_some_and(|st| st.is_abandoned), "must abandon in-place without async gap");
    ctx.db.with_mut_snapshot(|snap| snap.combat_crimewatch_state.record_destroyed_item_id(d_kill_ball));
    super::abandon_returning_drone_in_space(&ctx, &sys_handle, taken).await;
    assert!(drone_test_helpers::active_drone(&ctx, d_kill_ball).is_none());
    assert!(ctx.db.with_snapshot(|s| !s.items.contains_key(&d_kill_item) && s.combat_crimewatch_state.is_recently_destroyed_item_id(d_kill_item)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scoop_claim_skips_engaged_tick_auto_aggression_and_mining_and_guard_drop_releases() {
    use crate::services::combat_crimewatch::combat_npcs_drones::{handle_npcs_drones, step_drone_auto_aggression_and_assist, step_engaged_drones_in_system};
    use crate::services::space_entity_mining::handle_mine;
    use crate::system_actor::{DroneScoopClaimAction, ScoopClaimGuard};

    let ctx = Arc::new(test_ctx());
    let ((sys_id, owner_char, ally_char, owner_ship, npc_id, ast_id), (d_eng, d_auto, d_mine, d_mine2, d_guard)) =
        ((30_000_142u32, 90_998_401i64, 90_998_402i64, 958_400_001i64, 958_400_002i64, 958_400_003i64), (958_400_011i64, 958_400_012i64, 958_400_013i64, 958_400_014i64, 958_400_015i64));
    let mut owner_sess = setup_race_pilot(&ctx, owner_char, owner_ship, sys_id, 5);
    ctx.db.with_mut_snapshot(|snap| for (did, tid) in [(d_eng, 2454u32), (d_auto, 2454), (d_mine, 10_246), (d_mine2, 10_246), (d_guard, 2454)] {
        insert_drone_item(snap, did, tid, owner_char, sys_id as i64, InventoryFlag::None, 1, None);
    });
    ctx.db.spawn_asteroid(eve_db::AsteroidRecord { asteroid_id: ast_id, solar_system_id: sys_id, belt_id: 40_000_001, type_id: 1230, quantity: 10_000, initial_quantity: 10_000, position: (1_000.0, 0.0, 0.0), radius: 50.0 });
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    for (did, tid) in [(d_eng, 2454u32), (d_auto, 2454), (d_mine, 10_246), (d_mine2, 10_246), (d_guard, 2454)] { spawn_ball(&ctx, sys_id, did, tid, DVec3::new(100.0, 0.0, 0.0)); }
    sys_handle.spawn_asteroid(
        crate::system_actor::AsteroidState { asteroid_id: ast_id, belt_id: 40_000_001, type_id: 1230, initial_units: 10_000, remaining_units: 10_000, unit_volume: 0.1, depleted: false, respawn_at_tick: None },
        Ball { id: ast_id, type_id: 1230, position: DVec3::new(1_000.0, 0.0, 0.0), velocity: DVec3::ZERO, max_velocity: 0.0, inertia: 0.0, mass: 1.0e10, radius: 50.0, speed_fraction: 0.0, mode: MovementMode::Stop },
    ).await.unwrap();
    sys_handle.spawn_ball_with_combat(
        Ball { id: npc_id, type_id: 593, position: DVec3::new(1_000.0, 0.0, 0.0), velocity: DVec3::ZERO, max_velocity: 0.0, inertia: 0.0, mass: 1.0e6, radius: 40.0, speed_fraction: 0.0, mode: MovementMode::Stop },
        CombatState { shield_hp: 500.0, max_shield_hp: 500.0, armor_hp: 500.0, max_armor_hp: 500.0, structure_hp: 500.0, max_structure_hp: 500.0, ..Default::default() },
    ).await.unwrap();
    let (mut s_eng, mut s_auto, mut s_mine, mut s_mine2, s_guard) = (
        make_drone_state(d_eng, d_eng, 2454, owner_char, owner_ship, sys_id, false, 1), make_drone_state(d_auto, d_auto, 2454, owner_char, owner_ship, sys_id, false, 0),
        make_drone_state(d_mine, d_mine, 10_246, owner_char, owner_ship, sys_id, false, 2), make_drone_state(d_mine2, d_mine2, 10_246, owner_char, owner_ship, sys_id, false, 0),
        make_drone_state(d_guard, d_guard, 2454, owner_char, owner_ship, sys_id, false, 4),
    );
    (s_eng.target_id, s_eng.damage_vector) = (Some(npc_id), DamageVector { kinetic: 50.0, ..Default::default() });
    (s_auto.target_id, s_auto.guard_char_id, s_auto.damage_vector) = (None, Some(ally_char), DamageVector { kinetic: 50.0, ..Default::default() });
    (s_mine.group_id, s_mine2.group_id) = (101, 101);
    drone_test_helpers::seed_active_drones(&ctx, [s_eng, s_auto, s_mine, s_guard]);
    sys_handle.upsert_drone_miner(DroneMiningState {
        drone_id: d_mine, asteroid_id: ast_id, ship_id: owner_ship, owner_char_id: owner_char,
        solar_system_id: sys_id, yield_units: 25, duration_secs: 60, next_cycle_unix: 0, waste_prob: 0.0, ore_type_id: 1230, destination_flag: InventoryFlag::Cargo,
    }).await.unwrap();

    // BF-03: claimed drones skipped in engaged tick, auto-aggression/guard, and repeating mining; `CmdMineRepeatedly` inserts atomically.
    for bid in [d_eng, d_auto, d_mine] {
        sys_handle.drone_scoop_claim_op(bid, DroneScoopClaimAction::ClaimPlayerScoop { char_id: owner_char }).await.unwrap();
    }
    step_engaged_drones_in_system(&ctx, &sys_handle, ctx.now_unix()).await;
    let auto_hit = step_drone_auto_aggression_and_assist(&ctx, sys_id, owner_char, Some(npc_id), None, Some((ally_char, npc_id))).await;
    super::step_repeating_drone_mining(&ctx, ctx.now_unix()).await;
    assert!(auto_hit.is_empty() && drone_test_helpers::active_drone(&ctx, d_auto).unwrap().activity_state == 0);
    assert_eq!(sys_handle.get_combat_state(npc_id).await.unwrap().unwrap().shield_hp, 500.0);
    assert_eq!(sys_handle.get_asteroid_state(ast_id).await.unwrap().unwrap().remaining_units, 10_000);
    assert!(ctx.db.with_snapshot(|s| !s.items.values().any(|i| i.location_id == owner_ship && i.type_id == 1230)));

    drone_test_helpers::seed_active_drone(&ctx, s_mine2);
    handle_mine(&ctx, &owner_sess, None, &[PyRep::List(vec![PyRep::Integer(d_mine2)]), PyRep::Integer(ast_id)]).await.unwrap();
    assert!(sys_handle.active_drone_miner(d_mine2).is_some() && drone_test_helpers::active_drone(&ctx, d_mine2).unwrap().activity_state == 2);
    for bid in [d_eng, d_auto, d_mine] {
        sys_handle.drone_scoop_claim_op(bid, DroneScoopClaimAction::ReleaseClaim).await.unwrap();
    }

    // BF-04: dropping `ScoopClaimGuard` releases claim + applies stamped pending intent so subsequent commands/scoops succeed.
    sys_handle.drone_scoop_claim_op(d_guard, DroneScoopClaimAction::ClaimPlayerScoop { char_id: owner_char }).await.unwrap();
    let guard = ScoopClaimGuard::new(&sys_handle, d_guard);
    super::disconnect_drones_for_ship_on_warp_sync(&ctx, owner_char, owner_ship, sys_id);
    drop(guard);
    let (still_claimed, after_drop) = sys_handle.mutate_active_drones_with_claims(move |drones, _, _, claimed| {
        (false, (claimed.contains_key(&d_guard), drones[&d_guard].clone()))
    }).await.unwrap();
    assert!(!still_claimed && !after_drop.is_abandoned && after_drop.owner_char_id == owner_char && after_drop.parent_ship_id == 0);
    let kw = HashMap::new();
    super::handle_cmd_reconnect_to_drones(&ctx, &mut owner_sess, &[PyRep::List(vec![PyRep::Integer(d_guard)])], &kw).await.unwrap();
    handle_npcs_drones(&ctx, &mut owner_sess, "ship", "ScoopToDroneBay", &[PyRep::Integer(d_guard)], &kw).await.unwrap().unwrap();
    assert_eq!(ctx.db.with_snapshot(|s| (s.items[&d_guard].location_id, s.items[&d_guard].flag)), (owner_ship, InventoryFlag::DroneBay));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unhydrated_unsafe_read_wake_hydrates_for_warp_disconnect_remove_logoff_and_validators() {
    use crate::services::combat_crimewatch::combat_npcs_drones::handle_npcs_drones;
    struct TmpDbGuard(std::path::PathBuf);
    impl Drop for TmpDbGuard { fn drop(&mut self) { for ext in ["sqlite", "sqlite-wal", "sqlite-shm"] { let _ = std::fs::remove_file(self.0.with_extension(ext)); } } }
    let tmp = std::env::temp_dir().join(format!("evomu_bf02_unsafe_read_{}.sqlite", std::process::id()));
    drop(TmpDbGuard(tmp.clone()));
    let _guard = TmpDbGuard(tmp.clone());

    let (demo, sys_id, owner_char, owner_ship) = (test_ctx(), 30_000_142u32, 90_998_501i64, 958_500_001i64);
    let (d_ctrl, d_aban, d_salv) = (958_500_011i64, 958_500_012i64, 958_500_013i64);
    let base_ch = demo.db.with_snapshot(|s| s.characters[&90_000_001].clone());
    let seed_drones = || {
        let mut st_aban = make_drone_state(d_aban, d_aban, 2454, 0, 0, sys_id, false, 0);
        (st_aban.is_abandoned, st_aban.original_owner_char_id) = (true, owner_char);
        let mut st_salv = make_drone_state(d_salv, d_salv, 32_787, owner_char, owner_ship, sys_id, false, 0);
        st_salv.group_id = 1159;
        [make_drone_state(d_ctrl, d_ctrl, 2454, owner_char, owner_ship, sys_id, false, 0), st_aban, st_salv]
    };
    {
        let ctx1 = ServerContext::with_sde_and_repository(Arc::clone(&demo.sde), Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).unwrap()));
        ctx1.db.with_mut_snapshot(|s| {
            let mut ch = base_ch.clone(); (ch.character_id, ch.solar_system_id, ch.active_ship_id, ch.station_id, ch.structure_id) = (owner_char, sys_id, owner_ship, None, None); s.characters.insert(owner_char, ch);
            insert_drone_item(s, owner_ship, 593, owner_char, sys_id as i64, InventoryFlag::None, 1, None);
            s.items.get_mut(&owner_ship).unwrap().dynamic_attributes.extend([(283, 100.0), (1271, 25.0)]);
            s.skills.entry(owner_char).or_default().insert(3436, eve_db::TrainedSkillRecord { type_id: 3436, level: 5, skill_points: 256_000.0 });
            for (did, tid, oid) in [(d_ctrl, 2454u32, owner_char), (d_aban, 2454, 0), (d_salv, 32_787, owner_char)] { insert_drone_item(s, did, tid, oid, sys_id as i64, InventoryFlag::None, 1, None); }
        });
        drone_test_helpers::seed_active_drones(&ctx1, seed_drones());
        assert!(ctx1.systems.stop_system(sys_id).await);
    }

    let ctx2 = ServerContext::with_sde_and_repository(Arc::clone(&demo.sde), Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).unwrap()));
    drone_test_helpers::seed_active_drones(&ctx2, seed_drones());
    assert!(ctx2.systems.stop_system(sys_id).await);
    let (owner_sess, kw) = (SessionState { user_id: Some(base_ch.user_id), character_id: Some(owner_char), ship_id: Some(owner_ship), solar_system_id: Some(sys_id), ..Default::default() }, HashMap::new());
    async fn wake_unsafe_with_balls(
        c: &ServerContext,
        sys_id: u32,
        balls: &[(i64, u32, DVec3)],
    ) -> crate::system_actor::SystemHandle {
        let (rtx, holder) = hold_db_lock(&c.db).await;
        let h = c.db.with_snapshot(|_| c.systems.get_or_spawn(sys_id));
        let _ = h.get_ball_snapshot(0).await;
        for &(id, tid, pos) in balls {
            spawn_ball(c, sys_id, id, tid, pos);
        }
        assert!(h.view().active_drones_needs_sqlite_hydration && h.view().active_drones_in_space.is_empty());
        let _ = rtx.send(()); holder.await.unwrap(); h
    }

    wake_unsafe_with_balls(&ctx2, sys_id, &[]).await;
    assert!(super::super::safe_logoff_blocking_space_conditions(&ctx2, owner_char, owner_ship, sys_id).contains(&"SAFE_LOGOFF_DRONES_IN_SPACE") && ctx2.systems.stop_system(sys_id).await);

    let h = wake_unsafe_with_balls(&ctx2, sys_id, &[(owner_ship, 593, DVec3::ZERO)]).await;
    assert!(h.view().active_drones_needs_sqlite_hydration && handle_npcs_drones(&ctx2, &mut owner_sess.clone(), "entity", "CmdSalvage", &[], &kw).await.unwrap().unwrap_err().code == "TargetRequired" && ctx2.systems.stop_system(sys_id).await);

    let h = wake_unsafe_with_balls(
        &ctx2,
        sys_id,
        &[(owner_ship, 593, DVec3::ZERO), (d_aban, 2454, DVec3::new(100.0, 0.0, 0.0))],
    )
    .await;
    assert!(h.view().active_drones_needs_sqlite_hydration && handle_npcs_drones(&ctx2, &mut owner_sess.clone(), "entity", "CmdReconnectToDrones", &[PyRep::List(vec![PyRep::Integer(d_aban)])], &kw).await.unwrap().is_ok() && ctx2.systems.stop_system(sys_id).await);

    wake_unsafe_with_balls(&ctx2, sys_id, &[]).await;
    super::disconnect_drones_for_ship_on_warp_sync(&ctx2, owner_char, owner_ship, sys_id);
    assert!(drone_test_helpers::active_drone(&ctx2, d_ctrl).unwrap().parent_ship_id == 0 && ctx2.systems.stop_system(sys_id).await);

    wake_unsafe_with_balls(&ctx2, sys_id, &[]).await;
    assert_eq!(ctx2.systems.remove_active_drone_across_systems_sync(d_salv).unwrap().ball_id, d_salv);
    assert!(ctx2.systems.stop_system(sys_id).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scoop_claim_blocks_cmd_engage_and_web_cycle_without_cooldown_bypass() {
    use crate::services::combat_crimewatch::combat_npcs_drones::{apply_drone_web_cycle, check_unclaimed_engaged_drone_ready, handle_npcs_drones};
    use crate::system_actor::{ActiveModuleCycle, DroneScoopClaimAction};
    let ctx = Arc::new(test_ctx());
    let (sys_id, owner_char, owner_ship, npc_id, d_web) = (30_000_142u32, 90_998_501i64, 958_500_001i64, 958_500_002i64, 958_500_011i64);
    let mut owner_sess = setup_race_pilot(&ctx, owner_char, owner_ship, sys_id, 5);
    ctx.db.with_mut_snapshot(|snap| insert_drone_item(snap, d_web, 2454, owner_char, sys_id as i64, InventoryFlag::None, 1, None));
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    spawn_ball(&ctx, sys_id, d_web, 2454, DVec3::new(100.0, 0.0, 0.0));
    sys_handle.spawn_ball_with_combat(Ball {
        id: npc_id, type_id: 593, position: DVec3::new(1_000.0, 0.0, 0.0), velocity: DVec3::ZERO,
        max_velocity: 0.0, inertia: 0.0, mass: 1.0e6, radius: 40.0, speed_fraction: 0.0, mode: MovementMode::Stop,
    }, CombatState { shield_hp: 500.0, max_shield_hp: 500.0, armor_hp: 500.0, max_armor_hp: 500.0, structure_hp: 500.0, max_structure_hp: 500.0, ..Default::default() }).await.unwrap();
    sys_handle.add_target_lock(owner_ship, eve_destiny::TargetLock { target_id: npc_id, lock_time_ms: 0.0, remaining_lock_ms: 0.0, locked: true, max_range_m: None }).await.unwrap();
    let (drone_ball, target_ball) = (sys_handle.get_ball_snapshot(d_web).await.unwrap().unwrap().1, sys_handle.get_ball_snapshot(npc_id).await.unwrap().unwrap().1);
    let mut s_web = make_drone_state(d_web, d_web, 2454, owner_char, owner_ship, sys_id, false, 1);
    (s_web.target_id, s_web.optimal_range, s_web.web_speed_factor, s_web.damage_vector) = (Some(npc_id), 5_000.0, -30.0, DamageVector { kinetic: 50.0, ..Default::default() });
    drone_test_helpers::seed_active_drone(&ctx, s_web.clone());
    sys_handle.add_module_cycle(ActiveModuleCycle { ship_id: d_web, module_id: -d_web, target_id: Some(npc_id), duration_s: 5.0, ..Default::default() }).await.unwrap();

    sys_handle.drone_scoop_claim_op(d_web, DroneScoopClaimAction::ClaimPlayerScoop { char_id: owner_char }).await.unwrap();
    assert_eq!(check_unclaimed_engaged_drone_ready(&sys_handle, d_web, sys_id, Some(owner_ship), Some(owner_char), npc_id).await, (true, None));
    assert!(!apply_drone_web_cycle(&ctx, &sys_handle, &s_web, &drone_ball, npc_id, &target_ball).await);
    assert!(sys_handle.has_active_module_cycle_on_target(d_web, -d_web, npc_id), "claimed drone must preserve existing web cycle");
    sys_handle.try_remove_module_cycle(d_web, -d_web);
    assert!(!apply_drone_web_cycle(&ctx, &sys_handle, &s_web, &drone_ball, npc_id, &target_ball).await && !sys_handle.has_active_module_cycle_on_target(d_web, -d_web, npc_id));
    handle_npcs_drones(&ctx, &mut owner_sess, "entity", "CmdEngage", &[PyRep::List(vec![PyRep::Integer(d_web)]), PyRep::Integer(npc_id)], &HashMap::new()).await.unwrap().unwrap();
    assert_eq!((sys_handle.get_combat_state(npc_id).await.unwrap().unwrap().shield_hp, sys_handle.drone_next_ready_unix(d_web)), (500.0, None));

    sys_handle.drone_scoop_claim_op(d_web, DroneScoopClaimAction::ReleaseClaim).await.unwrap();
    assert!(apply_drone_web_cycle(&ctx, &sys_handle, &s_web, &drone_ball, npc_id, &target_ball).await && sys_handle.has_active_module_cycle_on_target(d_web, -d_web, npc_id));
    handle_npcs_drones(&ctx, &mut owner_sess, "entity", "CmdEngage", &[PyRep::List(vec![PyRep::Integer(d_web)]), PyRep::Integer(npc_id)], &HashMap::new()).await.unwrap().unwrap();
    assert!(sys_handle.get_combat_state(npc_id).await.unwrap().unwrap().shield_hp < 500.0 && sys_handle.drone_next_ready_unix(d_web).is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mid_volley_scoop_claim_still_advances_drone_cooldown_and_blocks_zero_cooldown_bypass() {
    use crate::services::combat_crimewatch::combat_npcs_drones::{finish_engaged_drone_cycle, handle_npcs_drones, step_engaged_drones_in_system};
    use crate::system_actor::{ActiveModuleCycle, DroneScoopClaimAction, DroneScoopClaimOutcome};
    let (ctx, (sys_id, owner_char, owner_ship, npc_id), (d_cmd, d_tick)) = (Arc::new(test_ctx()), (30_000_142u32, 90_998_801i64, 958_800_001i64, 958_800_002i64), (958_800_011i64, 958_800_012i64));
    let (now_unix, mut owner_sess, sys_handle) = (ctx.now_unix(), setup_race_pilot(&ctx, owner_char, owner_ship, sys_id, 5), ctx.systems.get_or_spawn(sys_id));
    ctx.db.with_mut_snapshot(|s| for id in [d_cmd, d_tick] { insert_drone_item(s, id, 2454, owner_char, sys_id as i64, InventoryFlag::None, 1, None); });
    for id in [d_cmd, d_tick] { spawn_ball(&ctx, sys_id, id, 2454, DVec3::new(100.0, 0.0, 0.0)); }
    sys_handle.spawn_ball_with_combat(Ball { id: npc_id, type_id: 593, position: DVec3::new(1_000.0, 0.0, 0.0), velocity: DVec3::ZERO, max_velocity: 0.0, inertia: 0.0, mass: 1.0e6, radius: 40.0, speed_fraction: 0.0, mode: MovementMode::Stop }, CombatState { shield_hp: 500.0, max_shield_hp: 500.0, armor_hp: 500.0, max_armor_hp: 500.0, structure_hp: 500.0, max_structure_hp: 500.0, ..Default::default() }).await.unwrap();
    sys_handle.add_target_lock(owner_ship, eve_destiny::TargetLock { target_id: npc_id, lock_time_ms: 0.0, remaining_lock_ms: 0.0, locked: true, max_range_m: None }).await.unwrap();
    let mk_eng = |id| { let mut st = make_drone_state(id, id, 2454, owner_char, owner_ship, sys_id, false, 1); (st.target_id, st.optimal_range, st.web_speed_factor, st.damage_vector) = (Some(npc_id), 5_000.0, -30.0, DamageVector { kinetic: 50.0, ..Default::default() }); st };
    drone_test_helpers::seed_active_drones(&ctx, [mk_eng(d_cmd), mk_eng(d_tick)]);

    // (a) `finish_engaged_drone_cycle` + (b) `step_engaged_drones_in_system` both advance cooldown across mid-volley claims.
    sys_handle.add_module_cycle(ActiveModuleCycle { ship_id: d_cmd, module_id: -d_cmd, target_id: Some(npc_id), duration_s: 5.0, ..Default::default() }).await.unwrap();
    sys_handle.drone_scoop_claim_op(d_cmd, DroneScoopClaimAction::ClaimPlayerScoop { char_id: owner_char }).await.unwrap();
    finish_engaged_drone_cycle(&ctx, &sys_handle, d_cmd, owner_char, owner_ship, npc_id, false, true, now_unix + 10).await;
    assert!(sys_handle.drone_next_ready_unix(d_cmd) == Some(now_unix + 10) && sys_handle.has_active_module_cycle_on_target(d_cmd, -d_cmd, npc_id));
    sys_handle.drone_scoop_claim_op(d_cmd, DroneScoopClaimAction::ReleaseClaim).await.unwrap();
    handle_npcs_drones(&ctx, &mut owner_sess, "entity", "CmdEngage", &[PyRep::List(vec![PyRep::Integer(d_cmd)]), PyRep::Integer(npc_id)], &HashMap::new()).await.unwrap().unwrap();
    assert_eq!(sys_handle.get_combat_state(npc_id).await.unwrap().unwrap().shield_hp, 500.0);

    let ((rtx, holder), (c2, h2)) = (hold_db_lock(&ctx.db).await, (Arc::clone(&ctx), sys_handle.clone()));
    let step_task = tokio::spawn(async move { step_engaged_drones_in_system(&c2, &h2, now_unix).await; });
    for _ in 0..500 { if sys_handle.get_combat_state(npc_id).await.unwrap().unwrap().shield_hp < 500.0 { break; } tokio::time::sleep(std::time::Duration::from_millis(2)).await; }
    let hp_after_first = sys_handle.get_combat_state(npc_id).await.unwrap().unwrap().shield_hp;
    assert!(hp_after_first < 500.0 && matches!(sys_handle.drone_scoop_claim_op(d_tick, DroneScoopClaimAction::ClaimPlayerScoop { char_id: owner_char }).await.unwrap(), DroneScoopClaimOutcome::Claimed(_)));
    let _ = rtx.send(()); holder.await.unwrap(); step_task.await.unwrap();
    sys_handle.drone_scoop_claim_op(d_tick, DroneScoopClaimAction::ReleaseClaim).await.unwrap();
    assert!(sys_handle.drone_next_ready_unix(d_tick).is_some_and(|t| t > now_unix));
    step_engaged_drones_in_system(&ctx, &sys_handle, now_unix).await;
    assert_eq!(sys_handle.get_combat_state(npc_id).await.unwrap().unwrap().shield_hp, hp_after_first);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disconnected_owned_drone_preserves_ownership_on_warping_or_unavailable_scoop_and_blocks_theft() {
    use crate::services::combat_crimewatch::combat_npcs_drones::handle_npcs_drones;
    let ctx = Arc::new(test_ctx());
    let ((sys_id, owner_char, thief_char, owner_ship, thief_ship, d_id), kw) = ((30_000_142u32, 90_998_601i64, 90_998_602i64, 958_600_001i64, 958_600_002i64, 958_600_011i64), HashMap::new());
    let mut owner_sess = setup_race_pilot(&ctx, owner_char, owner_ship, sys_id, 5);
    let mut thief_sess = setup_race_pilot(&ctx, thief_char, thief_ship, sys_id, 5);
    ctx.db.with_mut_snapshot(|s| insert_drone_item(s, d_id, 2454, owner_char, sys_id as i64, InventoryFlag::None, 1, None));
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    spawn_ball(&ctx, sys_id, d_id, 2454, DVec3::new(100.0, 0.0, 0.0));
    let d_st = make_drone_state(d_id, d_id, 2454, owner_char, 0, sys_id, false, 4);
    drone_test_helpers::seed_active_drone(&ctx, d_st.clone());
    let assert_owned = || {
        let st = drone_test_helpers::active_drone(&ctx, d_id).expect("disconnected drone stays in space");
        assert!(!st.is_abandoned && st.owner_char_id == owner_char && st.parent_ship_id == 0);
        assert_eq!(ctx.db.with_snapshot(|s| (s.items[&d_id].location_id, s.items[&d_id].flag, s.items[&d_id].owner_id)), (sys_id as i64, InventoryFlag::None, owner_char));
    };

    let _ = sys_handle.set_movement_mode(owner_ship, MovementMode::Warp { origin: DVec3::ZERO, destination: DVec3::new(1e6, 0.0, 0.0), warp_speed_au_s: 3.0, total_distance: 1e6, phase: eve_destiny::WarpPhase::Cruising, elapsed_warp_time: 1.0 }).await;
    assert!(!super::try_atomic_scoop_drone(&ctx, &sys_handle, &d_st, owner_ship).await);
    assert_eq!(handle_npcs_drones(&ctx, &mut owner_sess, "ship", "ScoopToDroneBay", &[PyRep::Integer(d_id)], &kw).await.unwrap().unwrap_err().code, "DroneNotInSpace");
    assert_owned();

    assert!(sys_handle.remove_ball(owner_ship).await.is_some());
    spawn_ball(&ctx, sys_id, owner_ship, 593, DVec3::ZERO);
    ctx.db.with_mut_snapshot(|s| { s.sp6_lifecycle.disconnected_ships.insert(owner_char, eve_db::DisconnectedShipEntry { char_id: owner_char, ship_id: owner_ship, ship_type_id: 593, solar_system_id: sys_id, disconnected_at_unix: 100, remove_at_unix: 200, ..Default::default() }); });
    assert!(!super::try_atomic_scoop_drone(&ctx, &sys_handle, &d_st, owner_ship).await);
    assert_eq!(handle_npcs_drones(&ctx, &mut owner_sess, "ship", "ScoopToDroneBay", &[PyRep::Integer(d_id)], &kw).await.unwrap().unwrap_err().code, "DroneNotInSpace");
    assert_owned();
    assert_eq!(handle_npcs_drones(&ctx, &mut thief_sess, "ship", "ScoopToDroneBay", &[PyRep::Integer(d_id)], &kw).await.unwrap().unwrap_err().code, "DroneOwnedByOther");

    ctx.db.with_mut_snapshot(|s| { s.sp6_lifecycle.disconnected_ships.remove(&owner_char); });
    assert!(super::try_atomic_scoop_drone(&ctx, &sys_handle, &d_st, owner_ship).await);
    assert_eq!(ctx.db.with_snapshot(|s| (s.items[&d_id].location_id, s.items[&d_id].flag, s.items[&d_id].owner_id)), (owner_ship, InventoryFlag::DroneBay, owner_char));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn step_returning_drones_preserves_ownership_while_warping_unclaimed_and_claimed() {
    use crate::services::combat_crimewatch::combat_npcs_drones::handle_npcs_drones;
    use crate::system_actor::{DroneScoopClaimAction, DroneScoopClaimOutcome};
    let ctx = Arc::new(test_ctx());
    let ((sys_id, owner_char, thief_char, owner_ship, thief_ship), (d_unclaimed, d_claimed), kw) =
        ((30_000_142u32, 90_998_701i64, 90_998_702i64, 958_700_001i64, 958_700_002i64), (958_700_011i64, 958_700_012i64), HashMap::new());
    let _owner_sess = setup_race_pilot(&ctx, owner_char, owner_ship, sys_id, 5);
    let mut thief_sess = setup_race_pilot(&ctx, thief_char, thief_ship, sys_id, 5);
    ctx.db.with_mut_snapshot(|s| for id in [d_unclaimed, d_claimed] {
        insert_drone_item(s, id, 2454, owner_char, sys_id as i64, InventoryFlag::None, 1, None);
    });
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    for id in [d_unclaimed, d_claimed] { spawn_ball(&ctx, sys_id, id, 2454, DVec3::new(100.0, 0.0, 0.0)); }
    drone_test_helpers::seed_active_drone(&ctx, make_drone_state(d_claimed, d_claimed, 2454, owner_char, owner_ship, sys_id, false, 4));
    assert!(matches!(sys_handle.drone_scoop_claim_op(d_claimed, DroneScoopClaimAction::ClaimReturnScoop { expected_owner: owner_char, target_ship_id: owner_ship }).await.unwrap(), DroneScoopClaimOutcome::Claimed(_)));
    super::disconnect_drones_for_ship_on_warp_sync(&ctx, owner_char, owner_ship, sys_id);
    drone_test_helpers::seed_active_drone(&ctx, make_drone_state(d_unclaimed, d_unclaimed, 2454, owner_char, owner_ship, sys_id, false, 4));
    let _ = sys_handle.set_movement_mode(owner_ship, MovementMode::Warp { origin: DVec3::ZERO, destination: DVec3::new(1e6, 0.0, 0.0), warp_speed_au_s: 3.0, total_distance: 1e6, phase: eve_destiny::WarpPhase::Cruising, elapsed_warp_time: 1.0 }).await;
    super::step_returning_drones(&ctx).await;

    let st_u = drone_test_helpers::active_drone(&ctx, d_unclaimed).expect("unclaimed returning drone stays in space");
    assert!(!st_u.is_abandoned && st_u.owner_char_id == owner_char && st_u.parent_ship_id == owner_ship);
    assert_eq!(ctx.db.with_snapshot(|s| (s.items[&d_unclaimed].location_id, s.items[&d_unclaimed].flag, s.items[&d_unclaimed].owner_id)), (sys_id as i64, InventoryFlag::None, owner_char));
    assert_eq!(handle_npcs_drones(&ctx, &mut thief_sess, "ship", "ScoopToDroneBay", &[PyRep::Integer(d_unclaimed)], &kw).await.unwrap().unwrap_err().code, "DroneOwnedByOther");

    super::release_scoop_claim_and_apply_pending(&ctx, &sys_handle, d_claimed, None).await;
    let st_c = drone_test_helpers::active_drone(&ctx, d_claimed).expect("claimed returning drone preserves disconnect");
    assert!(!st_c.is_abandoned && st_c.owner_char_id == owner_char && st_c.parent_ship_id == 0);
    assert_eq!(handle_npcs_drones(&ctx, &mut thief_sess, "ship", "ScoopToDroneBay", &[PyRep::Integer(d_claimed)], &kw).await.unwrap().unwrap_err().code, "DroneOwnedByOther");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drone_return_zero_capacity_reconnect_guards_and_shutdown_cleanup() {
    use crate::router::context::ActiveFighterSquadron;
    use eve_dogma::{DogmaItemState, ProjectedEwarEffect};

    let ctx = Arc::new(test_ctx());
    let sys_id = 30_000_142u32;
    let char_id = 90_998_801i64;
    let ship_id = 958_800_001i64;
    let target_ship_id = 958_800_002i64;
    let drone_zero_bay = 958_800_010i64;
    let drone_distinct_item = 958_800_111i64;
    let drone_distinct_ball = 958_800_211i64;
    let drone_ghost_no_item = 958_800_012i64;
    let drone_ghost_no_ball = 958_800_013i64;
    let f_item = 958_800_020i64;
    let f_ball = 958_800_021i64;
    let kw = HashMap::new();

    let mut sess = setup_race_pilot(&ctx, char_id, ship_id, sys_id, 5);
    ctx.db
        .acquire_online_lock(
            sess.user_id.unwrap(),
            958_801,
            Some(char_id),
            true,
            ctx.now_unix(),
        )
        .unwrap();
    let sys_handle = ctx.systems.get_or_spawn(sys_id);

    // 1. Zero-capacity drone bays (587 Rifter & 670 Capsule) reject return scoops (`CMB-110`).
    ctx.db.with_mut_snapshot(|snap| {
        insert_drone_item(snap, drone_zero_bay, 2454, char_id, sys_id as i64, InventoryFlag::None, 1, None);
    });
    spawn_ball(&ctx, sys_id, drone_zero_bay, 2454, DVec3::new(300.0, 0.0, 0.0));
    for zero_cap_hull in [587u32, 670u32] {
        ctx.db.with_mut_snapshot(|snap| {
            let sh = snap.items.get_mut(&ship_id).unwrap();
            sh.type_id = zero_cap_hull;
            sh.dynamic_attributes.remove(&283);
        });
        ctx.invalidate_ship_fitting(ship_id);
        drone_test_helpers::seed_active_drone(
            &ctx,
            make_drone_state(drone_zero_bay, drone_zero_bay, 2454, char_id, ship_id, sys_id, false, 4),
        );
        handle_cmd_return_bay(&ctx, &mut sess, &[PyRep::List(vec![PyRep::Integer(drone_zero_bay)])], &kw)
            .await
            .unwrap();
        assert!(
            drone_test_helpers::has_active_drone(&ctx, drone_zero_bay),
            "hull {zero_cap_hull} with 0m3 bay must not scoop via CmdReturnBay"
        );
        super::step_returning_drones(&ctx).await;
        assert_eq!(
            ctx.db.with_snapshot(|s| (s.items[&drone_zero_bay].location_id, s.items[&drone_zero_bay].flag)),
            (sys_id as i64, InventoryFlag::None),
            "hull {zero_cap_hull} with 0m3 bay must not scoop on step_returning_drones"
        );
    }

    // Restore Tristan (593, 40m3 / 25Mbps) for reconnect & shutdown tests.
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.get_mut(&ship_id).unwrap().type_id = 593;
        insert_drone_item(snap, drone_distinct_item, 2454, 0, sys_id as i64, InventoryFlag::None, 1, Some(drone_distinct_ball));
        insert_drone_item(snap, drone_ghost_no_ball, 2454, 0, sys_id as i64, InventoryFlag::None, 1, None);
        insert_drone_item(snap, target_ship_id, 593, char_id + 1, sys_id as i64, InventoryFlag::None, 1, None);
        insert_drone_item(snap, f_item, 23_057, char_id, sys_id as i64, InventoryFlag::None, 9, None);
    });
    ctx.invalidate_ship_fitting(ship_id);
    drone_test_helpers::remove_active_drone(&ctx, drone_zero_bay);

    let mut d_distinct = make_drone_state(drone_distinct_ball, drone_distinct_item, 2454, 0, 0, sys_id, false, 0);
    (d_distinct.is_abandoned, d_distinct.original_owner_char_id) = (true, char_id);
    let mut d_no_item = make_drone_state(drone_ghost_no_item, drone_ghost_no_item, 2454, 0, 0, sys_id, false, 0);
    (d_no_item.is_abandoned, d_no_item.original_owner_char_id) = (true, char_id);
    let mut d_no_ball = make_drone_state(drone_ghost_no_ball, drone_ghost_no_ball, 2454, 0, 0, sys_id, false, 0);
    (d_no_ball.is_abandoned, d_no_ball.original_owner_char_id) = (true, char_id);

    spawn_ball(&ctx, sys_id, drone_distinct_ball, 2454, DVec3::new(600.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, drone_ghost_no_item, 2454, DVec3::new(700.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, target_ship_id, 593, DVec3::new(2_000.0, 0.0, 0.0));
    spawn_ball(&ctx, sys_id, f_ball, 23_057, DVec3::new(900.0, 0.0, 0.0));
    drone_test_helpers::seed_active_drones(&ctx, [d_distinct, d_no_item, d_no_ball]);

    // 2. CmdReconnectToDrones rejects docked & cloaked states, rejects ghost entries, and emits
    //    `OnDroneStateChange` with `drone_id == drone_item_id` plus character notice (`CMB-111`).
    sess.station_id = Some(60_003_760);
    assert_eq!(
        super::handle_cmd_reconnect_to_drones(&ctx, &mut sess, &[PyRep::Integer(drone_distinct_item)], &kw)
            .await
            .unwrap_err()
            .code,
        "ShipNotInSpace"
    );
    sess.station_id = None;

    let _ = sys_handle.try_update_combat_state(ship_id, |cs| {
        cs.is_cloaked = true;
        cs.gate_cloak_remaining_ticks = 0;
    });
    assert_eq!(
        super::handle_cmd_reconnect_to_drones(&ctx, &mut sess, &[PyRep::Integer(drone_distinct_item)], &kw)
            .await
            .unwrap_err()
            .code,
        "ShipCloaked"
    );
    let _ = sys_handle.try_update_combat_state(ship_id, |cs| {
        cs.is_cloaked = false;
    });

    // Ghost candidates (no DB item or no live ball) are skipped.
    let _ = super::handle_cmd_reconnect_to_drones(
        &ctx,
        &mut sess,
        &[PyRep::List(vec![PyRep::Integer(drone_ghost_no_item), PyRep::Integer(drone_ghost_no_ball)])],
        &kw,
    )
    .await
    .unwrap();
    assert!(drone_test_helpers::active_drone(&ctx, drone_ghost_no_item).unwrap().is_abandoned);
    assert!(drone_test_helpers::active_drone(&ctx, drone_ghost_no_ball).unwrap().is_abandoned);

    let _ = ctx.drain_notifications_for_char(char_id);
    super::handle_cmd_reconnect_to_drones(
        &ctx,
        &mut sess,
        &[PyRep::List(vec![PyRep::Integer(drone_distinct_item)])],
        &kw,
    )
    .await
    .unwrap();
    assert!(!drone_test_helpers::active_drone(&ctx, drone_distinct_ball).unwrap().is_abandoned);
    let recon_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        recon_notifs.iter().any(|n| {
            n.event == "OnDroneStateChange"
                && n.args.first().and_then(|v| v.as_i64()) == Some(drone_distinct_item)
        }),
        "reconnect must emit OnDroneStateChange keyed by drone_item_id ({drone_distinct_item}), not ball_id ({drone_distinct_ball}): {recon_notifs:?}"
    );

    // 3. `abandon_drones_and_fighters_for_ship_sync` persists drone ball positions (`CMB-112a`) and
    //    clears active fighter projected EWAR cycles on abandoned carrier departure (`CMB-112b`).
    crate::services::fighter_test_helpers::insert_active_fighter_in_system(
        &ctx,
        sys_id,
        f_ball,
        ActiveFighterSquadron {
            ball_id: f_ball,
            item_id: f_item,
            type_id: 23_057,
            owner_char_id: char_id,
            parent_ship_id: ship_id,
            tube_index: 0,
            squadron_size: 9,
            target_id: Some(target_ship_id),
            is_abandoned: false,
            mwd_active: false,
        },
    );
    let synth_ewar_id = -(f_ball * 10 + 1);
    let synth = DogmaItemState::from_sde(synth_ewar_id, 526, &ctx.sde);
    ctx.upsert_projected_ewar_on_ship(
        ship_id,
        target_ship_id,
        ProjectedEwarEffect {
            source_module_id: synth_ewar_id,
            source_module_type_id: 526,
            charge_type_id: None,
            distance: 0.0,
            overloaded: false,
            effective_module: synth,
        },
    );
    assert!(
        !sys_handle
            .view()
            .ewar
            .projected_ewar
            .get(&target_ship_id)
            .map(|v| v.is_empty())
            .unwrap_or(true)
    );

    super::abandon_drones_and_fighters_for_ship_sync(&ctx, char_id, ship_id, sys_id);
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.item_positions.get(&drone_distinct_item).copied(), Some([600.0, 0.0, 0.0]));
        assert_eq!(snap.item_positions.get(&drone_distinct_ball).copied(), Some([600.0, 0.0, 0.0]));
    });
    assert!(
        sys_handle
            .view()
            .ewar
            .projected_ewar
            .get(&target_ship_id)
            .map(|v| v.is_empty())
            .unwrap_or(true),
        "abandoned fighters must clear projected EWAR cycles from target ship"
    );

    // Missing ship ball rejects reconnect (`ShipNotInSpace`) (`CMB-111a`).
    sys_handle.try_remove_ball(ship_id);
    assert_eq!(
        super::handle_cmd_reconnect_to_drones(&ctx, &mut sess, &[], &kw)
            .await
            .unwrap_err()
            .code,
        "ShipNotInSpace"
    );
}
