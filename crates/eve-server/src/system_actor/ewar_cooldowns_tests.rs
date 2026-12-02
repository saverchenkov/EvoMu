//! Unit tests for per-system actor EWAR state, `CooldownPersistGate`, `!db_read_safe` boot merge,
//! lifecycle transition journaling, and TiDi reactivation cooldown rebasing (`#1541`).

#![forbid(unsafe_code)]

use super::*;
use eve_db::sqlite_store::system_checkpoint::{
    ensure_system_checkpoint_schema, replace_system_checkpoints_for_kind, CLUSTER_SYSTEM_ID,
    KIND_MODULE_COOLDOWNS,
};
use eve_db::{InventoryFlag, InventoryItemRecord, ServerClock, VirtualServerClock, WorldRepository};
use eve_dogma::{DogmaItemState, ProjectedEwarEffect};
use eve_sde::SdeRegistry;

fn test_sde() -> Arc<SdeRegistry> {
    SdeRegistry::open_shared(&SdeRegistry::default_db_path())
        .expect("default SDE must open for ewar_cooldowns tests")
}

fn test_registry_with_db() -> (Arc<SystemRegistry>, Arc<WorldRepository>, Arc<SdeRegistry>) {
    let db = Arc::new(WorldRepository::new_empty());
    let sde = test_sde();
    let reg = Arc::new(SystemRegistry::with_sde_and_db(Arc::clone(&sde), Arc::clone(&db)));
    (reg, db, sde)
}

fn test_tidi_reg(base_unix: u64, sys_opt: Option<(u32, f64)>) -> (Arc<SystemRegistry>, Arc<WorldRepository>, Arc<VirtualServerClock>) {
    let (clock, repo) = (Arc::new(VirtualServerClock::with_fixed_base(base_unix)), WorldRepository::new_empty());
    repo.set_clock(clock.clone());
    let db = Arc::new(repo);
    let reg = Arc::new(SystemRegistry::with_sde_and_db(test_sde(), Arc::clone(&db)));
    if let Some((sys, tidi)) = sys_opt { reg.cluster_nodes.write().unwrap().manual_tidi_overrides.insert(sys, tidi); }
    (reg, db, clock)
}

fn cd_entry(now: f64, delay_s: f64, sid: u32, sim_s: f64) -> ModuleCooldownEntry {
    ModuleCooldownEntry { recorded_unix_f64: now, delay_s, solar_system_id: Some(sid), recorded_sys_sim_s: sim_s }
}

fn seed_db_rows(db: &WorldRepository, sys_id: u32, rows: &[((i64, i64, u32), ModuleCooldownEntry)], ts: u64) {
    let encoded: Vec<_> = rows.iter().map(|&(k, v)| (module_cooldown_checkpoint_key(k.0, k.1, k.2), (k, v))).collect();
    db.with_sqlite_conn(|c| { ensure_system_checkpoint_schema(c)?; replace_system_checkpoints_for_kind(c, sys_id, KIND_MODULE_COOLDOWNS, &encoded, ts) }).unwrap();
}

async fn send_rec(h: &SystemHandle, key: (i64, i64, u32), now: f64, delay_s: f64) -> ModuleCooldownPersistPayload {
    let (tx, rx) = tokio::sync::oneshot::channel();
    h.cmd_sender().send(SystemCommand::RecordModuleCooldown { ship_id: key.0, module_id: key.1, module_type_id: key.2, now_unix_f64: now, delay_s, tidi_factor: 1.0, has_tidi_history: false, reply: tx }).await.expect("send record");
    rx.await.expect("rx").expect("record ok")
}

async fn send_rm(h: &SystemHandle, key: (i64, i64, u32)) -> Option<ModuleCooldownPersistPayload> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    h.cmd_sender().send(SystemCommand::RemoveModuleCooldown { key, reply: tx }).await.expect("send remove");
    rx.await.expect("rx").expect("remove ok")
}

async fn step_n(h: &SystemHandle, count: usize) { for _ in 0..count { let _ = h.step_manual(1.0).await.unwrap(); } }

#[tokio::test]
async fn ewar_state_is_actor_scoped_and_cleared_on_stop_restart() {
    let (reg, _db, sde) = test_registry_with_db();
    let (jita, amarr) = (30_000_142_u32, 30_002_187_u32);
    let (h_jita, h_amarr) = (reg.get_or_spawn(jita), reg.get_or_spawn(amarr));
    let eff = ProjectedEwarEffect { source_module_id: 700_001, source_module_type_id: 526, charge_type_id: None, distance: 5_000.0, overloaded: false, effective_module: DogmaItemState::from_sde(700_001, 526, &sde) };
    h_jita.upsert_projected_ewar(800_001, 900_001, eff).await.expect("upsert");
    h_jita.record_active_ewar_start(800_001, 700_001, 900_001, "webify").await.expect("start");
    assert_eq!((h_jita.projected_ewar_for(900_001).len(), h_amarr.projected_ewar_for(900_001).is_empty(), reg.ship_ewar_projections(900_001).len()), (1, true, 1));
    assert!(reg.stop_system(jita).await && reg.ship_ewar_projections(900_001).is_empty());
    let h_jita_restarted = reg.get_or_spawn(jita);
    assert!(h_jita_restarted.projected_ewar_for(900_001).is_empty() && h_jita_restarted.ewar_state_snapshot().is_empty());
}

#[tokio::test]
async fn cooldowns_persist_per_system_and_reload_sim_deadlines_live_in_actor() {
    let (reg, db, _sde) = test_registry_with_db();
    let (jita, amarr, now) = (30_000_142_u32, 30_002_187_u32, db.clock().now_unix_secs() as f64);
    let h_jita = reg.get_or_spawn(jita);
    h_jita.record_module_cooldown(100_001, 200_001, 11_370, now, 15.0, 1.0, false).await.unwrap();
    h_jita.record_module_reload_sim_deadlines_sync(vec![200_002], 2.0, 12.0).unwrap();
    assert!(h_jita.module_reactivation_cooldown(&(100_001, 200_001, 11_370)).is_some());
    assert_eq!(reg.check_module_reload_sim_deadline(200_002), Some((jita, 2.0, 12.0)));
    assert!(load_cold_system_module_cooldowns_from_db(&db, jita).contains_key(&(100_001, 200_001, 11_370)));
    assert!(load_cold_system_module_cooldowns_from_db(&db, amarr).is_empty() && load_cold_system_module_cooldowns_from_db(&db, CLUSTER_SYSTEM_ID).is_empty());
    assert!(reg.stop_system(jita).await);
    assert!(reg.check_module_reload_sim_deadline(200_002).is_none());
    assert!(reg.get_or_spawn(jita).module_reactivation_cooldown(&(100_001, 200_001, 11_370)).is_some());
}

#[test]
fn legacy_cluster_cooldown_checkpoint_migrates_one_way_to_system() {
    let (reg, db, _sde) = test_registry_with_db();
    let (k, sys_id, now) = ((300_001_i64, 300_002_i64, 11_370_u32), 30_000_142_u32, db.clock().now_unix_secs() as f64);
    seed_ships_in_db(&db, sys_id, &[k.0]);
    seed_db_rows(&db, CLUSTER_SYSTEM_ID, &[(k, ModuleCooldownEntry { recorded_unix_f64: now, delay_s: 20.0, solar_system_id: None, recorded_sys_sim_s: 0.0 })], now as u64);
    migrate_and_prune_module_cooldowns_in_db(&reg, &db, now);
    assert!(load_cold_system_module_cooldowns_from_db(&db, CLUSTER_SYSTEM_ID).is_empty());
    assert_eq!(load_cold_system_module_cooldowns_from_db(&db, sys_id).get(&k).expect("migrated").solar_system_id, Some(sys_id));
}

#[tokio::test]
async fn cooldown_persist_gate_rejects_stale_out_of_order_writes_and_keeps_dirty_until_commit() {
    let (reg, db, _sde) = test_registry_with_db();
    let (jita, now, key) = (30_000_142_u32, db.clock().now_unix_secs() as f64, (500_001_i64, 600_001_i64, 11_370_u32));
    let h_jita = reg.get_or_spawn(jita);

    let payload_seq1 = send_rec(&h_jita, key, now, 30.0).await;
    let (snap_tx, snap_rx) = tokio::sync::oneshot::channel();
    h_jita.cmd_sender().send(SystemCommand::SnapshotModuleCooldownCheckpoint { only_if_dirty: true, reply: snap_tx }).await.unwrap();
    let snap_payload = snap_rx.await.unwrap().unwrap().expect("still dirty before persist");
    assert!(snap_payload.seq > payload_seq1.seq);
    assert!(h_jita.test_with_actor_state_async(|st| st.module_cooldown_checkpoint_dirty).await);

    let payload_seq2 = send_rm(&h_jita, key).await.expect("had entry");
    assert!(payload_seq2.seq > snap_payload.seq);
    assert!(h_jita.persist_cooldown_payload(payload_seq2));
    assert!(!h_jita.test_with_actor_state_async(|st| st.module_cooldown_checkpoint_dirty).await);
    assert!(!h_jita.persist_cooldown_payload(payload_seq1));
    assert!(load_cold_system_module_cooldowns_from_db(&db, jita).is_empty());
}

#[test]
fn boot_with_db_read_unsafe_merges_existing_cold_cooldowns_without_wiping() {
    let (reg, db, _sde) = test_registry_with_db();
    let (jita, now) = (30_000_142_u32, db.clock().now_unix_secs() as f64);
    let (k_pre, k_new) = ((510_001_i64, 610_001_i64, 11_370_u32), (510_002_i64, 610_002_i64, 11_370_u32));

    reg.seed_cold_system_module_cooldown_in_db(&db, jita, k_pre, cd_entry(now, 25.0, jita, 0.0));
    let gate = reg.cooldown_persist_gate(jita);
    let mut st = SystemActorState {
        db_opt: Some(Arc::clone(&db)),
        module_cooldown_persist_epoch: gate.bump_epoch(),
        module_cooldowns: ActorModuleCooldownState { boot_db_pending_merge: true, ..Default::default() },
        ..Default::default()
    };
    let payload = record_module_cooldown_in_actor_state(jita, &mut st, k_new.0, k_new.1, k_new.2, now, 15.0, 1.0, false).expect("payload generated");
    let commit = persist_cooldown_payload_with_gate_in_db(jita, &gate, payload).expect("db commit");
    assert!(apply_persisted_cooldown_commit_to_state(&mut st, &commit));

    let db_rows = load_cold_system_module_cooldowns_from_db(&db, jita);
    assert!(db_rows.contains_key(&k_pre) && db_rows.contains_key(&k_new));
    assert!(st.module_cooldowns.reactivation_cooldowns.contains_key(&k_pre) && st.module_cooldowns.reactivation_cooldowns.contains_key(&k_new));
    assert!(!st.module_cooldowns.boot_db_pending_merge && !st.module_cooldown_checkpoint_dirty);
}

#[tokio::test]
async fn tidi_boot_hydration_and_eviction_reactivation_rebase_sim_clock() {
    let (jita, key) = (30_000_142_u32, (520_001_i64, 620_001_i64, 11_370_u32));
    let (reg, db, clock) = test_tidi_reg(1_750_000_000, Some((jita, 0.25)));

    let h1 = reg.get_or_spawn(jita);
    assert!((h1.tidi_factor() - 0.25).abs() < 1e-6);
    step_n(&h1, 200).await;
    assert!((h1.sim_elapsed_secs() - 50.0).abs() < 1e-6);
    h1.record_module_cooldown(key.0, key.1, key.2, clock.now_unix_secs() as f64, 30.0, 0.25, true).await.unwrap();
    step_n(&h1, 20).await;
    assert!((h1.sim_elapsed_secs() - 55.0).abs() < 1e-6);
    drop(h1);

    assert!(reg.stop_system(jita).await);
    let rebased = load_cold_system_module_cooldowns_from_db(&db, jita).get(&key).copied().expect("rebased row persisted on stop");
    assert!((rebased.recorded_sys_sim_s - 0.0).abs() < 1e-6 && (rebased.delay_s - 25.0).abs() < 1e-6);

    clock.advance_secs(20);
    let h2 = reg.get_or_spawn(jita);
    assert!((h2.sim_elapsed_secs() - 55.0).abs() < 1e-6);
    let booted = h2.module_reactivation_cooldown(&key).expect("cooldown hydrated at TiDi boot");
    // Re-woken actor continues `sim_elapsed_secs` from `55.0`, so hydrated cooldowns anchor at `55.0`.
    assert!((booted.recorded_sys_sim_s - 55.0).abs() < 1e-6 && (booted.delay_s - 20.0).abs() < 1e-6);

    step_n(&h2, 16).await;
    let rem = remaining_cooldown_secs_with_tidi(
        &h2.module_reactivation_cooldown(&key).expect("still active"),
        clock.now_unix_secs() as f64, Some(jita), h2.sim_elapsed_secs(), 0.25, true,
    );
    assert!((rem - 16.0).abs() < 1e-6, "expected 16s remaining, got {rem}");
    step_n(&h2, 64).await;
    assert!(h2.module_reactivation_cooldown(&key).is_none());
}

#[tokio::test]
async fn tidi_crash_recovery_unrebased_sim_clock_scales_and_advances_after_boot() {
    let (jita, key, base_unix) = (30_000_142_u32, (530_001_i64, 630_001_i64, 11_370_u32), 1_750_100_000_u64);
    let (reg, db, clock) = test_tidi_reg(base_unix, Some((jita, 0.25)));
    reg.seed_cold_system_module_cooldown_in_db(&db, jita, key, cd_entry(base_unix as f64, 30.0, jita, 100.0));
    clock.advance_secs(40);
    let h = reg.get_or_spawn(jita);
    let entry = h.module_reactivation_cooldown(&key).expect("crash-recovered TiDi entry loaded");
    assert!((entry.delay_s - 20.0).abs() < 1e-6 && (entry.recorded_sys_sim_s - 0.0).abs() < 1e-6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn boot_db_pending_merge_handle_view_same_key_no_resurrection_and_cold_epoch_safety() {
    // Pin `db.clock()` to a fixed virtual clock so boot remaining-time merges cannot observe a
    // wall-clock whole-second boundary between sampling `now` and `persist_cooldown_payload`.
    let (reg, db, clock) = test_tidi_reg(1_750_350_000, None);
    let jita = 30_000_142_u32;
    let now = clock.now_unix_secs() as f64;
    let (k_rm, k_db, k_un) = (
        (520_001_i64, 620_001_i64, 11_370_u32),
        (520_002_i64, 620_002_i64, 11_370_u32),
        (520_003_i64, 620_003_i64, 11_370_u32),
    );
    let h = reg.get_or_spawn(jita);
    let cold_map = HashMap::from([
        (k_rm, cd_entry(now, 30.0, jita, 0.0)),
        (k_db, cd_entry(now, 30.0, jita, 0.0)),
        (k_un, cd_entry(now, 25.0, jita, 0.0)),
    ]);
    assert!(persist_system_module_cooldowns_in_db(&db, jita, &serialize_module_cooldown_rows(&cold_map)));
    h.test_with_actor_state_mut_async(|st| st.module_cooldowns.boot_db_pending_merge = true)
        .await;
    assert!(h.view().module_cooldowns.boot_db_pending_merge);

    assert!(!reg.remove_cold_module_cooldown_key_across_systems(&db, None, k_un));
    reg.clear_cold_ship_module_cooldowns_in_db(&db, k_un.0);
    reg.clear_all_cold_module_cooldowns_in_db(&db);
    assert_eq!(load_cold_system_module_cooldowns_from_db(&db, jita).len(), 3);

    let _ = send_rm(&h, k_rm).await;
    let _ = send_rec(&h, k_rm, now, 5.0).await;
    let payload = send_rec(&h, k_db, now, 10.0).await;
    assert!(h.persist_cooldown_payload(payload));

    let view = h.view();
    assert!(!view.module_cooldowns.boot_db_pending_merge);
    let (k_rm_d, k_db_d, k_un_d) = (
        view.module_cooldowns.reactivation_cooldowns[&k_rm].delay_s,
        view.module_cooldowns.reactivation_cooldowns[&k_db].delay_s,
        view.module_cooldowns.reactivation_cooldowns[&k_un].delay_s,
    );
    assert!((k_rm_d - 5.0).abs() < 1e-6, "expected k_rm view delay_s 5.0, got {k_rm_d}");
    assert!((k_db_d - 30.0).abs() < 1e-6, "expected k_db view delay_s 30.0, got {k_db_d}");
    assert!((k_un_d - 25.0).abs() < 1e-6, "expected k_un view delay_s 25.0, got {k_un_d}");
    let db_after = load_cold_system_module_cooldowns_from_db(&db, jita);
    let (db_rm_d, db_db_d, db_un_d) = (db_after[&k_rm].delay_s, db_after[&k_db].delay_s, db_after[&k_un].delay_s);
    assert!((db_rm_d - 5.0).abs() < 1e-6, "expected k_rm db delay_s 5.0, got {db_rm_d}");
    assert!((db_db_d - 30.0).abs() < 1e-6, "expected k_db db delay_s 30.0, got {db_db_d}");
    assert!((db_un_d - 25.0).abs() < 1e-6, "expected k_un db delay_s 25.0, got {db_un_d}");

    h.clear_all_module_cooldowns_sync().unwrap();
    assert!(!h.test_with_actor_state_async(|st| st.module_cooldowns.pending_db_clear_all).await);
    assert!(load_cold_system_module_cooldowns_from_db(&db, jita).is_empty());

    let k_after = (520_004_i64, 620_004_i64, 11_370_u32);
    h.record_module_cooldown(k_after.0, k_after.1, k_after.2, now, 12.0, 1.0, false).await.unwrap();
    assert!((load_cold_system_module_cooldowns_from_db(&db, jita)[&k_after].delay_s - 12.0).abs() < 1e-6);
}

#[tokio::test]
async fn live_set_tidi_factor_raw_stop_rebase_at_zero_and_nonzero_sim_clock() {
    let (jita, amarr) = (30_000_142_u32, 30_002_187_u32);
    let (k_zero_sim, k_cleared) = ((540_001_i64, 640_001_i64, 11_370_u32), (540_002_i64, 640_002_i64, 11_370_u32));
    let (reg, db, clock) = test_tidi_reg(1_750_200_000, None);
    let h1 = reg.get_or_spawn(jita);
    let _ = h1.set_tidi_factor_raw(0.25);
    h1.record_module_cooldown(k_zero_sim.0, k_zero_sim.1, k_zero_sim.2, clock.now_unix_secs() as f64, 30.0, 0.25, true).await.unwrap();
    drop(h1);
    clock.advance_secs(20);
    assert!(reg.stop_system(jita).await);
    let r1 = load_cold_system_module_cooldowns_from_db(&db, jita)[&k_zero_sim];
    assert!((r1.delay_s - 25.0).abs() < 1e-6 && r1.recorded_sys_sim_s.abs() < 1e-6);

    let h2 = reg.get_or_spawn(amarr);
    let _ = h2.set_tidi_factor_raw(0.25);
    h2.record_module_cooldown(k_cleared.0, k_cleared.1, k_cleared.2, clock.now_unix_secs() as f64, 30.0, 0.25, true).await.unwrap();
    step_n(&h2, 20).await;
    assert!((h2.sim_elapsed_secs() - 5.0).abs() < 1e-6);
    let _ = h2.set_tidi_factor_raw(1.0);
    drop(h2);
    clock.advance_secs(40);
    assert!(reg.stop_system(amarr).await);
    let r2 = load_cold_system_module_cooldowns_from_db(&db, amarr)[&k_cleared];
    assert!((r2.delay_s - 25.0).abs() < 1e-6 && r2.recorded_sys_sim_s.abs() < 1e-6);
}

#[test]
fn resolve_effective_tidi_mode_under_held_svc_and_world_ranks() {
    let (reg, db, _clk) = test_tidi_reg(1_750_300_000, Some((30_000_142, 0.25)));
    reg.cooldown_persist_gate(30_000_142).mark_tidi_history();
    let _svc_guard = reg.cluster_nodes.read().unwrap();
    let (tf, hist) = db.with_snapshot(|_| reg.resolve_effective_tidi_mode(30_000_142, false));
    assert!((tf - 0.25).abs() < 1e-6 && hist);
}

#[tokio::test]
async fn tidi_history_synced_from_gate_before_step_prune_after_reset_to_one() {
    let (jita, key) = (30_000_142_u32, (541_001_i64, 641_001_i64, 11_370_u32));
    let (reg, _db, clock) = test_tidi_reg(1_750_310_000, None);
    let h = reg.get_or_spawn(jita);
    let _ = h.set_tidi_factor_raw(0.25);
    h.record_module_cooldown(key.0, key.1, key.2, clock.now_unix_secs() as f64, 30.0, 0.25, false).await.unwrap();
    clock.advance_secs(40);
    let _ = h.set_tidi_factor_raw(1.0);
    step_n(&h, 1).await;
    assert!(h.module_reactivation_cooldown(&key).is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rehydrate_active_cooldowns_on_ticked_actor_and_migration_max_merge_prune() {
    let (jita, amarr, cloak_tid) = (30_000_142_u32, 30_002_187_u32, 11_370_u32);
    let (s_live, s_cold, s_exp, m_live, m_cold, m_exp) = (542_001, 542_002, 542_003, 642_001, 642_002, 642_003);
    let (reg, db, clock) = test_tidi_reg(1_750_320_000, None);
    let now = clock.now_unix_secs() as f64;
    seed_ships_in_db(&db, jita, &[s_live, s_exp]);
    seed_ships_in_db(&db, amarr, &[s_cold]);
    let h = reg.get_or_spawn(jita);
    step_n(&h, 25).await;
    assert!((h.sim_elapsed_secs() - 25.0).abs() < 1e-6);
    let k_live = (s_live, m_live, cloak_tid);
    seed_db_rows(&db, jita, &[(k_live, cd_entry(now, 12.0, jita, 0.0))], now as u64);
    reg.rehydrate_active_system_cooldowns_from_db();
    let rehyd = h.module_reactivation_cooldown(&k_live).expect("anchored at live sim clock");
    assert!((rehyd.recorded_sys_sim_s - 25.0).abs() < 1e-6 && (rehyd.delay_s - 12.0).abs() < 1e-6);

    h.record_module_cooldown(s_live, m_live, cloak_tid, now, 35.0, 1.0, false).await.unwrap();
    reg.seed_cold_system_module_cooldown_in_db(&db, amarr, (s_cold, m_cold, cloak_tid), cd_entry(now, 40.0, amarr, 0.0));
    seed_db_rows(&db, CLUSTER_SYSTEM_ID, &[(k_live, cd_entry(now, 10.0, CLUSTER_SYSTEM_ID, 0.0)), ((s_cold, m_cold, cloak_tid), cd_entry(now, 10.0, CLUSTER_SYSTEM_ID, 0.0))], now as u64);
    seed_db_rows(&db, jita, &[((s_exp, m_exp, cloak_tid), cd_entry(now - 50.0, 5.0, jita, 0.0))], now as u64);
    migrate_and_prune_module_cooldowns_in_db(&reg, &db, now);
    assert!(h.module_reactivation_cooldown(&k_live).is_some_and(|e| e.delay_s >= 34.0));
    assert!(load_cold_system_module_cooldowns_from_db(&db, amarr)[&(s_cold, m_cold, cloak_tid)].delay_s >= 39.0);
    assert!(!load_cold_system_module_cooldowns_from_db(&db, jita).contains_key(&(s_exp, m_exp, cloak_tid)));
}

#[test]
fn unresolved_cluster_cooldown_rows_are_removed_cleared_and_purged() {
    let (reg, db, _sde) = test_registry_with_db();
    let now = db.clock().now_unix_secs() as f64;
    let (k1, k2, k3) = ((543_001, 643_001, 11_370), (543_001, 643_002, 11_370), (543_002, 643_003, 11_370));
    let rows: Vec<_> = [k1, k2, k3].into_iter().map(|k| (k, ModuleCooldownEntry { recorded_unix_f64: now, delay_s: 30.0, solar_system_id: None, recorded_sys_sim_s: 0.0 })).collect();
    seed_db_rows(&db, CLUSTER_SYSTEM_ID, &rows, now as u64);
    assert!(reg.remove_cold_module_cooldown_key_across_systems(&db, None, k1));
    assert_eq!(load_cold_system_module_cooldowns_from_db(&db, CLUSTER_SYSTEM_ID).len(), 2);
    reg.clear_cold_ship_module_cooldowns_in_db(&db, k2.0);
    assert_eq!(load_cold_system_module_cooldowns_from_db(&db, CLUSTER_SYSTEM_ID).len(), 1);
    reg.clear_all_cold_module_cooldowns_in_db(&db);
    assert!(load_cold_system_module_cooldowns_from_db(&db, CLUSTER_SYSTEM_ID).is_empty());
}

#[tokio::test]
async fn stopping_to_cold_with_empty_pending_bumps_epoch_and_rejects_stale_persist() {
    let (reg, db, _sde) = test_registry_with_db();
    let (jita, now, k) = (30_000_142_u32, db.clock().now_unix_secs() as f64, (544_001, 644_001, 11_370));
    let h = reg.get_or_spawn(jita);
    let stale_payload = send_rec(&h, k, now, 30.0).await;
    h.replace_module_cooldowns_sync(HashMap::new()).unwrap();
    drop(h);
    assert!(reg.stop_system(jita).await);
    assert!(persist_cooldown_payload_with_gate_in_db(jita, &reg.cooldown_persist_gate(jita), stale_payload).is_none());
    assert!(load_cold_system_module_cooldowns_from_db(&db, jita).is_empty());
}

fn seed_ships_in_db(db: &WorldRepository, sys: u32, ship_ids: &[i64]) {
    db.with_mut_snapshot(|snap| {
        for &s in ship_ids {
            snap.items.insert(s, InventoryItemRecord {
                item_id: s, type_id: 587, owner_id: 90_000_001, location_id: sys as i64,
                flag: InventoryFlag::None, quantity: 1, singleton: true, ..Default::default()
            });
        }
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uncommitted_live_cooldown_and_in_flight_post_unlock_survive_rehydrate() {
    let (reg, db, _sde) = test_registry_with_db();
    let (jita, cloak_tid, now) = (30_000_142_u32, 11_370_u32, db.clock().now_unix_secs() as f64);
    let (k_live, k_stale) = ((545_001_i64, 645_001_i64, cloak_tid), (545_002_i64, 645_002_i64, cloak_tid));
    seed_ships_in_db(&db, jita, &[k_live.0, k_stale.0]);
    let h = reg.get_or_spawn(jita);
    reg.seed_cold_system_module_cooldown_in_db(&db, jita, k_stale, cd_entry(now, 10.0, jita, 0.0));
    let _unsent = send_rec(&h, k_live, now, 35.0).await;
    assert!(h.test_with_actor_state_async(|st| st.module_cooldown_checkpoint_dirty).await);

    let stale_token = { let g = reg.cooldown_persist_gate(jita); let cg = g.inner.lock().unwrap(); (g.current_epoch(), cg.last_persisted) };
    assert_eq!(h.replace_module_cooldowns_checked_sync(HashMap::new(), Some(stale_token)), Err("STALE_REHYDRATE_TOKEN".to_string()));
    assert!(h.module_reactivation_cooldown(&k_live).is_some());

    let in_flight = Arc::clone(&h.post_unlock_in_flight);
    in_flight.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let release = tokio::spawn(async move { tokio::time::sleep(std::time::Duration::from_millis(20)).await; in_flight.fetch_sub(1, std::sync::atomic::Ordering::SeqCst); });
    let reg_c = Arc::clone(&reg);
    tokio::task::spawn_blocking(move || reg_c.rehydrate_active_system_cooldowns_from_db()).await.unwrap();
    release.await.unwrap();
    assert!(
        h.module_reactivation_cooldown(&k_live).is_some_and(|e| e.delay_s >= 34.0)
            && load_cold_system_module_cooldowns_from_db(&db, jita).contains_key(&k_live)
            && !h.test_with_actor_state_async(|st| st.module_cooldown_checkpoint_dirty).await
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_system_migration_prunes_stale_sqlite_rows_when_cluster_migrated_is_empty() {
    let (reg, db, clock) = test_tidi_reg(1_750_330_000, None);
    let (jita, cloak_tid, now) = (30_000_142_u32, 11_370_u32, clock.now_unix_secs() as f64);
    let (s_live, s_exp, m_live, m_exp) = (546_001_i64, 546_002_i64, 646_001_i64, 646_002_i64);
    seed_ships_in_db(&db, jita, &[s_live, s_exp]);
    let h = reg.get_or_spawn(jita);
    let live_entry = ModuleCooldownEntry { recorded_unix_f64: now, delay_s: 30.0, solar_system_id: None, recorded_sys_sim_s: 0.0 };
    h.replace_module_cooldowns_sync(HashMap::from([((s_live, m_live, cloak_tid), live_entry)])).unwrap();
    seed_db_rows(&db, jita, &[((s_live, m_live, cloak_tid), live_entry), ((s_exp, m_exp, cloak_tid), cd_entry(now - 50.0, 5.0, jita, 0.0))], now as u64);
    assert!(load_cold_system_module_cooldowns_from_db(&db, CLUSTER_SYSTEM_ID).is_empty());
    migrate_and_prune_module_cooldowns_in_db(&reg, &db, now);
    let after = load_cold_system_module_cooldowns_from_db(&db, jita);
    assert!(!after.contains_key(&(s_exp, m_exp, cloak_tid)) && after.get(&(s_live, m_live, cloak_tid)).and_then(|e| e.solar_system_id) == Some(jita));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rehydrate_clean_seq_zero_actor_after_stop_restart_preserves_seeded_sqlite_cooldown() {
    let (reg, db, clock) = test_tidi_reg(1_750_340_000, None);
    let (jita, cloak_tid, now) = (30_000_142_u32, 11_370_u32, clock.now_unix_secs() as f64);
    let k = (547_001_i64, 647_001_i64, cloak_tid);
    seed_ships_in_db(&db, jita, &[k.0]);
    drop(reg.get_or_spawn(jita));
    assert!(reg.stop_system(jita).await);
    let h = reg.get_or_spawn(jita);
    assert_eq!(h.test_with_actor_state_async(|st| st.module_cooldown_checkpoint_seq).await, 0);
    seed_db_rows(&db, jita, &[(k, cd_entry(now, 25.0, jita, 0.0))], now as u64);
    let r = Arc::clone(&reg);
    tokio::task::spawn_blocking(move || r.rehydrate_active_system_cooldowns_from_db()).await.unwrap();
    assert!(h.module_reactivation_cooldown(&k).is_some_and(|e| e.delay_s >= 24.0));
    assert!(load_cold_system_module_cooldowns_from_db(&db, jita).contains_key(&k));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dirty_removal_survives_rehydrate_and_locked_unknown_char_deact_preserved() {
    use crate::system_actor::post_unlock::{DeferredDeactivationHookOp, PostUnlockIntent, PostUnlockOps};
    let (reg, db, _sde) = test_registry_with_db();
    let (jita, tid, now) = (30_000_142_u32, 11_370_u32, db.clock().now_unix_secs() as f64);
    let (k_rm, k_exp) = ((548_001, 648_001, tid), (548_002, 648_002, tid));
    seed_ships_in_db(&db, jita, &[k_rm.0, k_exp.0]);
    let h = reg.get_or_spawn(jita);
    let _ = send_rec(&h, k_rm, now, 30.0).await;
    h.flush_module_cooldown_checkpoint().await.unwrap();
    assert!(send_rm(&h, k_rm).await.is_some());
    seed_db_rows(&db, jita, &[(k_rm, cd_entry(now, 30.0, jita, 0.0)), (k_exp, cd_entry(now - 50.0, 5.0, jita, 0.0))], now as u64);
    let (r, db_c) = (Arc::clone(&reg), Arc::clone(&db));
    tokio::task::spawn_blocking(move || { r.rehydrate_active_system_cooldowns_from_db(); migrate_and_prune_module_cooldowns_in_db(&r, &db_c, now); }).await.unwrap();
    assert!(h.module_reactivation_cooldown(&k_rm).is_none() && load_cold_system_module_cooldowns_from_db(&db, jita).is_empty());

    let mut ops = PostUnlockOps::default();
    ops.intents.push(PostUnlockIntent::DeactivationHook(DeferredDeactivationHookOp { solar_system_id: jita, char_id: None, fallback_owner_id: None, cycle: ActiveModuleCycle { ship_id: k_rm.0, module_id: k_rm.1, module_type_id: tid, ..Default::default() } }));
    let raw: ModuleDeactivationHook = Arc::new(|_, _, _| {});
    let post: ModuleDeactivationPostUnlockHook = Arc::new(|_, _, _, _| {});
    let (mut dummy_st, cmd_w) = (SystemActorState::default(), h.cmd_sender().downgrade());
    db.with_mut_snapshot(|_| {
        let _ = finalize_post_unlock_ops_deactivations_in_actor(jita, &mut dummy_st, &mut ops, Some(Arc::clone(&raw)), Some((raw, post)), &h.cooldown_persist_gate, Some(&cmd_w), 1.0);
    });
    assert!(matches!(ops.intents.as_slice(), [PostUnlockIntent::DeactivationHook(d)] if d.char_id.is_none()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn aborted_loading_mid_drain_stop_preemption_and_cold_flush_race() {
    use crate::system_actor::module_cooldowns::CooldownGatePhase;
    use std::sync::atomic::{AtomicBool, Ordering};
    let (reg, db, _sde) = test_registry_with_db();
    let (jita, cloak_tid, now) = (30_000_142_u32, 11_370_u32, db.clock().now_unix_secs() as f64);
    for i in 0..4_i64 {
        let k = (549_000 + i, 649_000 + i, cloak_tid);
        seed_ships_in_db(&db, jita, &[k.0]);
        let (r_h, db_h) = (Arc::clone(&reg), Arc::clone(&db));
        reg.set_after_claim_loading_hook_for_test(Some(Arc::new(move |sid, _| if sid == jita {
            r_h.record_cold_system_module_cooldown_in_db(&db_h, jita, k.0, k.1, cloak_tid, now, 30.0, 1.0, false);
            r_h.set_force_publish_wouldblock_for_test(true);
        })));
        let (done, saw_rm) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (r_rm, db_rm, d_rm, s_rm) = (Arc::clone(&reg), Arc::clone(&db), Arc::clone(&done), Arc::clone(&saw_rm));
        let rm_task = tokio::task::spawn_blocking(move || { while !d_rm.load(Ordering::Acquire) { if r_rm.remove_cooldown_key_across_non_live_systems(&db_rm, None, &[], k) { s_rm.store(true, Ordering::Release); break; } std::thread::yield_now(); } });
        assert!(reg.wake_for_session_arrival_async(jita, crate::system_actor::SessionArrivalWakeReason::Undock).await.is_err());
        done.store(true, Ordering::Release);
        rm_task.await.unwrap();
        reg.set_after_claim_loading_hook_for_test(None);
        reg.set_force_publish_wouldblock_for_test(false);
        if !saw_rm.load(Ordering::Acquire) { let _ = reg.remove_cold_module_cooldown_key_across_systems(&db, None, k); }
        assert!(!load_cold_system_module_cooldowns_from_db(&db, jita).contains_key(&k));
    }

    let k_mid = (549_900, 649_900, cloak_tid);
    seed_ships_in_db(&db, jita, &[k_mid.0]);
    let (mid_notify, (go_tx, go_rx_raw)) = (Arc::new(tokio::sync::Notify::new()), std::sync::mpsc::channel::<()>());
    let go_rx = Arc::new(std::sync::Mutex::new(Some(go_rx_raw)));
    let (r_claim, db_claim, mn) = (Arc::clone(&reg), Arc::clone(&db), Arc::clone(&mid_notify));
    reg.set_after_claim_loading_hook_for_test(Some(Arc::new(move |sid, _| if sid == jita { r_claim.record_cold_system_module_cooldown_in_db(&db_claim, jita, k_mid.0, k_mid.1, cloak_tid, now, 30.0, 1.0, false); })));
    reg.set_after_loading_apply_hook_for_test(Some(Arc::new(move |sid, _| if sid == jita {
        mn.notify_one();
        if let Some(rx) = go_rx.lock().unwrap().take() { let _ = tokio::task::block_in_place(|| rx.recv_timeout(std::time::Duration::from_secs(5))); }
    })));
    let r_w = Arc::clone(&reg);
    let wake_task = tokio::spawn(async move { r_w.wake_for_session_arrival_async(jita, crate::system_actor::SessionArrivalWakeReason::Undock).await });
    mid_notify.notified().await;
    let gate = reg.cooldown_persist_gate(jita);
    assert!(gate.has_pending_transitions() && reg.overlay_transition_cooldown_for_system(jita, k_mid, None).is_some_and(|e| e.delay_s >= 29.0));
    assert!(reg.remove_cooldown_key_across_non_live_systems(&db, None, &[], k_mid) && reg.overlay_transition_cooldown_for_system(jita, k_mid, None).is_none());
    assert!(reg.stop_system(jita).await);
    let _ = go_tx.send(());
    assert!(wake_task.await.unwrap().is_err());
    reg.set_after_claim_loading_hook_for_test(None);
    reg.set_after_loading_apply_hook_for_test(None);
    assert!(!load_cold_system_module_cooldowns_from_db(&db, jita).contains_key(&k_mid));
    let cg = gate.inner.lock().unwrap();
    assert!(cg.phase == CooldownGatePhase::Cold && cg.in_flight_loading_transitions.is_empty() && cg.pending_transitions.is_empty() && !gate.has_pending_transitions());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropped_and_full_apply_persisted_cooldown_commit_recovers_via_dirty_flush_and_rehydrate() {
    use crate::system_actor::post_unlock::{execute_post_unlock_ops_with_seq, DeferredCooldownDeactOp, PostUnlockIntent, PostUnlockOps};
    let (reg, db, _sde) = test_registry_with_db();
    let (jita, tid, now) = (30_000_142_u32, 11_370_u32, db.clock().now_unix_secs() as f64);
    let (k_pre, k_new) = ((550_001_i64, 650_001_i64, tid), (550_002_i64, 650_002_i64, tid));
    seed_ships_in_db(&db, jita, &[k_pre.0, k_new.0]);
    seed_db_rows(&db, jita, &[(k_pre, cd_entry(now, 25.0, jita, 0.0))], now as u64);
    let h = reg.get_or_spawn(jita);
    h.test_with_actor_state_mut_async(|st| st.module_cooldowns.boot_db_pending_merge = true)
        .await;
    let payload = send_rec(&h, k_new, now, 20.0).await;
    assert!(persist_cooldown_payload_with_gate_in_db(jita, &reg.cooldown_persist_gate(jita), payload.clone()).is_some());
    assert!(
        h.test_with_actor_state_async(|st| {
            st.module_cooldown_checkpoint_dirty && st.module_cooldowns.boot_db_pending_merge
        })
        .await
    );

    let (r, h_c) = (Arc::clone(&reg), h.clone());
    tokio::task::spawn_blocking(move || { assert!(h_c.flush_dirty_module_cooldown_checkpoint_sync().is_ok()); r.rehydrate_active_system_cooldowns_from_db(); }).await.unwrap();
    assert!(
        h.test_with_actor_state_async(|st| {
            !st.module_cooldown_checkpoint_dirty && !st.module_cooldowns.boot_db_pending_merge
        })
        .await
    );
    assert!(h.module_reactivation_cooldown(&k_pre).is_some() && h.module_reactivation_cooldown(&k_new).is_some());

    let (full_tx, mut full_rx) = tokio::sync::mpsc::channel(1);
    full_tx.try_send(SystemCommand::ClearAllModuleCooldowns { reply: tokio::sync::oneshot::channel().0 }).unwrap();
    let mut ops = PostUnlockOps::default();
    let mut p2 = payload; p2.seq += 100;
    ops.intents.push(PostUnlockIntent::CooldownDeactivation(Box::new(DeferredCooldownDeactOp {
        solar_system_id: jita, char_id: 90_000_001, cycle: ActiveModuleCycle { ship_id: k_new.0, module_id: k_new.1, module_type_id: tid, ..Default::default() },
        ewar_snap: Default::default(), post_hook: Arc::new(|_, _, _, _| {}), cooldown_payload: Some(p2),
        cooldown_persist_gate: Arc::clone(&h.cooldown_persist_gate), cmd_tx_weak: Some(full_tx.downgrade()),
    })));
    execute_post_unlock_ops_with_seq(Some(&db), None, ops, None, None, None, Some(&tokio::runtime::Handle::current()));
    assert!(matches!(full_rx.recv().await.unwrap(), SystemCommand::ClearAllModuleCooldowns { .. }));
    assert!(matches!(tokio::time::timeout(std::time::Duration::from_secs(2), full_rx.recv()).await.unwrap().unwrap(), SystemCommand::ApplyPersistedCooldownCommit { .. }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claim_loading_replays_in_flight_transitions_before_pending_in_fifo_order() {
    use crate::system_actor::module_cooldowns::{CooldownGatePhase, PendingCooldownTransition};
    let (reg, db, _sde) = test_registry_with_db();
    let (jita, tid, now) = (30_000_142_u32, 11_370_u32, db.clock().now_unix_secs() as f64);
    let (k1, k2) = ((551_001_i64, 651_001_i64, tid), (551_002_i64, 651_002_i64, tid));
    seed_ships_in_db(&db, jita, &[k1.0, k2.0]);
    seed_db_rows(&db, jita, &[(k2, cd_entry(now, 20.0, jita, 0.0))], now as u64);
    let gate = reg.cooldown_persist_gate(jita);
    {
        let mut cg = gate.inner.lock().unwrap();
        cg.phase = CooldownGatePhase::Loading;
        cg.in_flight_loading_transitions = vec![PendingCooldownTransition::Record { ship_id: k1.0, module_id: k1.1, module_type_id: tid, now_unix_f64: now, delay_s: 30.0, tidi_factor: 1.0, has_tidi_history: false }, PendingCooldownTransition::Remove { key: k2 }];
        cg.pending_transitions = vec![PendingCooldownTransition::Remove { key: k1 }, PendingCooldownTransition::Record { ship_id: k2.0, module_id: k2.1, module_type_id: tid, now_unix_f64: now, delay_s: 45.0, tidi_factor: 1.0, has_tidi_history: false }];
    }
    reg.seed_aborted_loading_slot_for_test(jita);
    let h = reg.wake_for_session_arrival_async(jita, crate::system_actor::SessionArrivalWakeReason::Undock).await.unwrap();
    assert!(h.module_reactivation_cooldown(&k1).is_none() && h.module_reactivation_cooldown(&k2).is_some_and(|e| e.delay_s >= 44.0));
    let cold = load_cold_system_module_cooldowns_from_db(&db, jita);
    assert!(!cold.contains_key(&k1) && cold.get(&k2).is_some_and(|e| e.delay_s >= 44.0));
    let cg = gate.inner.lock().unwrap();
    assert!(cg.phase == CooldownGatePhase::Live && cg.in_flight_loading_transitions.is_empty() && cg.pending_transitions.is_empty());
}

fn ra_entry(source_ship_id: i64, module_id: i64, bonus_pct: f64) -> ProjectedRemoteAssistance {
    ProjectedRemoteAssistance {
        source_ship_id,
        module_id,
        module_type_id: 1964,
        max_target_range_bonus_pct: bonus_pct,
        scan_resolution_bonus_pct: bonus_pct,
        sensor_strength_bonus_pct: 0.0,
        optimal_range_bonus_pct: 0.0,
        falloff_bonus_pct: 0.0,
        tracking_speed_bonus_pct: 0.0,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_assistance_and_in_flight_superweapons_live_in_actor_ewar_state() {
    let (reg, _db, _sde) = test_registry_with_db();
    let (jita, amarr) = (30_000_142_u32, 30_002_187_u32);
    let (h_jita, h_amarr) = (reg.get_or_spawn(jita), reg.get_or_spawn(amarr));

    let e1 = ra_entry(800_001, 700_001, 25.0);
    let e1_updated = ra_entry(800_001, 700_001, 35.0);
    let e2 = ra_entry(800_002, 700_002, 15.0);
    h_jita.upsert_remote_assistance_sync(900_001, e1).unwrap();
    h_jita.upsert_remote_assistance_sync(900_001, e1_updated.clone()).unwrap();
    h_jita.upsert_remote_assistance_sync(900_001, e2.clone()).unwrap();
    h_jita.upsert_remote_assistance_sync(900_002, e1_updated.clone()).unwrap();

    assert_eq!(h_jita.view().remote_assistance_for(900_001), Some([e1_updated.clone(), e2.clone()].as_slice()));
    assert_eq!(reg.ship_remote_assistance(900_001), vec![e1_updated.clone(), e2.clone()]);
    assert!(h_amarr.view().remote_assistance_for(900_001).is_none());
    assert!(!h_jita.view().ewar.is_empty());

    // Wrong source ship must not remove entry.
    assert!(h_jita.remove_remote_assistance_by_module_sync(800_999, 700_001).unwrap().is_empty());
    // Matching source ship removes across targets and prunes empty target entries.
    let mut affected = h_jita.remove_remote_assistance_by_module_sync(800_001, 700_001).unwrap();
    affected.sort_unstable();
    assert_eq!(affected, vec![900_001, 900_002]);
    assert_eq!(reg.ship_remote_assistance(900_001), vec![e2.clone()]);
    assert!(h_jita.view().remote_assistance_for(900_002).is_none());

    // SetRemoteAssistanceForTarget replaces and clears on empty vec.
    h_jita.set_remote_assistance_for_target_sync(900_001, vec![e1_updated.clone()]).unwrap();
    assert_eq!(reg.ship_remote_assistance(900_001), vec![e1_updated]);
    h_jita.set_remote_assistance_for_target_sync(900_001, Vec::new()).unwrap();
    assert!(h_jita.view().remote_assistance_for(900_001).is_none());

    // In-flight superweapon acquire/release mutex, monotonic token guard, & SystemView publication.
    assert!(!reg.has_in_flight_superweapons());
    let t1 = h_jita
        .try_acquire_in_flight_superweapon(800_001)
        .await
        .unwrap()
        .expect("acquire ship 1");
    assert!(h_jita
        .try_acquire_in_flight_superweapon(800_001)
        .await
        .unwrap()
        .is_none());
    let _t2 = h_jita
        .try_acquire_in_flight_superweapon(800_002)
        .await
        .unwrap()
        .expect("acquire ship 2");
    assert!(h_jita.view().has_in_flight_superweapons() && reg.has_in_flight_superweapons());
    assert!(h_jita.release_in_flight_superweapon(800_001, t1).await.unwrap());
    assert!(!h_jita.release_in_flight_superweapon(800_001, t1).await.unwrap());
    let t1_new = h_jita
        .try_acquire_in_flight_superweapon(800_001)
        .await
        .unwrap()
        .expect("re-acquire ship 1");
    assert_ne!(t1_new, t1);
    // Stale token from previous lease must never unlock the newer lease.
    assert!(!h_jita.release_in_flight_superweapon(800_001, t1).await.unwrap());
    assert!(h_jita.release_in_flight_superweapon(800_001, t1_new).await.unwrap());
    assert!(h_jita.view().has_in_flight_superweapons());

    // `clear_all_ewar_state_sync` clears both `remote_assistance` and `in_flight_superweapons`.
    h_jita.upsert_remote_assistance_sync(900_003, e2).unwrap();
    assert!(!h_jita.ewar_state_snapshot().is_empty());
    reg.clear_all_ewar_state_sync();
    assert!(h_jita.ewar_state_snapshot().is_empty());
    assert!(!reg.has_in_flight_superweapons());
    assert!(reg.ship_remote_assistance(900_003).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn release_in_flight_superweapon_best_effort_handles_open_and_full_channels_without_blocking() {
    let (reg, _db, _sde) = test_registry_with_db();
    let h = reg.get_or_spawn(30_000_142);

    let tok = h
        .try_acquire_in_flight_superweapon(810_001)
        .await
        .unwrap()
        .expect("acquire 810_001");
    h.release_in_flight_superweapon_best_effort(810_001, tok);
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while h.view().has_in_flight_superweapons() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("best-effort release clears SystemView");

    // Verify TrySendError::Full fallback spawns async send when Tokio runtime is current.
    let (full_tx, mut full_rx) = tokio::sync::mpsc::channel(1);
    full_tx
        .try_send(SystemCommand::ClearEwarState {
            reply: tokio::sync::oneshot::channel().0,
        })
        .unwrap();
    let mut full_h = h.clone();
    full_h.cmd_tx = full_tx;
    full_h.release_in_flight_superweapon_best_effort(810_002, 99);
    assert!(matches!(full_rx.recv().await.unwrap(), SystemCommand::ClearEwarState { .. }));
    assert!(matches!(
        tokio::time::timeout(std::time::Duration::from_secs(2), full_rx.recv())
            .await
            .unwrap()
            .unwrap(),
        SystemCommand::ReleaseInFlightSuperweapon {
            ship_id: 810_002,
            token: 99,
            reply: None
        }
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finalize_post_unlock_ops_flushes_remote_assistance_and_worker_thread_stops_cleanly() {
    use crate::system_actor::post_unlock::{
        DeferredDeactivationHookOp, PostUnlockIntent, PostUnlockOps,
    };
    let (reg, db, _sde) = test_registry_with_db();
    let jita = 30_000_142_u32;
    let (src_ship, tgt_a, tgt_b, tgt_c) = (830_001_i64, 830_002_i64, 830_003_i64, 830_004_i64);
    let (mod_direct, mod_hook, mod_worker) = (730_001_i64, 730_002_i64, 730_003_i64);
    seed_ships_in_db(&db, jita, &[src_ship, tgt_a, tgt_b, tgt_c]);
    let h = reg.get_or_spawn(jita);

    // 1. `finalize_post_unlock_ops_deactivations_in_actor` must flush `remote_assistance`
    // in-actor (`mutated_actor = true`) and populate `ewar_snap.remote_assistance_affected_ships`.
    h.upsert_remote_assistance_sync(tgt_a, ra_entry(src_ship, mod_direct, 25.0))
        .unwrap();
    let raw_noop: crate::system_actor::ModuleDeactivationHook = Arc::new(|_, _, _| {});
    let post_noop: crate::system_actor::ModuleDeactivationPostUnlockHook = Arc::new(|_, _, _, _| {});
    let cmd_w = h.cmd_tx.downgrade();
    let gate = Arc::clone(&h.cooldown_persist_gate);
    let (mutated, promoted_affected) = h
        .test_with_actor_state_mut_async(move |st| {
            let mut ops = PostUnlockOps::default();
            ops.push(PostUnlockIntent::DeactivationHook(DeferredDeactivationHookOp {
                solar_system_id: jita,
                char_id: Some(90_000_001),
                fallback_owner_id: Some(90_000_001),
                cycle: ActiveModuleCycle {
                    ship_id: src_ship,
                    owner_char_id: Some(90_000_001),
                    module_id: mod_direct,
                    module_type_id: 1964,
                    ..Default::default()
                },
            }));
            let mutated = finalize_post_unlock_ops_deactivations_in_actor(
                jita,
                st,
                &mut ops,
                Some(Arc::clone(&raw_noop)),
                Some((raw_noop, post_noop)),
                &gate,
                Some(&cmd_w),
                1.0,
            );
            let affected = ops
                .intents
                .into_iter()
                .find_map(|intent| match intent {
                    PostUnlockIntent::CooldownDeactivation(op) => {
                        Some(op.ewar_snap.remote_assistance_affected_ships)
                    }
                    _ => None,
                })
                .expect("DeactivationHook promoted to CooldownDeactivation");
            (mutated, affected)
        })
        .await;
    assert!(mutated, "remote_assistance flush alone must mark actor mutated");
    assert_eq!(promoted_affected, vec![tgt_a]);
    assert!(h.view().remote_assistance_for(tgt_a).is_none());

    // 2. While `ShutdownActor` (`stop_system`) waits to join `post_unlock_worker`, calling
    // `remove_remote_assistance_by_module_sync` and `flush_module_ewar_sync` from
    // `post_unlock_worker` must route through `worker_cb_tx` on the actor task without a
    // 5s `ACTOR_CMD_TIMEOUT` deadlock or direct-lock `SystemView` race, and fail closed
    // once the actor stops.
    let mod_worker_flush = 730_004_i64;
    h.upsert_remote_assistance_sync(tgt_b, ra_entry(src_ship, mod_hook, 25.0))
        .unwrap();
    h.upsert_remote_assistance_sync(tgt_c, ra_entry(src_ship, mod_worker, 30.0))
        .unwrap();
    h.upsert_remote_assistance_sync(tgt_a, ra_entry(src_ship, mod_worker_flush, 20.0))
        .unwrap();
    h.add_module_cycle(ActiveModuleCycle {
        ship_id: src_ship,
        owner_char_id: Some(90_000_001),
        module_id: mod_hook,
        module_type_id: 1964,
        duration_s: 10.0,
        ..Default::default()
    })
    .await
    .unwrap();

    let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(release_rx));
    let (obs_tx, obs_rx) = std::sync::mpsc::channel();
    let h_hook = h.clone();
    let raw_hook: crate::system_actor::ModuleDeactivationHook = Arc::new(|_, _, _| {});
    let post_hook: crate::system_actor::ModuleDeactivationPostUnlockHook = Arc::new(move |_, _, cycle, ewar_snap| {
        if cycle.module_id != mod_hook {
            return;
        }
        let _ = entered_tx.send(());
        let _ = release_rx.lock().unwrap().recv();
        let on_worker = h_hook.is_on_post_unlock_worker_thread();
        let pre_flushed_view_clear = h_hook.view().remote_assistance_for(tgt_b).is_none();
        let worker_removed = h_hook
            .remove_remote_assistance_by_module_sync(src_ship, mod_worker)
            .expect("worker thread callback removal must succeed during ShutdownActor");
        let worker_flushed = h_hook
            .flush_module_ewar_sync(src_ship, mod_worker_flush, false)
            .expect("worker thread callback flush_module_ewar_sync must succeed during ShutdownActor");
        let _ = obs_tx.send((
            ewar_snap.remote_assistance_affected_ships,
            pre_flushed_view_clear,
            on_worker,
            worker_removed,
            worker_flushed.remote_assistance_affected_ships,
        ));
    });
    *h.module_deactivation_hook.write().unwrap() = Some(Arc::clone(&raw_hook));
    *h.module_deactivation_post_unlock_hook.write().unwrap() = Some((raw_hook, post_hook));

    h.cmd_tx
        .try_send(SystemCommand::StopNonWarpModuleCycles {
            ship_id: src_ship,
            reply: tokio::sync::oneshot::channel().0,
        })
        .unwrap();
    tokio::task::spawn_blocking(move || {
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("post_unlock_worker entered post_hook")
    })
    .await
    .unwrap();

    let stop_fut = tokio::spawn({
        let reg = Arc::clone(&reg);
        async move { reg.stop_system(jita).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    release_tx.send(()).unwrap();

    let stopped = tokio::time::timeout(std::time::Duration::from_secs(2), stop_fut)
        .await
        .expect("stop_system must drain post_unlock_worker without deadlock")
        .unwrap();
    assert!(stopped);

    let (
        pre_flushed_affected,
        pre_flushed_view_clear,
        on_worker,
        worker_removed,
        worker_flushed_ra,
    ) = obs_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("post_hook observations");
    assert_eq!(pre_flushed_affected, vec![tgt_b]);
    assert!(pre_flushed_view_clear);
    assert!(on_worker);
    assert_eq!(worker_removed, vec![tgt_c]);
    assert_eq!(worker_flushed_ra, vec![tgt_a]);
    assert!(h.view().remote_assistance_for(tgt_c).is_none());
    assert!(h.view().remote_assistance_for(tgt_a).is_none());
    assert!(
        h.dispatch_worker_ewar_sync(
            crate::system_actor::post_unlock::WorkerEwarSyncOp::RemoveRemoteAssistanceByModule {
                source_ship_id: src_ship,
                source_module_id: mod_worker,
            }
        )
        .is_err(),
        "worker_cb_tx path must fail closed after actor stops"
    );
}

#[tokio::test]
async fn advance_sim_elapsed_secs_rebases_live_tidi_cooldowns_reloads_and_launcher_stamps() {
    let jita = 30_000_142_u32;
    let key = (550_001_i64, 650_001_i64, 11_370_u32);
    let reload_mod_id = 650_002_i64;
    let launcher_mod_id = 650_003_i64;
    let probe_id = 750_001_i64;
    let (reg, _db, clock) = test_tidi_reg(1_750_300_000, Some((jita, 0.25)));

    let h = reg.get_or_spawn(jita);
    step_n(&h, 40).await;
    assert!((h.sim_elapsed_secs() - 10.0).abs() < 1e-6);

    h.record_module_cooldown(
        key.0,
        key.1,
        key.2,
        clock.now_unix_secs() as f64,
        20.0,
        0.25,
        true,
    )
    .await
    .unwrap();
    h.record_module_reload_sim_deadlines_sync(vec![reload_mod_id], 10.0, 18.0)
        .unwrap();
    h.record_interdiction_probe_launch(
        launcher_mod_id,
        crate::services::tactical_module_mechanics::LauncherFireStamp {
            fired_unix: clock.now_unix_secs(),
            fired_tick: 40,
            fired_sim_s: 10.0,
        },
        crate::services::tactical_module_mechanics::ActiveInterdictionProbe {
            probe_id,
            probe_type_id: 22_778,
            solar_system_id: jita,
            remaining_s: 60.0,
            is_wubble: false,
        },
        None,
    )
    .await
    .unwrap();

    reg.set_persisted_system_sim_time_s(jita, 50.0);
    assert!((h.sim_elapsed_secs() - 50.0).abs() < 1e-6);

    let cd = h
        .module_reactivation_cooldown(&key)
        .expect("live cooldown retained after sim jump");
    assert!((cd.recorded_sys_sim_s - 50.0).abs() < 1e-6);
    let rem = remaining_cooldown_secs_with_tidi(
        &cd,
        clock.now_unix_secs() as f64,
        Some(jita),
        h.sim_elapsed_secs(),
        0.25,
        true,
    );
    assert!(
        (rem - 20.0).abs() < 1e-6,
        "sim jump must preserve remaining TiDi cooldown 20.0s, got {rem}"
    );
    let (dl_sys, dl_start, dl_end) = reg
        .check_module_reload_sim_deadline(reload_mod_id)
        .expect("reload deadline retained");
    assert_eq!(dl_sys, jita);
    assert!((dl_start - 50.0).abs() < 1e-6);
    assert!((dl_end - 58.0).abs() < 1e-6);
    let stamp = h
        .view()
        .tactical
        .launcher_last_fire
        .get(&launcher_mod_id)
        .copied()
        .expect("launcher stamp retained");
    assert!((stamp.fired_sim_s - 50.0).abs() < 1e-6);
}
