//! Semantic unit tests split from `combat_fighters_extra_unit_tests`.

use super::combat_fighters_extra_unit_tests::*;
use crate::router::context::ActiveFighterSquadron;
use crate::services::combat_crimewatch::combat_fighters::combat_fighters_tests::{
    make_fighter_ctx_and_session, make_fighter_item,
};
use crate::services::combat_crimewatch::combat_fighters::fighter_test_helpers;
use crate::services::combat_crimewatch::combat_fighters::*;
use eve_db::InventoryFlag;
use eve_destiny::{Ball, CombatState, MovementMode};
use eve_proto::PyRep;
use glam::DVec3;
use std::collections::HashMap;

#[tokio::test]
async fn launch_and_unload_tube_edge_cases_warp_tether_rearm_and_empty() {
    let (ctx, mut session, char_id, ship_id, sys_id) = make_fighter_ctx_and_session();
    let kw = HashMap::new();

    // 1. UnloadTubeToFighterBay invalid tube and empty tube returning Bool(false)
    let err_neg = handle_fighters(
        &ctx,
        &mut session,
        "fighterMgr",
        "UnloadTubeToFighterBay",
        &[PyRep::Integer(-1)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err_neg.code, "InvalidFighterTube");

    let empty_unload = handle_fighters(
        &ctx,
        &mut session,
        "fighterMgr",
        "UnloadTubeToFighterBay",
        &[PyRep::Integer(0)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(empty_unload, PyRep::Bool(false));

    // 2. LaunchFightersFromTubes when ship ball is not in space -> ShipNotInSpace
    let err_not_in_space = handle_fighters(
        &ctx,
        &mut session,
        "fighterMgr",
        "LaunchFightersFromTubes",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err_not_in_space.code, "ShipNotInSpace");

    // 3. Ship in Warp -> CannotOpenFighterTubesWhileWarping
    let warp_mode = MovementMode::new_warp(DVec3::ZERO, DVec3::new(100_000.0, 0.0, 0.0), 3.0);
    spawn_carrier_ball(&ctx, sys_id, ship_id, 23_915, DVec3::ZERO, warp_mode, CombatState::default()).await;
    let err_warp = handle_fighters(
        &ctx,
        &mut session,
        "fighterMgr",
        "LaunchFightersFromTubes",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err_warp.code, "CannotOpenFighterTubesWhileWarping");

    // 4. Stop ship, test EmptyFighterTube when no tubes loaded
    spawn_carrier_ball(&ctx, sys_id, ship_id, 23_915, DVec3::ZERO, MovementMode::Stop, CombatState::default()).await;
    let err_empty = handle_fighters(
        &ctx,
        &mut session,
        "fighterMgr",
        "LaunchFightersFromTubes",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err_empty.code, "EmptyFighterTube");

    // 5. Load tube 0, set rearm timer -> TubeRearming; clear rearm timer and launch with no args -> returns List
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            602_001,
            make_fighter_item(602_001, 23_057, char_id, ship_id, InventoryFlag::FighterBay, 9),
        );
    });
    fighter_test_helpers::set_fighter_tube_load(&ctx, ship_id, 0, 602_001);
    fighter_test_helpers::set_fighter_tube_rearm_unix(&ctx, ship_id, 0, ctx.now_unix() + 60);
    let err_rearm = handle_fighters(
        &ctx,
        &mut session,
        "fighterMgr",
        "LaunchFightersFromTubes",
        &[PyRep::Integer(0)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err_rearm.code, "TubeRearming");

    fighter_test_helpers::clear_fighter_tube_rearm_unix(&ctx, ship_id, 0);
    let launched = handle_fighters(
        &ctx,
        &mut session,
        "fighterMgr",
        "LaunchFightersFromTubes",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    let PyRep::List(ball_list) = launched else { panic!("expected list of launched ball IDs") };
    assert_eq!(ball_list.len(), 1);

    // 6. Calling LaunchFightersFromTubes again with no args while fighter is active -> FighterAlreadyLaunched
    let err_already = handle_fighters(
        &ctx,
        &mut session,
        "fighterMgr",
        "LaunchFightersFromTubes",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err_already.code, "FighterAlreadyLaunched");

    // 7. UnloadTubeToFighterBay while tube 0 is deployed in space -> FighterAlreadyLaunched
    let err_unload_active = handle_fighters(
        &ctx,
        &mut session,
        "fighterMgr",
        "UnloadTubeToFighterBay",
        &[PyRep::Integer(0)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err_unload_active.code, "FighterAlreadyLaunched");
}

#[tokio::test]
async fn scoop_abandoned_fighter_corpmate_access_docked_and_bay_capacity_checks() {
    let (ctx, mut session, char_id, ship_id, sys_id) = make_fighter_ctx_and_session();
    let kw = HashMap::new();
    spawn_carrier_ball(&ctx, sys_id, ship_id, 23_915, DVec3::ZERO, MovementMode::Stop, CombatState::default()).await;

    // 1. Docked check -> ShipDocked
    let mut docked_sess = session.clone();
    docked_sess.station_id = Some(60_003_760);
    let err_docked = handle_fighters(
        &ctx,
        &mut docked_sess,
        "fighterMgr",
        "CmdScoopAbandonedFighterFromSpace",
        &[PyRep::Integer(440_001)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err_docked.code, "ShipDocked");

    // 2. Invalid fighter ID (<= 0) -> InvalidFighterID
    let err_id = handle_fighters(
        &ctx,
        &mut session,
        "fighterMgr",
        "CmdScoopAbandonedFighterFromSpace",
        &[PyRep::Integer(0)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err_id.code, "InvalidFighterID");

    // 3. Abandoned fighter owned by foreign corporation character -> NotFighterOwner
    let f_ball = 440_001i64;
    let f_item = 540_001i64;
    let other_char = 90_099_001i64;
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    sys_handle
        .spawn_ball_with_combat(
            Ball {
                id: f_ball,
                type_id: 23_057,
                position: DVec3::new(500.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 2_000.0,
                inertia: 0.5,
                mass: 25_000.0,
                radius: 25.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState::default(),
        )
        .await
        .unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters[&char_id].clone();
        ch.character_id = other_char;
        ch.corporation_id = 98_999_999; // different corp
        snap.characters.insert(other_char, ch);
        snap.items.insert(
            f_item,
            make_fighter_item(f_item, 23_057, other_char, sys_id as i64, InventoryFlag::None, 9),
        );
    });
    fighter_test_helpers::insert_active_fighter(
        &ctx,
        f_ball,
        ActiveFighterSquadron {
            ball_id: f_ball,
            item_id: f_item,
            type_id: 23_057,
            owner_char_id: other_char,
            parent_ship_id: 0,
            tube_index: 0,
            squadron_size: 9,
            target_id: None,
            is_abandoned: true,
            mwd_active: false,
        },
    );
    let err_foreign = handle_fighters(
        &ctx,
        &mut session,
        "fighterMgr",
        "CmdScoopAbandonedFighterFromSpace",
        &[PyRep::Integer(f_ball)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err_foreign.code, "NotFighterOwner");

    // 4. Put other_char in same corp, but fill carrier's fighter bay (capacity 50_000m3) with 45 units (45_000m3)
    // so scooping 9 units (9_000m3) exceeds 50_000m3 -> FighterBayFull!
    ctx.db.with_mut_snapshot(|snap| {
        let caller_corp = snap.characters[&char_id].corporation_id;
        snap.characters.get_mut(&other_char).unwrap().corporation_id = caller_corp;
        snap.items.insert(
            540_002,
            make_fighter_item(540_002, 23_057, char_id, ship_id, InventoryFlag::FighterBay, 45),
        );
    });
    let err_full = handle_fighters(
        &ctx,
        &mut session,
        "fighterMgr",
        "CmdScoopAbandonedFighterFromSpace",
        &[PyRep::Integer(f_ball)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err_full.code, "FighterBayFull");

    // 5. Reduce fighter bay usage and scoop corpmate's abandoned fighter -> succeeds and transfers ownership to char_id
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.remove(&540_002);
    });
    let ok_scoop = handle_fighters(
        &ctx,
        &mut session,
        "fighterMgr",
        "CmdScoopAbandonedFighterFromSpace",
        &[PyRep::Integer(f_ball)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(ok_scoop, PyRep::Bool(true));
    assert_eq!(ctx.db.get_item(f_item).unwrap().owner_id, char_id);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r6_f2_03_world_sim_live_callers_hydrate_unhydrated_fighters() {
    use crate::router::ServerContext;
    use eve_db::{InventoryItemRecord, SystemDynamicState, WorldRepository};
    use std::sync::Arc;

    let sde = Arc::new(
        eve_sde::SdeRegistry::open(&eve_sde::SdeRegistry::default_db_path())
            .expect("default SDE must open"),
    );
    let (sys_a, ship_id, f1_id, f_ab, f_kill) = (
        30_000_142_u32,
        880_013_001_i64,
        880_013_101_i64,
        880_013_102_i64,
        880_013_103_i64,
    );
    let sq = |ball_id: i64, tube_index: usize| ActiveFighterSquadron {
        ball_id,
        item_id: ball_id,
        type_id: 23_057,
        owner_char_id: 90_000_001,
        parent_ship_id: ship_id,
        tube_index,
        squadron_size: 7,
        target_id: None,
        is_abandoned: false,
        mwd_active: false,
    };
    let base_rows = vec![
        (
            format!("tl:{ship_id}:0"),
            serde_json::json!({ "TubeLoadTyped": [[ship_id, 0], f1_id, 23_057] }),
        ),
        (
            format!("sq:{f_ab}"),
            serde_json::json!({ "Squadron": sq(f_ab, 1) }),
        ),
        (
            format!("sq:{f_kill}"),
            serde_json::json!({ "Squadron": sq(f_kill, 2) }),
        ),
    ];

    for case in 0..4 {
        let db = Arc::new(WorldRepository::with_demo_seed());
        db.with_mut_snapshot(|s| {
            s.system_states.insert(
                sys_a,
                SystemDynamicState {
                    solar_system_id: sys_a,
                    ..Default::default()
                },
            );
            s.items.insert(
                ship_id,
                InventoryItemRecord {
                    item_id: ship_id,
                    type_id: 23_915,
                    owner_id: 90_000_001,
                    location_id: sys_a as i64,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            for (iid, loc_id, flag) in [
                (f1_id, ship_id, InventoryFlag::FighterBay),
                (f_ab, sys_a as i64, InventoryFlag::None),
                (f_kill, sys_a as i64, InventoryFlag::None),
            ] {
                s.items.insert(
                    iid,
                    InventoryItemRecord {
                        item_id: iid,
                        type_id: 23_057,
                        owner_id: 90_000_001,
                        location_id: loc_id,
                        flag,
                        quantity: 9,
                        singleton: false,
                        ..Default::default()
                    },
                );
            }
        });
        db.with_sqlite_conn(|c| {
            eve_db::sqlite_store::system_checkpoint::replace_system_checkpoints_for_kind(
                c,
                sys_a,
                eve_db::sqlite_store::system_checkpoint::KIND_FIGHTERS,
                &base_rows,
                100,
            )
        })
        .unwrap();
        let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));

        let ((htx, hrx), (rtx, rrx), d) = (
            std::sync::mpsc::channel(),
            std::sync::mpsc::channel(),
            Arc::clone(&db),
        );
        let holder = std::thread::spawn(move || {
            d.with_mut_snapshot(|_| {
                htx.send(()).unwrap();
                let _ = rrx.recv();
            });
        });
        hrx.recv().unwrap();
        let h = tokio::task::spawn_blocking({
            let r = Arc::clone(&ctx.systems);
            move || r.get_or_spawn(sys_a)
        })
        .await
        .unwrap();
        let _ = rtx.send(());
        holder.join().unwrap();

        assert!(
            h.test_with_actor_state_async(|st| st.fighters_needs_sqlite_hydration)
                .await
        );
        match case {
            0 => assert!(
                crate::services::inventory_stacking::inventory_stacking_ops::snapshot_loaded_tube_items(&ctx)
                    .contains(&f1_id)
            ),
            1 => {
                crate::sp6_lifecycle::drone_return::abandon_drones_and_fighters_for_ship_sync(
                    &ctx, 90_000_001, ship_id, sys_a,
                );
                assert!(h
                    .view()
                    .fighters
                    .active_fighters
                    .get(&f_ab)
                    .is_some_and(|s| s.is_abandoned));
            }
            2 => {
                crate::combat::death_pipeline::cleanup_destroyed_non_ship_ball_sync(
                    &ctx, sys_a, f_kill,
                );
                assert!(
                    !h.view().fighters.active_fighters.contains_key(&f_kill)
                        && h.view().fighters.tube_loads.get(&(ship_id, 0))
                            == Some(&(f1_id, 23_057))
                );
            }
            _ => assert_eq!(
                crate::services::agents_missions::agents_standings_arcs::resolve_runtime_killer_char_id(&ctx, f_ab),
                90_000_001
            ),
        }
        assert!(
            !h.test_with_actor_state_async(|st| st.fighters_needs_sqlite_hydration)
                .await
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r7_f2_03_abandon_drones_and_fighters_cold_fallback_after_actor_shutdown() {
    use crate::router::ServerContext;
    use crate::system_actor::load_cold_fighters_for_system;
    use eve_db::{InventoryItemRecord, SystemDynamicState, WorldRepository};
    use std::sync::Arc;

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "evomu_r7_f2_03_cold_abandon_{}_{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let (sys_b, ship_id, f_ab) = (30_002_187_u32, 200_000_001_i64, 630_902_i64);
    let db = Arc::new(
        WorldRepository::open_sqlite(&dir.join("cold_abandon.sqlite")).expect("open sqlite"),
    );
    db.with_mut_snapshot(|s| {
        s.system_states.insert(
            sys_b,
            SystemDynamicState {
                solar_system_id: sys_b,
                ..Default::default()
            },
        );
        s.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 23_915,
                owner_id: 90_000_001,
                location_id: sys_b as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        s.items.insert(
            f_ab,
            InventoryItemRecord {
                item_id: f_ab,
                type_id: 23_057,
                owner_id: 90_000_001,
                location_id: sys_b as i64,
                flag: InventoryFlag::None,
                quantity: 9,
                singleton: true,
                ..Default::default()
            },
        );
    });
    let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));

    let h_dead = ctx.systems.get_or_spawn(sys_b);
    fighter_test_helpers::insert_active_fighter_in_system(
        &ctx,
        sys_b,
        f_ab,
        ActiveFighterSquadron {
            ball_id: f_ab,
            item_id: f_ab,
            type_id: 23_057,
            owner_char_id: 90_000_001,
            parent_ship_id: ship_id,
            tube_index: 1,
            squadron_size: 5,
            target_id: None,
            is_abandoned: false,
            mwd_active: false,
        },
    );
    h_dead.flush_fighter_checkpoint().await.unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    h_dead
        .cmd_tx
        .send(crate::system_actor::SystemCommand::ShutdownActor { reply: tx })
        .await
        .unwrap();
    let _ = rx.await;
    h_dead.cmd_tx.closed().await;
    drop(h_dead);

    crate::sp6_lifecycle::drone_return::abandon_drones_and_fighters_for_ship_sync(
        &ctx, 90_000_001, ship_id, sys_b,
    );
    assert!(load_cold_fighters_for_system(&db, Some(&sde), sys_b)
        .unwrap()
        .active_fighters
        .get(&f_ab)
        .is_some_and(|sq| sq.is_abandoned));
    let _ = std::fs::remove_dir_all(&dir);
}
