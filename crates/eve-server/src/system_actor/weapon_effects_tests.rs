//! Unit tests for `system_actor::weapon_effects` (`#1541` Track E1).

use super::*;
use crate::router::ServerContext;
use eve_db::sqlite_store::system_checkpoint::{load_system_checkpoints, KIND_WEAPON_EFFECTS};
use eve_destiny::{Ball, CombatState, DamageVector, MovementMode};
use glam::DVec3;
use std::sync::atomic::Ordering;

struct TempSqliteGuard(std::path::PathBuf);

impl Drop for TempSqliteGuard {
    fn drop(&mut self) {
        for ext in ["sqlite", "sqlite-wal", "sqlite-shm"] {
            let _ = std::fs::remove_file(self.0.with_extension(ext));
        }
    }
}

fn temp_sqlite_db(tag: &str) -> (std::path::PathBuf, TempSqliteGuard) {
    let tmp = std::env::temp_dir().join(format!(
        "evomu_weapon_effects_{tag}_{}.sqlite",
        std::process::id()
    ));
    for ext in ["sqlite", "sqlite-wal", "sqlite-shm"] {
        let _ = std::fs::remove_file(tmp.with_extension(ext));
    }
    (tmp.clone(), TempSqliteGuard(tmp))
}

fn make_spool(sys_id: u32, ship_id: i64, module_id: i64, target_id: i64) -> EntropicSpoolState {
    EntropicSpoolState {
        target_id,
        solar_system_id: sys_id,
        attacker_char_id: 100_001,
        attacker_ship_id: ship_id,
        module_id,
        module_type_id: 47_240,
        charge_item_id: None,
        base_damage: DamageVector::new(0.0, 200.0, 0.0, 0.0),
        cap_need: 25.0,
        duration_s: 3.0,
        cycles: 2,
        elapsed_in_cycle: 0.5,
        per_cycle_bonus: 0.1,
        max_bonus: 1.5,
        current_multiplier: 1.2,
    }
}

fn make_missile(sys_id: u32, mid: i64, ship_id: i64, target_id: i64) -> InFlightMissileState {
    InFlightMissileState {
        missile_ball_id: mid,
        solar_system_id: sys_id,
        attacker_char_id: 100_001,
        attacker_ship_id: ship_id,
        launcher_module_id: 700_001,
        launcher_type_id: 2_410,
        missile_type_id: 209,
        target_ball_id: target_id,
        max_velocity: 2_000.0,
        flight_time_s: 6.0,
        remaining_flight_s: 4.5,
        hp: 75.0,
        max_hp: 75.0,
        base_damage: DamageVector::new(0.0, 0.0, 150.0, 0.0),
        explosion_radius: 40.0,
        explosion_velocity: 170.0,
        drf: 0.604,
        is_fof: true,
        is_breacher_pod: false,
        breacher_dot_duration_s: 0.0,
        breacher_flat_cap: 0.0,
        breacher_pct_cap: 0.0,
        destroyed: false,
        expired: false,
        impacted: false,
        applied_damage: 0.0,
    }
}

fn make_breacher(sys_id: u32, target_id: i64, ship_id: i64) -> ActiveBreacherDot {
    ActiveBreacherDot {
        target_ball_id: target_id,
        solar_system_id: sys_id,
        source_char_id: 100_001,
        source_ship_id: ship_id,
        weapon_type_id: 85_084,
        charge_type_id: 85_088,
        flat_cap_dps: 120.0,
        pct_cap_fraction: 0.02,
        remaining_s: 25.0,
        tick_damage: 120.0,
    }
}

fn make_ship_ball(id: i64) -> Ball {
    Ball {
        id,
        type_id: 587,
        position: DVec3::new(1_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 1.0,
        mass: 1_000_000.0,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_system_isolation_and_sqlite_checkpoint_roundtrip() {
    let (tmp, _guard) = temp_sqlite_db("e1_roundtrip_1");
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let (sys_a, sys_b) = (30_000_142u32, 30_000_144u32);
    let (ship_a, mod_a, mid_a, tgt_a) = (900_001i64, 710_001i64, 810_001i64, 300_001i64);
    let (ship_b, mod_b, mid_b, tgt_b) = (900_002i64, 710_002i64, 810_002i64, 300_002i64);

    {
        let db1 = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite 1"));
        let reg1 = Arc::new(SystemRegistry::with_sde_and_db(Arc::clone(&sde), Arc::clone(&db1)));
        let ha = reg1.get_or_spawn(sys_a);
        let hb = reg1.get_or_spawn(sys_b);

        ha.upsert_entropic_spool_activation_sync(make_spool(sys_a, ship_a, mod_a, tgt_a), false)
            .unwrap();
        ha.upsert_in_flight_missile(make_missile(sys_a, mid_a, ship_a, tgt_a))
            .await
            .unwrap();
        ha.upsert_active_breacher_dot(make_breacher(sys_a, tgt_a, ship_a))
            .await
            .unwrap();

        hb.upsert_entropic_spool_activation_sync(make_spool(sys_b, ship_b, mod_b, tgt_b), false)
            .unwrap();
        hb.upsert_in_flight_missile(make_missile(sys_b, mid_b, ship_b, tgt_b))
            .await
            .unwrap();
        hb.upsert_active_breacher_dot(make_breacher(sys_b, tgt_b, ship_b))
            .await
            .unwrap();

        assert!(ha.entropic_spool(ship_b, mod_b).is_none());
        assert!(hb.in_flight_missile(mid_a).is_none());

        assert!(reg1.stop_system(sys_a).await);
        assert!(reg1.stop_system(sys_b).await);

        let rows_a = db1
            .with_sqlite_conn(|c| {
                load_system_checkpoints::<WeaponEffectCheckpointEntry>(c, sys_a, KIND_WEAPON_EFFECTS)
            })
            .expect("load sys_a checkpoints");
        let rows_b = db1
            .with_sqlite_conn(|c| {
                load_system_checkpoints::<WeaponEffectCheckpointEntry>(c, sys_b, KIND_WEAPON_EFFECTS)
            })
            .expect("load sys_b checkpoints");
        assert_eq!(rows_a.len(), 3);
        assert_eq!(rows_b.len(), 3);
    }

    let db2 = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite 2"));
    let reg2 = Arc::new(SystemRegistry::with_sde_and_db(sde, Arc::clone(&db2)));
    let ha2 = reg2.get_or_spawn(sys_a);
    let hb2 = reg2.get_or_spawn(sys_b);

    assert!(ha2.entropic_spool(ship_a, mod_a).is_some());
    assert!(ha2.in_flight_missile(mid_a).is_some());
    assert!(ha2.active_breacher_dot(tgt_a).is_some());
    assert!(ha2.entropic_spool(ship_b, mod_b).is_none());
    assert!(hb2.entropic_spool(ship_b, mod_b).is_some());
    assert!(hb2.in_flight_missile(mid_b).is_some());
    assert!(hb2.active_breacher_dot(tgt_b).is_some());

    // Clearing all state on `sys_a` must delete SQLite checkpoint rows cleanly.
    assert!(ha2.remove_entropic_spool_sync(ship_a, mod_a).unwrap());
    assert!(ha2.remove_in_flight_missile_sync(mid_a).unwrap());
    assert!(ha2.remove_active_breacher_dot(tgt_a).await.unwrap());
    ha2.flush_weapon_effects_checkpoint().await.unwrap();
    assert!(reg2.stop_system(sys_a).await);
    assert!(reg2.stop_system(sys_b).await);

    let cleared_a = db2
        .with_sqlite_conn(|c| {
            load_system_checkpoints::<WeaponEffectCheckpointEntry>(c, sys_a, KIND_WEAPON_EFFECTS)
        })
        .expect("load cleared sys_a");
    assert!(cleared_a.is_empty(), "empty weapon effects state must clear SQLite rows");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cold_system_stays_cold_on_read_and_step() {
    let (tmp, _guard) = temp_sqlite_db("e1_cold_3");
    let db = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite cold"));
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let ctx = ServerContext::with_sde_and_repository(sde, Arc::clone(&db));
    let cold_sys = 30_000_142u32;

    assert!(ctx.systems.active_entropic_spool(920_001, 730_001).is_none());
    assert!(ctx
        .systems
        .collect_and_clear_entropic_spools_for_ship_sync(920_001, Some(888_001))
        .is_empty());
    let _ = ctx.systems.remove_entropic_spool_sync(920_001, 730_001);
    ctx.advance_sim_ms(1_000).await;

    assert!(ctx.systems.get_handle(cold_sys).is_none());
    let rows = db
        .with_sqlite_conn(|c| {
            load_system_checkpoints::<WeaponEffectCheckpointEntry>(c, cold_sys, KIND_WEAPON_EFFECTS)
        })
        .expect("query cold sys");
    assert!(rows.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_unlock_fifo_ordering_and_shutdown_flush() {
    let (tmp, _guard) = temp_sqlite_db("e1_fifo_4");
    let db = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite fifo"));
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let reg = Arc::new(SystemRegistry::with_sde_and_db(sde, Arc::clone(&db)));
    let sys_id = 30_000_142u32;
    let ship_id = 930_001i64;
    let mod_id = 740_001i64;
    let target_id = 330_001i64;

    let handle = reg.get_or_spawn(sys_id);
    handle
        .upsert_entropic_spool_activation_sync(make_spool(sys_id, ship_id, mod_id, target_id), false)
        .unwrap();
    let (cyc, mult) = handle.advance_entropic_spool_cycle_sync(ship_id, mod_id).unwrap();
    assert_eq!(cyc, 1);
    assert!((mult - 1.1).abs() < 1e-9);

    let (cyc2, mult2) = handle.advance_entropic_spool_cycle_sync(ship_id, mod_id).unwrap();
    assert_eq!(cyc2, 2);
    assert!((mult2 - 1.2).abs() < 1e-9);

    // Enqueue a snapshot item write on post-unlock FIFO and flush before stopping actor.
    handle.flush_weapon_effects_checkpoint().await.unwrap();
    let rows_mid = db
        .with_sqlite_conn(|c| {
            load_system_checkpoints::<WeaponEffectCheckpointEntry>(c, sys_id, KIND_WEAPON_EFFECTS)
        })
        .expect("load fifo mid");
    assert_eq!(rows_mid.len(), 1);
    match &rows_mid[0].1 {
        WeaponEffectCheckpointEntry::Spool(s) => {
            assert_eq!(s.cycles, 2);
            assert!((s.current_multiplier - 1.2).abs() < 1e-9);
        }
        other => panic!("unexpected entry: {other:?}"),
    }

    // Mutate without manual flush and verify clean shutdown flushes the final state.
    let (cyc3, _) = handle.advance_entropic_spool_cycle_sync(ship_id, mod_id).unwrap();
    assert_eq!(cyc3, 3);
    assert!(reg.stop_system(sys_id).await);

    let rows_final = db
        .with_sqlite_conn(|c| {
            load_system_checkpoints::<WeaponEffectCheckpointEntry>(c, sys_id, KIND_WEAPON_EFFECTS)
        })
        .expect("load fifo final");
    assert_eq!(rows_final.len(), 1);
    match &rows_final[0].1 {
        WeaponEffectCheckpointEntry::Spool(s) => assert_eq!(s.cycles, 3),
        other => panic!("unexpected final entry: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_fast_skip_and_pre_hydration_tombstone_prevent_resurrection() {
    let (tmp, _guard) = temp_sqlite_db("e1_tombstone_5");
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let sys_id = 30_000_142u32;
    let (ship_id, mod_a, mod_b, mid_a, tgt_a) = (940_001i64, 750_001i64, 750_002i64, 850_001i64, 340_001i64);

    let db1 = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite 1"));
    {
        let reg1 = Arc::new(SystemRegistry::with_sde_and_db(Arc::clone(&sde), Arc::clone(&db1)));
        let h1 = reg1.get_or_spawn(sys_id);
        h1.upsert_entropic_spool_activation_sync(make_spool(sys_id, ship_id, mod_a, tgt_a), false)
            .unwrap();
        h1.upsert_entropic_spool_activation_sync(make_spool(sys_id, ship_id, mod_b, tgt_a), false)
            .unwrap();
        h1.upsert_in_flight_missile(make_missile(sys_id, mid_a, ship_id, tgt_a))
            .await
            .unwrap();
        h1.upsert_active_breacher_dot(make_breacher(sys_id, tgt_a, ship_id))
            .await
            .unwrap();
        assert!(reg1.stop_system(sys_id).await);
    }

    // Reopen under held DB writer lock so boot skips blocking SQLite load (`needs_sqlite_hydration == true`).
    let db2 = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite 2"));
    let reg2 = Arc::new(SystemRegistry::with_sde_and_db(Arc::clone(&sde), Arc::clone(&db2)));
    let (lrx, rtx, writer_holder) = {
        let db_c = Arc::clone(&db2);
        let (ltx, lrx) = tokio::sync::oneshot::channel::<()>();
        let (rtx, rrx) = tokio::sync::oneshot::channel::<()>();
        let holder = tokio::task::spawn_blocking(move || {
            db_c.with_mut_snapshot(|_| {
                let _ = ltx.send(());
                let _ = rrx.blocking_recv();
            });
        });
        (lrx, rtx, holder)
    };
    lrx.await.unwrap();
    let h2 = reg2.get_or_spawn(sys_id);
    assert!(h2.view().weapon_effects_needs_sqlite_hydration);
    assert!(!h2.is_hibernated());

    // Remove/clear one spool, missile, and breacher BEFORE hydration runs -> records tombstones.
    assert!(h2.remove_entropic_spool_sync(ship_id, mod_a).unwrap());
    let _ = h2
        .spawn_ball_with_combat(make_ship_ball(tgt_a), CombatState::default())
        .await
        .unwrap();
    let _ = h2
        .spawn_ball_with_combat(make_ship_ball(mid_a), CombatState::default())
        .await
        .unwrap();
    assert!(h2.remove_ball(mid_a).await.is_some());
    assert!(h2.remove_ball(tgt_a).await.is_some());
    assert!(h2.view().weapon_effects_needs_sqlite_hydration);
    let _ = rtx.send(());
    writer_holder.await.unwrap();

    // Hydrate now: `mod_b` restores cleanly, while `mod_a`, `mid_a`, and `tgt_a` must stay deleted.
    h2.ensure_weapon_effects_hydrated().await;
    assert!(!h2.view().weapon_effects_needs_sqlite_hydration);
    assert!(h2.entropic_spool(ship_id, mod_a).is_none());
    assert!(h2.entropic_spool(ship_id, mod_b).is_some());
    assert!(h2.in_flight_missile(mid_a).is_none());
    assert!(h2.active_breacher_dot(tgt_a).is_none());

    // Clearing remaining `mod_b` makes `has_active_weapon_effects == false` and allows hibernation + fast-skip.
    assert!(h2.remove_entropic_spool_sync(ship_id, mod_b).unwrap());
    h2.flush_weapon_effects_checkpoint().await.unwrap();
    assert!(!h2.view().has_active_weapon_effects);
    let _ = h2.step_manual(1.0).await.unwrap();
    assert!(h2.is_hibernated());
    assert!(reg2.stop_system(sys_id).await);
    let ctx2 = ServerContext::with_sde_and_repository(sde, Arc::clone(&db2));
    let h2_idle = ctx2.systems.get_or_spawn(sys_id);
    let coord2 = h2_idle.view().weapon_effects_coord.clone().unwrap();
    let seq_before_idle = coord2.seq.load(Ordering::Acquire);
    assert!(!h2_idle.view().has_active_weapon_effects);
    let _ = h2_idle.step_manual(1.0).await.unwrap();
    assert_eq!(coord2.seq.load(Ordering::Acquire), seq_before_idle);
    let _ = h2_idle
        .spawn_ball_with_combat(make_ship_ball(ship_id), CombatState::default())
        .await
        .unwrap();
    h2_idle
        .upsert_entropic_spool_activation_sync(make_spool(sys_id, ship_id, mod_a, tgt_a), false)
        .unwrap();
    h2_idle
        .upsert_entropic_spool_activation_sync(make_spool(sys_id, ship_id, mod_b, 999_999), false)
        .unwrap();
    let cleared = ctx2
        .systems
        .collect_and_clear_entropic_spools_for_ship_sync(ship_id, Some(tgt_a));
    assert_eq!(cleared, vec![mod_a]);
    assert!(h2_idle.entropic_spool(ship_id, mod_a).is_none());
    assert!(h2_idle.entropic_spool(ship_id, mod_b).is_some());
    assert!(h2_idle.remove_ball(ship_id).await.is_some());
    assert!(h2_idle.entropic_spool(ship_id, mod_b).is_none());
    assert!(ctx2.systems.stop_system(sys_id).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bf_e1_02_failed_flush_retries_blocks_hibernation_and_recovers_on_heal() {
    let (tmp, _guard) = temp_sqlite_db("bf_e1_02_retry");
    let db = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite bf_e1_02"));
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let reg = Arc::new(SystemRegistry::with_sde_and_db(sde, Arc::clone(&db)));
    let sys_id = 30_000_142u32;
    let (ship_id, mod_id, tgt_id) = (961_001i64, 761_001i64, 361_001i64);

    let ha = reg.get_or_spawn(sys_id);
    ha.upsert_entropic_spool_activation_sync(make_spool(sys_id, ship_id, mod_id, tgt_id), false)
        .unwrap();
    ha.flush_weapon_effects_checkpoint().await.unwrap();

    db.with_sqlite_conn(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER test_bf_e1_02_fail_del BEFORE DELETE ON system_checkpoint \
             WHEN OLD.kind = 'weapon_effects' \
             BEGIN SELECT RAISE(ABORT, 'injected sqlite delete failure'); END;",
        )
        .map_err(|e| e.to_string())
    })
    .unwrap();

    assert!(ha.remove_entropic_spool_sync(ship_id, mod_id).unwrap());
    assert!(ha.flush_weapon_effects_checkpoint().await.is_err());
    let coord = ha.view().weapon_effects_coord.clone().unwrap();
    assert!(coord.retry_needed.load(Ordering::Acquire));
    let _ = ha.step_manual(1.0).await.unwrap();
    assert!(!ha.is_hibernated(), "hibernation must stay blocked until checkpoint retry succeeds");

    db.with_sqlite_conn(|conn| {
        conn.execute_batch("DROP TRIGGER test_bf_e1_02_fail_del;")
            .map_err(|e| e.to_string())
    })
    .unwrap();
    ha.flush_weapon_effects_checkpoint().await.unwrap();
    assert!(!coord.retry_needed.load(Ordering::Acquire));
    let _ = ha.step_manual(1.0).await.unwrap();
    assert!(ha.is_hibernated(), "hibernation must unblock once SQLite retry commits");
    let rows = db
        .with_sqlite_conn(|c| load_system_checkpoints::<WeaponEffectCheckpointEntry>(c, sys_id, KIND_WEAPON_EFFECTS))
        .unwrap();
    assert!(rows.is_empty());
    assert!(reg.stop_system(sys_id).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bf_e1_03_actor_failure_and_invalid_system_return_bridge_rpc_error() {
    struct FailingWakeProvider;
    impl crate::system_actor::SystemContentProvider for FailingWakeProvider {
        fn name(&self) -> &'static str {
            "bf_e1_03_failing_wake_provider"
        }

        fn seed(
            &self,
            _ctx: &mut crate::system_actor::SystemContentSeedContext<'_>,
        ) -> Result<(), String> {
            Err("simulated wake failure".to_string())
        }
    }

    let (tmp, _guard) = temp_sqlite_db("bf_e1_03_rpc_err");
    let db = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite bf_e1_03"));
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let char_id = 100_001_i64;
    let ship_id = 962_001_i64;
    let target_id = 362_001_i64;
    let launcher_mod_id = 762_002_i64;
    let charge_item_id = 762_003_i64;
    let seed_combat_rig = |repo: &eve_db::WorldRepository, sys_id: u32, sess_id: u64| {
        repo.provision_gm_account("bf_e1_03_pilot", "pw", char_id, "BfE103Pilot");
        repo.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.solar_system_id = sys_id;
                ch.station_id = None;
                ch.structure_id = None;
                ch.active_ship_id = ship_id;
            }
            let sk = snap.skills.entry(char_id).or_default();
            let mut skill_queue: std::collections::VecDeque<u32> =
                [85_087_u32, 85_084, 85_088].into_iter().collect();
            let mut visited = std::collections::HashSet::new();
            while let Some(tid) = skill_queue.pop_front() {
                if !visited.insert(tid) {
                    continue;
                }
                if let Some(ty) = sde.types.get(&tid) {
                    for sa in [
                        eve_sde::attr_ids::REQUIRED_SKILL_1,
                        eve_sde::attr_ids::REQUIRED_SKILL_2,
                        eve_sde::attr_ids::REQUIRED_SKILL_3,
                        1285_u16,
                        1289,
                        1290,
                    ] {
                        if let Some(&sid_f) = ty.default_attributes.get(&sa) {
                            let sid = sid_f as u32;
                            if sid > 0 {
                                sk.insert(
                                    sid,
                                    eve_db::TrainedSkillRecord {
                                        type_id: sid,
                                        level: 5,
                                        skill_points: 256_000.0,
                                    },
                                );
                                skill_queue.push_back(sid);
                            }
                        }
                    }
                }
            }
            for (iid, tid, loc, flag, qty) in [
                (ship_id, 85_087_u32, i64::from(sys_id), eve_db::InventoryFlag::None, 1),
                (launcher_mod_id, 85_084_u32, ship_id, eve_db::InventoryFlag::HiSlot1, 1),
                (charge_item_id, 85_088_u32, ship_id, eve_db::InventoryFlag::HiSlot1, 10),
            ] {
                snap.items.insert(
                    iid,
                    eve_db::InventoryItemRecord {
                        item_id: iid,
                        type_id: tid,
                        owner_id: char_id,
                        location_id: loc,
                        flag,
                        quantity: qty,
                        singleton: qty == 1 && tid != 85_088,
                        version: 1,
                        ..Default::default()
                    },
                );
            }
            snap.module_online_states.insert(launcher_mod_id, true);
        });
        let uid = repo.with_snapshot(|s| s.characters[&char_id].user_id);
        let _ = repo.release_online_lock(uid, 0);
        repo.acquire_online_lock(uid, sess_id, Some(char_id), false, repo.clock().now_unix_secs())
            .expect("acquire online lock for combat rig session");
        let mut sess = eve_machonet::SessionState::new(sess_id);
        sess.user_id = Some(uid);
        sess.character_id = Some(char_id);
        sess.solar_system_id = Some(sys_id);
        sess.ship_id = Some(ship_id);
        sess.role = eve_machonet::service_roles::ROLE_PLAYER;
        sess
    };

    let ctx_fail = Arc::new(ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db)));
    ctx_fail
        .systems
        .register_content_provider(Arc::new(FailingWakeProvider))
        .unwrap();
    let mut sess_fail = seed_combat_rig(&db, 30_000_144, 96_201);
    assert!(
        ctx_fail.systems.try_wake_for_weapon_effects_seed(30_000_144).is_err(),
        "failed system wake must return Err without panicking"
    );
    let wake_dogma_err = ctx_fail
        .dispatch_rpc(
            &mut sess_fail,
            "dogmaIM",
            None,
            "Activate",
            &[
                eve_proto::PyRep::Integer(launcher_mod_id),
                eve_proto::PyRep::String("useMissiles".into()),
                eve_proto::PyRep::Integer(target_id),
            ],
            &HashMap::new(),
            None,
        )
        .await;
    assert!(wake_dogma_err.is_err(), "dogmaIM.Activate on unwoken system must return Err(BridgeRpcError)");

    let (tmp_live, _guard_live) = temp_sqlite_db("bf_e1_03_live_rpc_err");
    let db_live = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp_live).expect("open_sqlite bf_e1_03 live"));
    let ctx = Arc::new(ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db_live)));
    let sys_id = 30_000_142u32;
    let mut sess_dead = seed_combat_rig(&db_live, sys_id, 96_202);
    let dead_handle = ctx.systems.get_or_spawn(sys_id);
    let (shut_tx, shut_rx) = tokio::sync::oneshot::channel();
    dead_handle
        .cmd_sender()
        .send(SystemCommand::ShutdownActor { reply: shut_tx })
        .await
        .unwrap();
    let _ = shut_rx.await;

    let dead_spool_res = dead_handle
        .upsert_entropic_spool_activation_sync(make_spool(sys_id, ship_id, 762_001, target_id), false);
    assert!(
        dead_spool_res.is_err(),
        "entropic activation must propagate Err instead of synthetic Ok((0, 1.0)) on dead actor"
    );
    let dead_missile_spawn = dead_handle
        .spawn_ball_with_combat(make_ship_ball(862_001), CombatState::default())
        .await;
    assert!(
        dead_missile_spawn.is_err(),
        "missile spawn on dead actor must return Err cleanly without panicking"
    );
    let dead_missile_upsert = dead_handle
        .upsert_in_flight_missile(make_missile(sys_id, 862_001, ship_id, target_id))
        .await;
    assert!(
        dead_missile_upsert.is_err(),
        "missile launch must return Err cleanly on dead actor without panicking"
    );
    let dead_rpc_res = ctx
        .dispatch_rpc(
            &mut sess_dead,
            "dogmaIM",
            None,
            "Activate",
            &[
                eve_proto::PyRep::Integer(launcher_mod_id),
                eve_proto::PyRep::String("useMissiles".into()),
                eve_proto::PyRep::Integer(target_id),
            ],
            &HashMap::new(),
            None,
        )
        .await;
    assert!(dead_rpc_res.is_err(), "dogmaIM.Activate on dead actor must return Err(BridgeRpcError)");

    let live_sys = 30_000_144u32;
    let mut sess_live = seed_combat_rig(&db_live, live_sys, 96_203);
    let live_handle = ctx.systems.get_or_spawn(live_sys);
    let mut ship_ball = make_ship_ball(ship_id);
    ship_ball.type_id = 85_087;
    ship_ball.position = DVec3::ZERO;
    live_handle
        .spawn_ball_with_combat(
            ship_ball,
            CombatState {
                capacitor: 1_000.0,
                max_capacitor: 1_000.0,
                ..CombatState::default()
            },
        )
        .await
        .unwrap();
    let mut target_ball = make_ship_ball(target_id);
    target_ball.position = DVec3::new(1_000.0, 0.0, 0.0);
    live_handle
        .spawn_ball_with_combat(target_ball, CombatState::default())
        .await
        .unwrap();
    live_handle
        .add_target_lock(
            ship_id,
            eve_destiny::TargetLock {
                target_id,
                lock_time_ms: 0.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: Some(100_000.0),
            },
        )
        .await
        .unwrap();
    ctx.invalidate_ship_fitting(ship_id);
    // Barrier: drain the non-blocking ApplyFitProjection queued above before arming fault injection.
    let _ = live_handle
        .get_ball_snapshot(ship_id)
        .await
        .expect("actor barrier after invalidate_ship_fitting");
    let balls_before = live_handle.view().balls.len();
    let next_id_before = ctx.db.with_snapshot(|s| s.next_entity_id);
    let panics_before = live_handle.command_panics.load(Ordering::SeqCst);
    live_handle
        .panic_on_command_countdown_for_test
        .store(15, Ordering::SeqCst);
    let upsert_fail_res = ctx
        .dispatch_rpc(
            &mut sess_live,
            "dogmaIM",
            None,
            "Activate",
            &[
                eve_proto::PyRep::Integer(launcher_mod_id),
                eve_proto::PyRep::String("useMissiles".into()),
                eve_proto::PyRep::Integer(target_id),
            ],
            &HashMap::new(),
            None,
        )
        .await;
    let upsert_fail_err = upsert_fail_res
        .expect_err("missile launch must fail when upsert_in_flight_missile fails");
    assert!(
        upsert_fail_err.message.contains("UpsertInFlightMissile"),
        "injected actor panic must hit UpsertInFlightMissile after spawn_ball_with_combat, got: {upsert_fail_err:?}"
    );
    assert_eq!(
        live_handle.command_panics.load(Ordering::SeqCst),
        panics_before + 1,
        "panic must hit actor command countdown"
    );
    assert!(
        ctx.db.with_snapshot(|s| s.next_entity_id) > next_id_before,
        "countdown must reach upsert_in_flight_missile after spawning missile ball"
    );
    assert_eq!(
        live_handle.view().balls.len(),
        balls_before,
        "failed upsert_in_flight_missile must roll back spawned missile ball"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bf_e1_04_pre_hydration_targeted_unlock_and_absent_ball_registry_queries() {
    let (tmp, _guard) = temp_sqlite_db("bf_e1_04_pre_hyd_absent");
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let sys_id = 30_000_142u32;
    let (ship_id, mod_a, mod_b, mid_a, tgt_a, tgt_b) =
        (963_001i64, 763_001i64, 763_002i64, 863_001i64, 363_001i64, 363_002i64);

    let db1 = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite 1"));
    {
        let reg1 = Arc::new(SystemRegistry::with_sde_and_db(Arc::clone(&sde), Arc::clone(&db1)));
        let h1 = reg1.get_or_spawn(sys_id);
        h1.upsert_entropic_spool_activation_sync(make_spool(sys_id, ship_id, mod_a, tgt_a), false)
            .unwrap();
        h1.upsert_entropic_spool_activation_sync(make_spool(sys_id, ship_id, mod_b, tgt_b), false)
            .unwrap();
        h1.upsert_in_flight_missile(make_missile(sys_id, mid_a, ship_id, tgt_a))
            .await
            .unwrap();
        h1.upsert_active_breacher_dot(make_breacher(sys_id, tgt_a, ship_id))
            .await
            .unwrap();
        assert!(reg1.stop_system(sys_id).await);
    }

    // Boot while writer held -> `needs_sqlite_hydration == true` and zero dynamic balls spawned.
    let db2 = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite 2"));
    let reg2 = Arc::new(SystemRegistry::with_sde_and_db(Arc::clone(&sde), Arc::clone(&db2)));
    let (lrx, rtx, holder) = {
        let db_c = Arc::clone(&db2);
        let (ltx, lrx) = tokio::sync::oneshot::channel::<()>();
        let (rtx, rrx) = tokio::sync::oneshot::channel::<()>();
        let holder = tokio::task::spawn_blocking(move || {
            db_c.with_mut_snapshot(|_| {
                let _ = ltx.send(());
                let _ = rrx.blocking_recv();
            });
        });
        (lrx, rtx, holder)
    };
    lrx.await.unwrap();
    let h2 = reg2.get_or_spawn(sys_id);
    assert!(h2.view().weapon_effects_needs_sqlite_hydration);
    assert!(!h2.view().balls.contains_key(&ship_id));
    // Pre-hydration targeted unlock of `Some(tgt_a)` must tombstone `mod_a` non-blockingly while keeping `mod_b`.
    let h2_c = h2.clone();
    tokio::task::spawn_blocking(move || {
        let _ = h2_c.collect_and_clear_entropic_spools_for_ship_sync(ship_id, Some(tgt_a));
    })
    .await
    .unwrap();
    assert!(h2.view().weapon_effects_needs_sqlite_hydration);
    let _ = rtx.send(());
    holder.await.unwrap();

    h2.ensure_weapon_effects_hydrated().await;
    assert!(h2.entropic_spool(ship_id, mod_a).is_none());
    assert!(h2.entropic_spool(ship_id, mod_b).is_some());
    assert!(reg2.stop_system(sys_id).await);

    // Reopen with deferred hydration + ship/missile/breacher absent from `view.balls` and test SystemRegistry APIs.
    let db3 = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite 3"));
    let reg3 = Arc::new(SystemRegistry::with_sde_and_db(sde, db3));
    let (lrx3, rtx3, holder3) = {
        let h_db = reg3.db.as_ref().unwrap().clone();
        let (ltx, lrx) = tokio::sync::oneshot::channel::<()>();
        let (rtx, rrx) = tokio::sync::oneshot::channel::<()>();
        let holder = tokio::task::spawn_blocking(move || {
            h_db.with_mut_snapshot(|_| {
                let _ = ltx.send(());
                let _ = rrx.blocking_recv();
            });
        });
        (lrx, rtx, holder)
    };
    lrx3.await.unwrap();
    let h3 = reg3.get_or_spawn(sys_id);
    assert!(h3.view().weapon_effects_needs_sqlite_hydration);
    let _ = rtx3.send(());
    holder3.await.unwrap();

    let reg3_c = Arc::clone(&reg3);
    tokio::task::spawn_blocking(move || {
        assert!(reg3_c.active_entropic_spool(ship_id, mod_b).is_some());
        assert!(reg3_c.active_in_flight_missile(mid_a).is_some());
        assert!(reg3_c.active_breacher_dot(tgt_a).is_some());
        assert_eq!(reg3_c.active_breacher_dot_count(), 1);
        assert_eq!(reg3_c.active_entropic_spools_matching(|&(s, _), _| s == ship_id).len(), 1);
        assert_eq!(reg3_c.advance_entropic_spool_cycle_sync(ship_id, mod_b).0, 1);
    })
    .await
    .unwrap();
    assert!(reg3.stop_system(sys_id).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e1_01_clean_deferred_hydration_actor_self_hydrates_and_evicts() {
    let (tmp, _guard) = temp_sqlite_db("e1_01_clean_self_hydrate");
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let sys_id = 30_000_142u32;
    let (ship_id, mod_id, tgt_id) = (964_001i64, 764_001i64, 364_001i64);

    // Part A: Persisted spool restores into direct SystemHandle getters via actor self-hydration.
    let db1 = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite e1_01_a"));
    {
        let reg1 = Arc::new(SystemRegistry::with_sde_and_db(Arc::clone(&sde), Arc::clone(&db1)));
        let h1 = reg1.get_or_spawn(sys_id);
        h1.upsert_entropic_spool_activation_sync(make_spool(sys_id, ship_id, mod_id, tgt_id), false)
            .unwrap();
        assert!(reg1.stop_system(sys_id).await);
    }

    let db2 = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite e1_01_b"));
    let reg2 = Arc::new(SystemRegistry::with_sde_and_db(Arc::clone(&sde), Arc::clone(&db2)));
    let (lrx2, rtx2, holder2) = {
        let db_c = Arc::clone(&db2);
        let (ltx, lrx) = tokio::sync::oneshot::channel::<()>();
        let (rtx, rrx) = tokio::sync::oneshot::channel::<()>();
        let holder = tokio::task::spawn_blocking(move || {
            db_c.with_mut_snapshot(|_| {
                let _ = ltx.send(());
                let _ = rrx.blocking_recv();
            });
        });
        (lrx, rtx, holder)
    };
    lrx2.await.unwrap();
    let h2 = reg2.get_or_spawn(sys_id);
    assert!(h2.view().weapon_effects_needs_sqlite_hydration);
    assert!(!h2.is_hibernated());
    let _ = rtx2.send(());
    holder2.await.unwrap();

    // Unrelated normal command with zero weapon mutations triggers actor self-hydration.
    let _ = h2.get_ball_snapshot(999_999).await;
    assert!(!h2.view().weapon_effects_needs_sqlite_hydration);
    assert!(h2.entropic_spool(ship_id, mod_id).is_some());
    assert_eq!(h2.weapon_effects().entropic_spools.len(), 1);
    assert!(h2.remove_entropic_spool_sync(ship_id, mod_id).unwrap());
    h2.flush_weapon_effects_checkpoint().await.unwrap();
    assert!(reg2.stop_system(sys_id).await);

    // Part B: Empty clean deferred-hydration actor self-hydrates, hibernates, and evicts cleanly.
    let db3 = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite e1_01_c"));
    let reg3 = Arc::new(SystemRegistry::with_sde_and_db(sde, Arc::clone(&db3)));
    let (lrx3, rtx3, holder3) = {
        let db_c = Arc::clone(&db3);
        let (ltx, lrx) = tokio::sync::oneshot::channel::<()>();
        let (rtx, rrx) = tokio::sync::oneshot::channel::<()>();
        let holder = tokio::task::spawn_blocking(move || {
            db_c.with_mut_snapshot(|_| {
                let _ = ltx.send(());
                let _ = rrx.blocking_recv();
            });
        });
        (lrx, rtx, holder)
    };
    lrx3.await.unwrap();
    let h3 = reg3.get_or_spawn(sys_id);
    assert!(h3.view().weapon_effects_needs_sqlite_hydration);
    assert!(!h3.is_hibernated());
    let _ = rtx3.send(());
    holder3.await.unwrap();

    let _ = h3.get_ball_snapshot(999_999).await;
    assert!(!h3.view().weapon_effects_needs_sqlite_hydration);
    if h3.view().active_drones_needs_sqlite_hydration {
        let _ = h3.get_ball_snapshot(999_999).await;
    }
    assert!(h3.is_hibernated());
    drop(h3);
    assert_eq!(reg3.evict_idle_systems(0).await, vec![sys_id]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e1_p1_01_orphaned_breacher_dot_cleans_up_and_allows_hibernation() {
    let (tmp, _guard) = temp_sqlite_db("e1_p1_01_orphan_breacher");
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let sys_id = 30_000_142u32;
    let (ship_id, tgt_id) = (965_001i64, 365_001i64);

    let db1 = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite p1_01_1"));
    {
        let reg1 = Arc::new(SystemRegistry::with_sde_and_db(Arc::clone(&sde), Arc::clone(&db1)));
        let h1 = reg1.get_or_spawn(sys_id);
        h1.upsert_active_breacher_dot(make_breacher(sys_id, tgt_id, ship_id))
            .await
            .unwrap();
        assert!(reg1.stop_system(sys_id).await);
    }

    let db2 = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite p1_01_2"));
    let ctx2 = ServerContext::with_sde_and_repository(sde, Arc::clone(&db2));
    let h2 = ctx2.systems.get_or_spawn(sys_id);
    assert!(h2.active_breacher_dot(tgt_id).is_some());
    assert!(h2.view().has_active_weapon_effects);
    assert!(!h2.is_hibernated());

    // Target ball is absent after restart -> step cleans up the orphan DoT.
    let _ = h2.step_manual(1.0).await.unwrap();
    assert!(h2.active_breacher_dot(tgt_id).is_none());
    h2.flush_weapon_effects_checkpoint().await.unwrap();
    let _ = h2.step_manual(1.0).await.unwrap();
    assert!(!h2.view().has_active_weapon_effects);
    assert!(h2.is_hibernated());

    let coord = h2.view().weapon_effects_coord.clone().unwrap();
    let seq_idle = coord.seq.load(Ordering::Acquire);
    let _ = h2.step_manual(1.0).await.unwrap();
    assert_eq!(coord.seq.load(Ordering::Acquire), seq_idle);
    let rows = db2
        .with_sqlite_conn(|c| load_system_checkpoints::<WeaponEffectCheckpointEntry>(c, sys_id, KIND_WEAPON_EFFECTS))
        .unwrap();
    assert!(rows.is_empty());
    assert!(ctx2.systems.stop_system(sys_id).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e1_p1_03_try_remove_ball_for_db_flushes_weapon_effects_and_hibernates() {
    let (tmp, _guard) = temp_sqlite_db("e1_p1_03_db_remove_flush");
    let db = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite p1_03"));
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let reg = Arc::new(SystemRegistry::with_sde_and_db(sde, Arc::clone(&db)));
    let sys_id = 30_000_142u32;
    let (ship_id, mod_id, tgt_id) = (967_001i64, 767_001i64, 367_001i64);

    let h = reg.get_or_spawn(sys_id);
    let _ = h
        .spawn_ball_with_combat(make_ship_ball(ship_id), CombatState::default())
        .await
        .unwrap();
    h.upsert_entropic_spool_activation_sync(make_spool(sys_id, ship_id, mod_id, tgt_id), false)
        .unwrap();
    h.flush_weapon_effects_checkpoint().await.unwrap();
    assert!(!h.is_hibernated());

    // Remove via `try_remove_ball_for_db` without any manual handle flush.
    crate::system_actor::try_remove_ball_for_db(&db, sys_id, ship_id);
    assert!(h.entropic_spool(ship_id, mod_id).is_none());

    for _ in 0..100 {
        let pending = h
            .view()
            .weapon_effects_coord
            .as_ref()
            .is_some_and(|c| c.has_pending_work());
        if !pending && h.is_hibernated() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(h.is_hibernated(), "try_remove_ball_for_db must flush weapon_effects and unblock hibernation");
    let rows = db
        .with_sqlite_conn(|c| load_system_checkpoints::<WeaponEffectCheckpointEntry>(c, sys_id, KIND_WEAPON_EFFECTS))
        .unwrap();
    assert!(rows.is_empty(), "cleared spool checkpoint must be deleted from SQLite");
    assert!(reg.stop_system(sys_id).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e1_p1_03_try_remove_ball_for_db_sqlite_busy_falls_back_to_post_unlock_and_hibernates() {
    let (tmp, _guard) = temp_sqlite_db("e1_p1_03_sqlite_busy_fallback");
    let db = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite p1_03_busy"));
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let reg = Arc::new(SystemRegistry::with_sde_and_db(sde, Arc::clone(&db)));
    let sys_id = 30_000_142u32;
    let (ship_id, mod_id, tgt_id) = (967_101i64, 767_101i64, 367_101i64);

    let h = reg.get_or_spawn(sys_id);
    let _ = h
        .spawn_ball_with_combat(make_ship_ball(ship_id), CombatState::default())
        .await
        .unwrap();
    h.upsert_entropic_spool_activation_sync(make_spool(sys_id, ship_id, mod_id, tgt_id), false)
        .unwrap();
    h.flush_weapon_effects_checkpoint().await.unwrap();
    assert!(!h.is_hibernated());

    // Hold the SQLite writer connection across `try_remove_ball_for_db` so the nonblocking
    // fast-path in `flush_actor_weapon_effects` returns `false` ("sqlite writer busy").
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (rel_tx, rel_rx) = std::sync::mpsc::channel();
    let db_hold = Arc::clone(&db);
    let writer_holder = std::thread::spawn(move || {
        db_hold.with_sqlite_conn(|_conn| {
            held_tx.send(()).unwrap();
            let _ = rel_rx.recv();
        });
    });
    held_rx.recv().unwrap();

    let db_rm = Arc::clone(&db);
    let rm_thread = std::thread::spawn(move || {
        crate::system_actor::try_remove_ball_for_db(&db_rm, sys_id, ship_id);
    });

    for _ in 0..200 {
        let busy_hit = h.entropic_spool(ship_id, mod_id).is_none()
            && h.post_unlock_in_flight.load(Ordering::Acquire) > 0
            && h.view()
                .weapon_effects_coord
                .as_ref()
                .is_some_and(|c| c.has_pending_work());
        if busy_hit {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(h.entropic_spool(ship_id, mod_id).is_none());
    assert!(h.post_unlock_in_flight.load(Ordering::Acquire) > 0);
    assert!(
        h.view()
            .weapon_effects_coord
            .as_ref()
            .is_some_and(|c| c.has_pending_work()),
        "held SQLite writer must keep weapon_effects pending until post_unlock completes"
    );
    assert!(!h.is_hibernated(), "must stay awake while weapon_effects flush is pending");

    rel_tx.send(()).unwrap();
    writer_holder.join().unwrap();
    rm_thread.join().unwrap();

    // Send NO second command: the `post_unlock_tx` fallback must persist and invoke
    // `ClearWeaponEffectsDirty` via `worker_cb_tx`, clearing dirty state and hibernating.
    for _ in 0..100 {
        let pending = h
            .view()
            .weapon_effects_coord
            .as_ref()
            .is_some_and(|c| c.has_pending_work());
        if !pending && h.is_hibernated() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        h.is_hibernated(),
        "post_unlock_tx fallback under SQLite writer contention must flush weapon_effects and hibernate without a second command"
    );
    assert!(
        !h.view()
            .weapon_effects_coord
            .as_ref()
            .is_some_and(|c| c.has_pending_work())
    );
    let rows = db
        .with_sqlite_conn(|c| load_system_checkpoints::<WeaponEffectCheckpointEntry>(c, sys_id, KIND_WEAPON_EFFECTS))
        .unwrap();
    assert!(rows.is_empty(), "cleared spool checkpoint must be deleted from SQLite");
    assert!(reg.stop_system(sys_id).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bf03_weapon_effects_contended_sqlite_persist_lock_does_not_stall_actor_commands() {
    let (tmp, _guard) = temp_sqlite_db("bf03_sqlite_persist_lock_no_stall");
    let db = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite bf03"));
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let reg = Arc::new(SystemRegistry::with_sde_and_db(sde, Arc::clone(&db)));
    let sys_id = 30_000_142u32;
    let (ship_id, mod_id, tgt_id) = (967_201i64, 767_201i64, 367_201i64);

    let h = reg.get_or_spawn(sys_id);
    let _ = h
        .spawn_ball_with_combat(make_ship_ball(ship_id), CombatState::default())
        .await
        .unwrap();
    h.upsert_entropic_spool_activation_sync(make_spool(sys_id, ship_id, mod_id, tgt_id), false)
        .unwrap();
    h.flush_weapon_effects_checkpoint().await.unwrap();
    assert!(!h.is_hibernated());

    let coord = h.view().weapon_effects_coord.clone().expect("weapon_effects_coord");

    // Hold SQLite writer so `try_remove_ball_for_db` enters the post_unlock fallback.
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (rel_tx, rel_rx) = std::sync::mpsc::channel();
    let db_hold = Arc::clone(&db);
    let writer_holder = std::thread::spawn(move || {
        db_hold.with_sqlite_conn(|_conn| {
            held_tx.send(()).unwrap();
            let _ = rel_rx.recv();
        });
    });
    held_rx.recv().unwrap();

    // Hold `coord.sqlite_persist_lock` on a separate OS thread to simulate `post_unlock_worker`
    // blocked inside `persist_and_prune_checkpoint_op` -> `db.with_sqlite_conn`, and force
    // `retry_needed = true` so subsequent actor commands enter `persist_checkpoint_op_to_sqlite_inner(..., true)`.
    let (pg_held_tx, pg_held_rx) = std::sync::mpsc::channel();
    let (pg_rel_tx, pg_rel_rx) = std::sync::mpsc::channel();
    let coord_hold = Arc::clone(&coord);
    let persist_holder = std::thread::spawn(move || {
        let _guard = coord_hold
            .sqlite_persist_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pg_held_tx.send(()).unwrap();
        let _ = pg_rel_rx.recv();
    });
    pg_held_rx.recv().unwrap();

    let db_rm = Arc::clone(&db);
    let rm_thread = std::thread::spawn(move || {
        crate::system_actor::try_remove_ball_for_db(&db_rm, sys_id, ship_id);
    });
    for _ in 0..200 {
        if h.entropic_spool(ship_id, mod_id).is_none() && coord.has_pending_work() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(h.entropic_spool(ship_id, mod_id).is_none());

    // Simulate a command batch seeing `retry_needed = true` while `sqlite_persist_lock` is held.
    coord.retry_needed.store(true, Ordering::Release);
    let second_cmd = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        h.set_ball_max_velocity(999_999, 1.0),
    )
    .await
    .expect("second actor command must not stall on contended sqlite_persist_lock");
    assert_eq!(second_cmd, Ok(false));

    let probe_op = super::WeaponEffectsCheckpointOp {
        solar_system_id: sys_id,
        seq: 1,
        rows: Vec::new(),
        flush_coord: Some(Arc::clone(&coord)),
    };
    let probe_start = std::time::Instant::now();
    assert!(
        !super::persist_checkpoint_op_to_sqlite_inner(&db, &probe_op, true),
        "nonblocking checkpoint persistence must fail fast under contended sqlite_persist_lock"
    );
    assert!(probe_start.elapsed() < std::time::Duration::from_millis(500));

    pg_rel_tx.send(()).unwrap();
    persist_holder.join().unwrap();
    rel_tx.send(()).unwrap();
    writer_holder.join().unwrap();
    rm_thread.join().unwrap();

    for _ in 0..100 {
        if !coord.has_pending_work() && h.is_hibernated() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(h.is_hibernated(), "system must hibernate once SQLite writer + persist lock release");
    assert!(!coord.has_pending_work());
    let rows = db
        .with_sqlite_conn(|c| load_system_checkpoints::<WeaponEffectCheckpointEntry>(c, sys_id, KIND_WEAPON_EFFECTS))
        .unwrap();
    assert!(rows.is_empty());
    assert!(reg.stop_system(sys_id).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e1_r1_02_actor_apply_damage_destruction_clears_weapon_effects_and_hibernates() {
    let (tmp, _guard) = temp_sqlite_db("e1_r1_02_damage_clear");
    let db = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite e1_r1_02"));
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let reg = Arc::new(SystemRegistry::with_sde_and_db(sde, Arc::clone(&db)));
    let sys_id = 30_000_142u32;
    let (ship_a, ship_b, mod_id) = (969_001i64, 969_002i64, 769_001i64);

    let fragile = CombatState {
        shield_hp: 0.0,
        max_shield_hp: 0.0,
        armor_hp: 0.0,
        max_armor_hp: 0.0,
        structure_hp: 10.0,
        max_structure_hp: 10.0,
        ..CombatState::default()
    };
    let h = reg.get_or_spawn(sys_id);
    let _ = h.spawn_ball_with_combat(make_ship_ball(ship_a), fragile.clone()).await.unwrap();
    let _ = h.spawn_ball_with_combat(make_ship_ball(ship_b), fragile).await.unwrap();
    h.upsert_entropic_spool_activation_sync(make_spool(sys_id, ship_a, mod_id, ship_b), false).unwrap();
    h.upsert_active_breacher_dot(make_breacher(sys_id, ship_b, ship_a)).await.unwrap();
    h.flush_weapon_effects_checkpoint().await.unwrap();
    assert!(h.view().has_active_weapon_effects);
    assert!(!h.is_hibernated());

    let (_, destroyed_b, _) = h
        .apply_damage(ship_b, DamageVector::new(500.0, 0.0, 0.0, 0.0))
        .await
        .unwrap()
        .expect("ship_b damage outcome");
    assert!(destroyed_b);
    assert!(h.active_breacher_dot(ship_b).is_none(), "apply_damage kill must clear breacher DoT immediately");

    let (_, destroyed_a, _) = h
        .apply_true_damage(ship_a, 500.0)
        .await
        .unwrap()
        .expect("ship_a true damage outcome");
    assert!(destroyed_a);
    assert!(h.entropic_spool(ship_a, mod_id).is_none(), "apply_true_damage kill must clear spool immediately");
    assert!(!h.view().has_active_weapon_effects);

    for _ in 0..100 {
        let pending = h.view().weapon_effects_coord.as_ref().is_some_and(|c| c.has_pending_work());
        if !pending && h.is_hibernated() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(h.is_hibernated(), "actor damage kills must flush weapon_effects and unblock hibernation");
    let rows = db
        .with_sqlite_conn(|c| load_system_checkpoints::<WeaponEffectCheckpointEntry>(c, sys_id, KIND_WEAPON_EFFECTS))
        .unwrap();
    assert!(rows.is_empty());
    assert!(reg.stop_system(sys_id).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e1_r1_03_zero_dt_actor_step_does_not_impact_point_blank_missile_or_dirty_seq() {
    let (tmp, _guard) = temp_sqlite_db("e1_r1_03_zero_dt");
    let db = Arc::new(eve_db::WorldRepository::open_sqlite(&tmp).expect("open_sqlite e1_r1_03"));
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let ctx = ServerContext::with_sde_and_repository(sde, Arc::clone(&db));
    let sys_id = 30_000_142u32;
    let (ship_id, tgt_id, mid) = (970_001i64, 370_001i64, 870_001i64);

    let full_hp = CombatState {
        shield_hp: 100.0,
        max_shield_hp: 100.0,
        armor_hp: 100.0,
        max_armor_hp: 100.0,
        structure_hp: 100.0,
        max_structure_hp: 100.0,
        ..CombatState::default()
    };
    let h = ctx.systems.get_or_spawn(sys_id);
    let _ = h.spawn_ball_with_combat(make_ship_ball(ship_id), full_hp.clone()).await.unwrap();
    let _ = h.spawn_ball_with_combat(make_ship_ball(tgt_id), full_hp).await.unwrap();
    let mut m_ball = make_ship_ball(mid);
    m_ball.position = DVec3::ZERO; // Point-blank (dist == 0.0) relative to target at DVec3::ZERO
    m_ball.max_velocity = 2_000.0;
    let _ = h.spawn_ball_with_combat(m_ball, CombatState::default()).await.unwrap();
    h.upsert_in_flight_missile(make_missile(sys_id, mid, ship_id, tgt_id)).await.unwrap();
    h.flush_weapon_effects_checkpoint().await.unwrap();

    let coord = h.view().weapon_effects_coord.clone().unwrap();
    let seq_before = coord.seq.load(Ordering::Acquire);
    let _ = h.step_manual(0.0).await.unwrap();

    let after_m = h.in_flight_missile(mid).expect("missile must still exist after dt=0.0");
    assert!(!after_m.impacted && !after_m.destroyed, "dt=0.0 must not impact point-blank missile");
    let tgt_hp = h.get_combat_state(tgt_id).await.unwrap().expect("target alive");
    assert!((tgt_hp.shield_hp - 100.0).abs() < 1e-6);
    assert_eq!(coord.seq.load(Ordering::Acquire), seq_before, "dt=0.0 must not dirty weapon_effects seq");
    assert!(ctx.systems.stop_system(sys_id).await);
}
