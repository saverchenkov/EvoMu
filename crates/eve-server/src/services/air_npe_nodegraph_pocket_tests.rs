use super::*;
use crate::services::air_npe_nodegraph_runner::on_start_tutorial;
use crate::services::combat_crimewatch::combat_fighters::combat_fighters_tests::make_fighter_ctx_and_session;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_air_npe_pocket_spawn_move_ship_and_cleanup() {
    let (ctx, mut session, char_id, ship_id, sys_id) = make_fighter_ctx_and_session();
    session.station_id = Some(60_003_760);

    // 1. Spawn NPE pocket and verify idempotency on second call
    let (inst_id, obj_ids, npc_ids) =
        spawn_or_get_npe_pocket(&ctx, char_id, sys_id, NPE_DUNGEON_SCENE_1_ID);
    assert!(inst_id > 0);
    assert_eq!(obj_ids.len(), 2);
    assert_eq!(npc_ids.len(), 1);

    let (inst_id2, obj_ids2, npc_ids2) =
        spawn_or_get_npe_pocket(&ctx, char_id, sys_id, NPE_DUNGEON_SCENE_1_ID);
    assert_eq!(inst_id, inst_id2);
    assert!(obj_ids2.is_empty());
    assert!(npc_ids2.is_empty());

    // 2. Spawn or move starter ship in pocket
    spawn_or_move_ship_in_pocket(&ctx, char_id, sys_id, ship_id, 596);
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let has_ship_ball = sys_handle
        .test_with_ballpark_async(move |bp| bp.balls.contains_key(&ship_id))
        .await;
    assert!(has_ship_ball);

    // 3. Start tutorial so runner state exists, mark moved_into_pocket, then cleanup and restore UI
    on_start_tutorial(&ctx, &mut session, char_id, 1, Some(1));
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(mut r) = load_runner_state(snap, char_id) {
            r.moved_into_pocket = true;
            r.origin_station_id = Some(60_003_760);
            save_runner_state(snap, &r);
        }
        if let Some(c) = snap.characters.get_mut(&char_id) {
            c.station_id = None;
        }
    });
    session.station_id = None;

    let (stopped, stop_master) =
        cleanup_npe_pocket_and_restore_ui(&ctx, Some(&mut session), char_id);
    assert!(!stopped.is_empty());
    assert!(stop_master.is_some());
    assert_eq!(session.station_id, Some(60_003_760));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_air_npe_pocket_security_combat_timers_structure_dock_and_errors() {
    let (ctx, mut session, char_id, ship_id, sys_id) = make_fighter_ctx_and_session();

    // 1. is_starter_or_school_solar_system: with SDE schools vs empty SDE schools fallback
    assert!(is_starter_or_school_solar_system(&ctx, 30_000_142));
    let mut empty_schools_sde = (*ctx.sde).clone();
    empty_schools_sde.schools.clear();
    let ctx_empty_schools = ServerContext::with_sde_and_repository(
        std::sync::Arc::new(empty_schools_sde),
        std::sync::Arc::clone(&ctx.db),
    );
    assert!(is_starter_or_school_solar_system(&ctx_empty_schools, 30_000_141));
    assert!(is_starter_or_school_solar_system(&ctx_empty_schools, 30_005_305));
    assert!(!is_starter_or_school_solar_system(&ctx_empty_schools, 30_000_001));

    // 2. check_npe_snapshot_combat_timers: pvp, npc, weapon, criminal timers & crimewatch_aggressions
    let now = ctx.now_unix();
    ctx.db.with_snapshot(|snap| {
        assert!(check_npe_snapshot_combat_timers(snap, char_id, now).is_ok());
    });
    for field in ["pvp", "npc", "weapon", "criminal", "aggression_attacker", "aggression_victim"] {
        ctx.db.with_mut_snapshot(|snap| {
            let mut sp6 = crate::sp6_lifecycle::load_sp6_state_from_snap(snap);
            sp6.pvp_timers_until.clear();
            sp6.npc_timers_until.clear();
            sp6.weapon_timers_until.clear();
            sp6.criminal_timers_until.clear();
            snap.crimewatch_aggressions.clear();
            match field {
                "pvp" => {
                    sp6.pvp_timers_until.insert(char_id, now + 60);
                }
                "npc" => {
                    sp6.npc_timers_until.insert(char_id, now + 60);
                }
                "weapon" => {
                    sp6.weapon_timers_until.insert(char_id, now + 60);
                }
                "criminal" => {
                    sp6.criminal_timers_until.insert(char_id, now + 60);
                }
                "aggression_attacker" => {
                    snap.crimewatch_aggressions.insert(
                        (char_id, 90_000_002),
                        eve_db::PersistedAggressionRecord {
                            aggressor_char_id: char_id,
                            victim_char_id: 90_000_002,
                            system_id: sys_id,
                            started_unix: now,
                            expires_unix: now + 60,
                            is_legal: false,
                            is_pod: false,
                        },
                    );
                }
                _ => {
                    snap.crimewatch_aggressions.insert(
                        (90_000_002, char_id),
                        eve_db::PersistedAggressionRecord {
                            aggressor_char_id: 90_000_002,
                            victim_char_id: char_id,
                            system_id: sys_id,
                            started_unix: now,
                            expires_unix: now + 60,
                            is_legal: false,
                            is_pod: false,
                        },
                    );
                }
            }
            crate::sp6_lifecycle::save_sp6_state_to_snap(snap, &sp6);
        });
        ctx.db.with_snapshot(|snap| {
            assert_eq!(
                check_npe_snapshot_combat_timers(snap, char_id, now).unwrap_err().code,
                "NpeBlockedInCombat"
            );
        });
    }
    // Clear snapshot timers
    ctx.db.with_mut_snapshot(|snap| {
        let mut sp6 = crate::sp6_lifecycle::load_sp6_state_from_snap(snap);
        sp6.pvp_timers_until.clear();
        sp6.npc_timers_until.clear();
        sp6.weapon_timers_until.clear();
        sp6.criminal_timers_until.clear();
        snap.crimewatch_aggressions.clear();
        crate::sp6_lifecycle::save_sp6_state_to_snap(snap, &sp6);
    });

    // 3. check_npe_live_combat_or_scramble: live crimewatch weapon timer + warp scramble when in_space
    {
        let mut cw = ctx.crimewatch.write().unwrap();
        cw.trigger_weapon_timer(char_id, now);
    }
    assert_eq!(
        check_npe_live_combat_or_scramble(&ctx, char_id, sys_id, ship_id, true, now)
            .unwrap_err()
            .code,
        "NpeBlockedInCombat"
    );
    {
        let mut cw = ctx.crimewatch.write().unwrap();
        cw.states.remove(&char_id);
    }

    spawn_or_move_ship_in_pocket(&ctx, char_id, sys_id, ship_id, 596);
    {
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        sys_h
            .test_with_ballpark_mut_async(move |bp| {
                bp.set_warp_scramble_strength(ship_id, 2);
            })
            .await;
    }
    // Scrambled in space -> WarpScrambled; docked (in_space=false) -> Ok
    assert_eq!(
        check_npe_live_combat_or_scramble(&ctx, char_id, sys_id, ship_id, true, now)
            .unwrap_err()
            .code,
        "WarpScrambled"
    );
    assert!(check_npe_live_combat_or_scramble(&ctx, char_id, sys_id, ship_id, false, now).is_ok());
    {
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        sys_h
            .test_with_ballpark_mut_async(move |bp| {
                bp.set_warp_scramble_strength(ship_id, 0);
            })
            .await;
    }

    // 4. validate_npe_start_or_entry error paths
    assert_eq!(
        validate_npe_start_or_entry(&ctx, 99_999_999).unwrap_err().code,
        "CharacterNotFound"
    );
    // Non-starter system
    let non_starter_sys = ctx
        .sde
        .solar_systems
        .keys()
        .copied()
        .find(|&sid| !is_starter_or_school_solar_system(&ctx, sid))
        .unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().solar_system_id = non_starter_sys;
    });
    assert_eq!(
        validate_npe_start_or_entry(&ctx, char_id).unwrap_err().code,
        "NpeStarterSystemRequired"
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().solar_system_id = sys_id;
    });

    // 5. try_cleanup_npe_pocket_and_restore_ui with require_active_completion = true
    assert_eq!(
        try_cleanup_npe_pocket_and_restore_ui(&ctx, None, 99_999_999, true)
            .unwrap_err()
            .code,
        "CharacterNotFound"
    );
    // Before tutorial starts -> TutorialNotActive
    assert_eq!(
        try_cleanup_npe_pocket_and_restore_ui(&ctx, None, char_id, true)
            .unwrap_err()
            .code,
        "TutorialNotActive"
    );

    // 6. Dock restoration into an Upwell structure in snap.structures
    let struct_id = 1_040_000_000_555_i64;
    on_start_tutorial(&ctx, &mut session, char_id, AIR_NPE_STATE_ACTIVE, Some(1));
    spawn_or_get_npe_pocket(&ctx, char_id, sys_id, NPE_DUNGEON_SCENE_1_ID);
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            struct_id,
            eve_db::types::UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35_832,
                owner_corp_id: 98_000_001,
                solar_system_id: sys_id,
                name: "NPE Astrahus".into(),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
        if let Some(mut r) = load_runner_state(snap, char_id) {
            r.moved_into_pocket = true;
            r.origin_station_id = Some(struct_id);
            save_runner_state(snap, &r);
        }
        if let Some(c) = snap.characters.get_mut(&char_id) {
            c.station_id = None;
            c.structure_id = None;
        }
    });
    session.station_id = None;
    session.structure_id = None;

    let (stopped, _) = try_cleanup_npe_pocket_and_restore_ui(&ctx, Some(&mut session), char_id, true)
        .expect("active cleanup into Upwell structure");
    assert!(!stopped.is_empty());
    assert_eq!(session.structure_id, Some(struct_id));
    assert_eq!(session.station_id, None);
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.characters[&char_id].structure_id, Some(struct_id));
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn npe_pocket_helpers_wake_cold_system_with_login_in_space_reason() {
    let (ctx, _session, char_id, ship_id, sys_id) = make_fighter_ctx_and_session();
    assert!(ctx.systems.get_handle(sys_id).is_none());

    let (inst_id, obj_ids, npc_ids) =
        spawn_or_get_npe_pocket(&ctx, char_id, sys_id, NPE_DUNGEON_SCENE_1_ID);
    assert!(inst_id > 0);
    assert_eq!(obj_ids.len(), 2);
    assert_eq!(npc_ids.len(), 1);
    assert!(ctx.systems.get_handle(sys_id).is_some());
    assert_eq!(
        ctx.systems.last_wake_reason(sys_id),
        Some(crate::system_actor::SystemWakeReason::SessionArrival(
            crate::system_actor::SessionArrivalWakeReason::LoginInSpace,
        ))
    );

    spawn_or_move_ship_in_pocket(&ctx, char_id, sys_id, ship_id, 596);
    let sys_handle = ctx.systems.get_handle(sys_id).expect("sys_id live");
    let has_ship_ball = sys_handle
        .test_with_ballpark_async(move |bp| bp.balls.contains_key(&ship_id))
        .await;
    assert!(has_ship_ball);
}

#[test]
fn npe_pocket_helpers_return_cleanly_without_tokio_runtime() {
    let (ctx, _session, char_id, ship_id, sys_id) = make_fighter_ctx_and_session();
    assert!(ctx.systems.get_handle(sys_id).is_none());

    let (inst_id, obj_ids, npc_ids) =
        spawn_or_get_npe_pocket(&ctx, char_id, sys_id, NPE_DUNGEON_SCENE_1_ID);
    assert!(inst_id > 0);
    assert_eq!(obj_ids.len(), 2);
    assert_eq!(npc_ids.len(), 1);
    assert!(ctx.systems.get_handle(sys_id).is_none());

    spawn_or_move_ship_in_pocket(&ctx, char_id, sys_id, ship_id, 596);
    assert!(ctx.systems.get_handle(sys_id).is_none());
    with_dungeon_runtime_store(&ctx, |store| {
        let inst = &store.instances[&inst_id];
        assert!(!inst.rooms[0].spawned);
        assert!(!inst.rooms[0].objects[0].spawned);
        assert!(!inst.rooms[0].npc_groups[0].spawned);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn npe_pocket_fail_closed_and_recovery_when_wake_fails_under_runtime() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    struct FailPocketWakeProvider(u32, Arc<AtomicBool>, Arc<AtomicUsize>);
    impl crate::system_actor::SystemContentProvider for FailPocketWakeProvider {
        fn name(&self) -> &'static str {
            "test_fail_npe_pocket_wake"
        }
        fn seed(
            &self,
            sctx: &mut crate::system_actor::SystemContentSeedContext<'_>,
        ) -> Result<(), String> {
            if sctx.solar_system_id == self.0 {
                if self.1.load(Ordering::Relaxed) {
                    return Err("injected pocket wake failure".into());
                }
                self.2.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
        }
    }

    let (ctx, mut session, char_id, ship_id, sys_id) = make_fighter_ctx_and_session();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
            ch.station_id = Some(60_003_760);
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
        }
    });
    session.solar_system_id = Some(sys_id);
    session.station_id = Some(60_003_760);
    session.structure_id = None;
    let orig_ship_pos = ctx.db.with_snapshot(|snap| snap.item_positions.get(&ship_id).copied());
    let next_entity_before = ctx.db.with_snapshot(|snap| snap.next_entity_id);

    let should_fail = Arc::new(AtomicBool::new(true));
    let seed_calls = Arc::new(AtomicUsize::new(0));
    ctx.systems
        .register_content_provider(Arc::new(FailPocketWakeProvider(
            sys_id,
            Arc::clone(&should_fail),
            Arc::clone(&seed_calls),
        )))
        .expect("register provider");

    assert!(try_spawn_or_get_npe_pocket(&ctx, char_id, sys_id, NPE_DUNGEON_SCENE_1_ID).is_err());
    assert!(ctx.systems.get_handle(sys_id).is_none());
    assert!(with_dungeon_runtime_store(&ctx, |store| store.instances.is_empty()));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.next_entity_id, next_entity_before);
        let ops = crate::services::operations_manager::load_store(snap);
        assert!(ops
            .by_character
            .get(&char_id)
            .and_then(|r| r.active_site_id)
            .is_none());
    });

    on_start_tutorial(
        &ctx,
        &mut session,
        char_id,
        crate::services::air_npe_nodegraph_runner::AIR_NPE_STATE_ACTIVE,
        Some(1),
    );
    assert!(with_dungeon_runtime_store(&ctx, |store| store.instances.is_empty()));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.next_entity_id, next_entity_before);
        let runner = load_runner_state(snap, char_id).expect("runner created");
        assert!(runner.pocket_instance_id.is_none());
        assert!(!runner.moved_into_pocket);
        let ops = crate::services::operations_manager::load_store(snap);
        let rec = ops.by_character.get(&char_id).expect("ops record created");
        assert!(rec.active_dungeon_id.is_none());
        assert!(rec.active_site_id.is_none());
        assert!(rec.active_operation_system_id.is_none());
    });

    let err = crate::services::air_npe_nodegraph_runner::transition_character_into_npe_pocket(
        &ctx,
        Some(&mut session),
        char_id,
    )
    .expect_err("wake failure must abort NPE pocket transition");
    assert_eq!(err.code, "SystemUnavailable");
    assert!(ctx.systems.get_handle(sys_id).is_none());
    assert!(with_dungeon_runtime_store(&ctx, |store| store.instances.is_empty()));
    assert_eq!(session.station_id, Some(60_003_760));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.next_entity_id, next_entity_before);
        assert_eq!(snap.characters[&char_id].station_id, Some(60_003_760));
        assert_eq!(snap.item_positions.get(&ship_id).copied(), orig_ship_pos);
        let runner = load_runner_state(snap, char_id).expect("runner present");
        assert!(!runner.moved_into_pocket);
        assert!(runner.pocket_instance_id.is_none());
    });

    should_fail.store(false, Ordering::Relaxed);
    crate::services::air_npe_nodegraph_runner::transition_character_into_npe_pocket(
        &ctx,
        Some(&mut session),
        char_id,
    )
    .expect("retry succeeds once system wake succeeds");
    assert_eq!(session.station_id, None);
    let sys_handle = ctx
        .systems
        .get_handle(sys_id)
        .expect("system must be live after retry");
    let pocket_balls = with_dungeon_runtime_store(&ctx, |store| {
        assert_eq!(store.instances.len(), 1);
        let inst = store.instances.values().next().expect("pocket instance");
        assert!(inst.rooms[0].spawned);
        assert!(inst.rooms[0].objects[0].spawned);
        assert!(inst.rooms[0].npc_groups[0].spawned);
        (
            inst.entry_gate_ball_id.expect("gate ball id"),
            inst.rooms[0].objects[0].ball_id,
            inst.rooms[0].npc_groups[0].npc_ball_ids[0],
        )
    });
    let all_balls_live = sys_handle
        .test_with_ballpark_async(move |bp| {
            bp.balls.contains_key(&ship_id)
                && bp.balls.contains_key(&pocket_balls.0)
                && bp.balls.contains_key(&pocket_balls.1)
                && bp.balls.contains_key(&pocket_balls.2)
        })
        .await;
    assert!(all_balls_live);
    assert_eq!(seed_calls.load(Ordering::Relaxed), 1);
    ctx.db.with_snapshot(|snap| {
        let runner = load_runner_state(snap, char_id).expect("runner updated");
        assert!(runner.moved_into_pocket);
        assert!(runner.pocket_instance_id.is_some());
        let ops = crate::services::operations_manager::load_store(snap);
        let rec = ops.by_character.get(&char_id).expect("ops updated");
        assert_eq!(rec.active_site_id, runner.pocket_instance_id);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn npe_pocket_transition_toctou_rejection_leaks_zero_state_and_wakes_once() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    struct ToctouWakeProvider {
        target_sys: u32,
        char_id: i64,
        db: Arc<eve_db::WorldRepository>,
        mutate_toctou: Arc<AtomicBool>,
        seed_calls: Arc<AtomicUsize>,
    }
    impl crate::system_actor::SystemContentProvider for ToctouWakeProvider {
        fn name(&self) -> &'static str {
            "test_npe_pocket_toctou_wake"
        }
        fn seed(
            &self,
            sctx: &mut crate::system_actor::SystemContentSeedContext<'_>,
        ) -> Result<(), String> {
            if sctx.solar_system_id == self.target_sys {
                self.seed_calls.fetch_add(1, Ordering::Relaxed);
                if self.mutate_toctou.swap(false, Ordering::Relaxed) {
                    self.db.with_mut_snapshot(|snap| {
                        if let Some(ch) = snap.characters.get_mut(&self.char_id) {
                            ch.active_ship_id = 0;
                        }
                    });
                }
            }
            Ok(())
        }
    }

    let (ctx, mut session, char_id, ship_id, sys_id) = make_fighter_ctx_and_session();
    let now = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
            ch.station_id = Some(60_003_760);
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
        }
        snap.npe_progress.remove(&char_id);
        let mut store = crate::services::operations_manager::load_store(snap);
        let rec = store.by_character.entry(char_id).or_default();
        rec.tutorial_finished = Some(false);
        rec.tutorial_skipped = false;
        rec.tutorial_state = 1;
        rec.active_dungeon_id = None;
        rec.active_site_id = None;
        rec.active_operation_system_id = None;
        crate::services::operations_manager::save_store(snap, &store, now);
    });
    session.solar_system_id = Some(sys_id);
    session.station_id = Some(60_003_760);
    session.structure_id = None;
    let orig_ship_pos = ctx.db.with_snapshot(|snap| snap.item_positions.get(&ship_id).copied());
    let next_entity_before = ctx.db.with_snapshot(|snap| snap.next_entity_id);

    let mutate_toctou = Arc::new(AtomicBool::new(true));
    let seed_calls = Arc::new(AtomicUsize::new(0));
    ctx.systems
        .register_content_provider(Arc::new(ToctouWakeProvider {
            target_sys: sys_id,
            char_id,
            db: Arc::clone(&ctx.db),
            mutate_toctou: Arc::clone(&mutate_toctou),
            seed_calls: Arc::clone(&seed_calls),
        }))
        .expect("register TOCTOU provider");

    let err = crate::services::air_npe_nodegraph_runner::transition_character_into_npe_pocket(
        &ctx,
        Some(&mut session),
        char_id,
    )
    .expect_err("TOCTOU ship removal during wake must reject transition");
    assert_eq!(err.code, "NoActiveShip");
    assert_eq!(seed_calls.load(Ordering::Relaxed), 1);
    assert!(with_dungeon_runtime_store(&ctx, |store| store.instances.is_empty()));
    assert_eq!(session.station_id, Some(60_003_760));

    let sys_handle = ctx
        .systems
        .get_handle(sys_id)
        .expect("pre-wake spawned system actor");
    let no_leaked_pocket_balls = sys_handle
        .test_with_ballpark_async(move |bp| {
            !bp.balls.contains_key(&ship_id)
                && bp.balls.values().all(|b| {
                    b.type_id != NPE_WRECKAGE_BEACON_TYPE_ID
                        && b.type_id != NPE_HOSTILE_DRONE_TYPE_ID
                        && b.type_id != NPE_ACCEL_GATE_TYPE_ID
                })
        })
        .await;
    assert!(no_leaked_pocket_balls);

    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.next_entity_id, next_entity_before);
        assert_eq!(snap.characters[&char_id].station_id, Some(60_003_760));
        assert_eq!(snap.item_positions.get(&ship_id).copied(), orig_ship_pos);
        let ops = crate::services::operations_manager::load_store(snap);
        let rec = ops.by_character.get(&char_id).expect("ops record present");
        assert!(rec.active_dungeon_id.is_none());
        assert!(rec.active_site_id.is_none());
        assert!(rec.active_operation_system_id.is_none());
    });

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = ship_id;
        }
    });
    crate::services::air_npe_nodegraph_runner::transition_character_into_npe_pocket(
        &ctx,
        Some(&mut session),
        char_id,
    )
    .expect("retry succeeds cleanly after TOCTOU state restored");
    assert_eq!(seed_calls.load(Ordering::Relaxed), 1);
    assert_eq!(session.station_id, None);
    let pocket_balls = with_dungeon_runtime_store(&ctx, |store| {
        assert_eq!(store.instances.len(), 1);
        let inst = store.instances.values().next().expect("pocket instance");
        assert!(inst.rooms[0].spawned);
        (
            inst.entry_gate_ball_id.expect("gate ball id"),
            inst.rooms[0].objects[0].ball_id,
            inst.rooms[0].npc_groups[0].npc_ball_ids[0],
        )
    });
    let all_balls_live = sys_handle
        .test_with_ballpark_async(move |bp| {
            bp.balls.contains_key(&ship_id)
                && bp.balls.contains_key(&pocket_balls.0)
                && bp.balls.contains_key(&pocket_balls.1)
                && bp.balls.contains_key(&pocket_balls.2)
        })
        .await;
    assert!(all_balls_live);
}
