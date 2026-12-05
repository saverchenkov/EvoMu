//! Deterministic unit tests (`T1`–`T6`) for actor-owned NPC runtime partitions
//! (`#1541` Track G3s-N2b, zero sleeps, zero new statics/thread-locals).

#![forbid(unsafe_code)]

use super::super::*;
use crate::system_actor::npc_tactical_state_types::{
    EncounterWaveDirector, ExtendedNpcEntity, ExtendedNpcWeaponRuntime, NpcCombatProfile,
    SystemNpcRuntime,
};
use crate::router::ServerContext;
use eve_db::clock::VirtualServerClock;
use eve_db::{InventoryFlag, InventoryItemRecord, IskCents, WorldRepository};
use eve_destiny::{Ball, CombatState, DamageVector, MovementMode, SlimItemMeta};
use eve_sde::{InvType, SdeRegistry};
use glam::DVec3;

fn make_test_npc_entity(
    ball_id: i64,
    type_id: u32,
    solar_system_id: u32,
    archetype: &str,
) -> ExtendedNpcEntity {
    ExtendedNpcEntity {
        ball_id,
        type_id,
        faction_id: 500_027,
        archetype: archetype.to_string(),
        solar_system_id,
        spawn_group_id: 1,
        target_id: None,
        aggression_threat: HashMap::new(),
        threat_table: HashMap::new(),
        bounty_isk: 0.0,
        optimal_range: 15_000.0,
        orbit_range: 10_000.0,
        damage_vector: DamageVector::default(),
        entropic_cycles: 0,
        drifter_overshield_hp: 0.0,
        drifter_doomsday_fired: false,
        web_speed_factor: 0.0,
        web_range: 0.0,
        scram_strength: 0.0,
        scram_range: 0.0,
        neut_amount: 0.0,
        ecm_jammed: false,
        remote_shield_rep: 0.0,
        remote_armor_rep: 0.0,
        remote_rep_range: 0.0,
        tag_drop_type_id: None,
        spawn_position: DVec3::ZERO,
        sleeper_wh_class: 0,
        custom_cargo_loot: None,
    }
}

fn insert_extended_npc(ctx: &ServerContext, solar_system_id: u32, mut entity: ExtendedNpcEntity) {
    entity.solar_system_id = solar_system_id;
    ctx.systems
        .mutate_npc_runtime_for_system_sync(solar_system_id, move |part| {
            part.insert_npc_entity(solar_system_id, entity);
        });
}

fn mutate_extended_npc<R: Send + 'static>(
    ctx: &ServerContext,
    solar_system_id: u32,
    ball_id: i64,
    f: impl FnOnce(&mut ExtendedNpcEntity) -> R + Send + 'static,
) -> Option<R> {
    ctx.systems
        .mutate_npc_runtime_for_system_sync(solar_system_id, move |part| {
            part.npc_entities.get_mut(&ball_id).map(f)
        })
}

fn remove_extended_npc(
    ctx: &ServerContext,
    solar_system_id: u32,
    ball_id: i64,
) -> Option<ExtendedNpcEntity> {
    ctx.systems
        .mutate_npc_runtime_for_system_sync(solar_system_id, move |part| {
            part.remove_npc_entity(ball_id)
        })
}

fn retain_extended_npcs_in_system(
    ctx: &ServerContext,
    solar_system_id: u32,
    keep: impl FnMut(&i64, &mut ExtendedNpcEntity) -> bool + Send + 'static,
) -> Vec<i64> {
    ctx.systems
        .mutate_npc_runtime_for_system_sync(solar_system_id, move |part| {
            part.retain_npc_entities(keep)
        })
}

fn commit_extended_npc_ai_step(
    ctx: &ServerContext,
    solar_system_id: u32,
    removed_ids: &[i64],
    updated: impl IntoIterator<Item = (i64, ExtendedNpcEntity)>,
) {
    let removed = removed_ids.to_vec();
    let updated_batch: Vec<(i64, ExtendedNpcEntity)> = updated.into_iter().collect();
    ctx.systems
        .mutate_npc_runtime_for_system_sync(solar_system_id, move |part| {
            let _ = part.remove_npc_entities(removed);
            for (nid, mut npc) in updated_batch {
                npc.solar_system_id = solar_system_id;
                if part.npc_entities.contains_key(&nid) {
                    part.npc_entities.insert(nid, npc);
                }
            }
        });
}

fn store_extended_npc_weapon_runtime(
    ctx: &ServerContext,
    solar_system_id: u32,
    ball_id: i64,
    runtime: ExtendedNpcWeaponRuntime,
) {
    ctx.systems
        .mutate_npc_runtime_for_system_sync(solar_system_id, move |part| {
            part.extended_npc_weapon_runtime.insert(ball_id, runtime);
        });
}

fn enable_behavior_debugging(ctx: &ServerContext, solar_system_id: u32, npc_ball_id: i64) {
    ctx.systems
        .mutate_npc_runtime_for_system_sync(solar_system_id, move |part| {
            part.behavior_debugging_active.insert(npc_ball_id);
        });
}
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

const SYS_A: SolarSystemId = 30_000_142;
const SYS_B: SolarSystemId = 30_000_144;

#[derive(Default)]
struct TestGate {
    state: Mutex<(bool, bool)>,
    cvar: Condvar,
}

impl TestGate {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn enter_and_wait(&self) {
        let mut g = self.state.lock().unwrap();
        g.0 = true;
        self.cvar.notify_all();
        while !g.1 {
            g = self.cvar.wait(g).unwrap();
        }
    }

    fn wait_until_entered(&self) {
        let mut g = self.state.lock().unwrap();
        while !g.0 {
            g = self.cvar.wait(g).unwrap();
        }
    }

    fn release(&self) {
        let mut g = self.state.lock().unwrap();
        g.1 = true;
        self.cvar.notify_all();
    }
}

struct GateRelease(Arc<TestGate>);

impl Drop for GateRelease {
    fn drop(&mut self) {
        self.0.release();
    }
}

fn new_test_registry() -> Arc<SystemRegistry> {
    Arc::new(SystemRegistry::with_sde_and_db(
        Arc::new(SdeRegistry::with_canonical_seed()),
        Arc::new(WorldRepository::new_empty()),
    ))
}

fn make_test_encounter(encounter_id: u32, sys_id: u32, trigger_ball_id: i64) -> EncounterWaveDirector {
    EncounterWaveDirector {
        encounter_id,
        solar_system_id: sys_id,
        current_wave: 1,
        max_waves: 2,
        trigger_ball_id,
        npc_type_id: 10_001,
        active_wave_ball_ids: vec![trigger_ball_id],
        completed: false,
        wave_npc_types: vec![vec![10_001], vec![10_002]],
        origin_position: DVec3::new(1_000.0, 0.0, 0.0),
        next_wave_pending: false,
    }
}

fn make_test_weapon_runtime(npc_type_id: u32, turret_cooldown_s: f64) -> ExtendedNpcWeaponRuntime {
    ExtendedNpcWeaponRuntime {
        npc_type_id,
        profile: NpcCombatProfile {
            bounty_isk: 25_000.0,
            max_velocity: 250.0,
            cruise_velocity: 150.0,
            orbit_range: 7_500.0,
            engagement_optimal_range: 12_000.0,
            total_nominal_dps: 40.0,
            nominal_damage_vector: DamageVector::default(),
            turret: None,
            missile: None,
            is_synthetic_fallback: true,
        },
        uses_synthetic_legacy: true,
        baseline_damage_vector: DamageVector::default(),
        baseline_optimal_range: 12_000.0,
        turret_cooldown_s,
        missile_cooldown_s: 0.0,
    }
}

fn make_npc_inv_type(type_id: u32, bounty_isk: f64) -> InvType {
    InvType {
        type_id,
        group_id: 550,
        category_id: 11,
        name: format!("NpcRuntimeTest-{type_id}"),
        mass: 50_000.0,
        volume: 5_000.0,
        capacity: 500.0,
        portion_size: 1,
        radius: 50.0,
        base_price: 0.0,
        published: true,
        market_group_id: None,
        race_id: Some(1),
        faction_id: Some(500_010),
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
        default_attributes: [(eve_sde::attr_ids::ENTITY_KILL_BOUNTY, bounty_isk)]
            .into_iter()
            .collect(),
    }
}

fn make_test_ball(id: i64, type_id: u32, position: DVec3) -> Ball {
    Ball {
        id,
        type_id,
        position,
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 1.0,
        mass: 1_000_000.0,
        radius: 50.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t1_cold_to_live_adopt_and_live_to_cold_park_round_trip() {
    let reg = new_test_registry();
    let ent_1 = make_test_npc_entity(910_001, 10_001, SYS_A, "Pirate");
    let ent_destroyed = make_test_npc_entity(910_002, 10_002, SYS_A, "Drifter");
    let enc_1 = make_test_encounter(7101, SYS_A, 910_001);
    let wrt_1 = make_test_weapon_runtime(10_001, 2.5);

    // Seed all six SystemNpcRuntime parts while SYS_A is Cold.
    {
        let (e1, ed, enc, wrt) = (ent_1.clone(), ent_destroyed.clone(), enc_1.clone(), wrt_1.clone());
        reg.mutate_npc_runtime_for_system_sync(SYS_A, move |part| {
            part.npc_entities.insert(e1.ball_id, e1);
            part.encounter_waves.insert(enc.encounter_id, enc);
            part.behavior_debugging_active.insert(910_001);
            part.destroyed_npc_cache.insert(ed.ball_id, ed);
            part.npc_scrambled_ships.insert(910_003);
            part.extended_npc_weapon_runtime.insert(910_001, wrt);
        });
    }
    assert_eq!(reg.system_lifecycle_state(SYS_A), SystemLifecycleState::Cold);

    // Wake SYS_A -> handle.view().npc_runtime immediately exposes all six parts before any step.
    let h1 = reg
        .wake_for_session_arrival_async(SYS_A, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake SYS_A first time");
    {
        let rt = &h1.view().npc_runtime;
        assert_eq!(rt.npc_entities.get(&910_001), Some(&ent_1));
        assert_eq!(rt.encounter_waves.get(&7101), Some(&enc_1));
        assert!(rt.behavior_debugging_active.contains(&910_001));
        assert_eq!(rt.destroyed_npc_cache.get(&910_002), Some(&ent_destroyed));
        assert!(rt.npc_scrambled_ships.contains(&910_003));
        assert_eq!(
            rt.extended_npc_weapon_runtime.get(&910_001).map(|w| w.turret_cooldown_s),
            Some(2.5)
        );
    }

    // Mutate live -> immediately visible in handle.view().npc_runtime.
    let ent_live = make_test_npc_entity(910_005, 10_005, SYS_A, "Sleeper");
    {
        let el = ent_live.clone();
        reg.mutate_npc_runtime_for_system_sync(SYS_A, move |part| {
            part.npc_entities.get_mut(&910_001).unwrap().bounty_isk = 88_888.0;
            part.npc_entities.insert(el.ball_id, el);
            part.npc_scrambled_ships.insert(910_004);
        });
    }
    {
        let rt = &h1.view().npc_runtime;
        assert_eq!(rt.npc_entities[&910_001].bounty_isk, 88_888.0);
        assert_eq!(rt.npc_entities.get(&910_005), Some(&ent_live));
        assert!(rt.npc_scrambled_ships.contains(&910_004));
    }

    // Stop SYS_A -> parked in Cold store with live mutations preserved and zero data loss.
    drop(h1);
    assert!(reg.stop_system(SYS_A).await);
    assert_eq!(reg.system_lifecycle_state(SYS_A), SystemLifecycleState::Cold);

    reg.read_npc_runtime_for_system_with(SYS_A, |rt| {
        assert_eq!(rt.npc_entities[&910_001].bounty_isk, 88_888.0);
        assert_eq!(rt.npc_entities.get(&910_005), Some(&ent_live));
        assert_eq!(rt.encounter_waves.get(&7101), Some(&enc_1));
        assert!(rt.behavior_debugging_active.contains(&910_001));
        assert_eq!(rt.destroyed_npc_cache.get(&910_002), Some(&ent_destroyed));
        assert!(rt.npc_scrambled_ships.contains(&910_003));
        assert!(rt.npc_scrambled_ships.contains(&910_004));
        assert_eq!(
            rt.extended_npc_weapon_runtime.get(&910_001).map(|w| w.turret_cooldown_s),
            Some(2.5)
        );
    });
    assert_eq!(reg.system_lifecycle_state(SYS_A), SystemLifecycleState::Cold);

    // Wake SYS_A a second time -> re-adoption exposes all six parts + live mutations immediately.
    let h2 = reg
        .wake_for_session_arrival_async(SYS_A, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake SYS_A second time");
    {
        let rt = &h2.view().npc_runtime;
        assert_eq!(rt.npc_entities[&910_001].bounty_isk, 88_888.0);
        assert_eq!(rt.npc_entities.get(&910_005), Some(&ent_live));
        assert_eq!(rt.encounter_waves.get(&7101), Some(&enc_1));
        assert!(rt.behavior_debugging_active.contains(&910_001));
        assert_eq!(rt.destroyed_npc_cache.get(&910_002), Some(&ent_destroyed));
        assert!(rt.npc_scrambled_ships.contains(&910_003));
        assert!(rt.npc_scrambled_ships.contains(&910_004));
        assert_eq!(
            rt.extended_npc_weapon_runtime.get(&910_001).map(|w| w.turret_cooldown_s),
            Some(2.5)
        );
    }

    drop(h2);
    assert!(reg.stop_system(SYS_A).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t2_read_your_writes_on_live_actor() {
    let ctx = ServerContext::with_sde_and_repository(
        Arc::new(SdeRegistry::with_canonical_seed()),
        Arc::new(WorldRepository::new_empty()),
    );
    let h = ctx
        .systems
        .wake_for_gm_command_async(SYS_A, "t2_ryw")
        .await
        .expect("wake SYS_A");

    // 1. insert_extended_npc -> immediately visible in handle.view().npc_runtime.
    let ent1 = make_test_npc_entity(920_001, 10_001, SYS_A, "Pirate");
    let ent2 = make_test_npc_entity(920_002, 10_002, SYS_A, "Pirate");
    insert_extended_npc(&ctx, SYS_A, ent1.clone());
    insert_extended_npc(&ctx, SYS_A, ent2.clone());
    assert_eq!(h.view().npc_runtime.npc_entities.get(&920_001), Some(&ent1));
    assert_eq!(h.view().npc_runtime.npc_entities.get(&920_002), Some(&ent2));

    // 2. mutate_extended_npc -> immediately visible before any step.
    assert!(mutate_extended_npc(&ctx, SYS_A, 920_001, |npc| {
        npc.bounty_isk = 77_777.0;
    })
    .is_some());
    assert_eq!(h.view().npc_runtime.npc_entities[&920_001].bounty_isk, 77_777.0);

    // 3. Weapon runtime update -> immediately visible before any step.
    store_extended_npc_weapon_runtime(&ctx, SYS_A, 920_001, make_test_weapon_runtime(10_001, 4.5));
    assert_eq!(
        h.view()
            .npc_runtime
            .extended_npc_weapon_runtime
            .get(&920_001)
            .map(|w| w.turret_cooldown_s),
        Some(4.5)
    );

    // 4. commit_extended_npc_ai_step -> removes 920_002 and updates 920_001 immediately.
    let mut updated_ent1 = ent1.clone();
    updated_ent1.bounty_isk = 77_777.0;
    updated_ent1.entropic_cycles = 3;
    commit_extended_npc_ai_step(
        &ctx,
        SYS_A,
        &[920_002],
        std::iter::once((920_001, updated_ent1.clone())),
    );
    assert!(!h.view().npc_runtime.npc_entities.contains_key(&920_002));
    assert_eq!(h.view().npc_runtime.npc_entities[&920_001].entropic_cycles, 3);

    // 5. Non-NPC step preserves Arc pointer identity (O(1) Arc::clone, zero deep clone).
    let arc_before = Arc::clone(&h.view().npc_runtime);
    let _ = h.step_manual(0.1).await;
    let arc_after = Arc::clone(&h.view().npc_runtime);
    assert!(
        Arc::ptr_eq(&arc_before, &arc_after),
        "non-NPC step must preserve Arc<SystemNpcRuntime> pointer via O(1) Arc::clone"
    );

    // 6. Debugging toggle (enable + remove_behavior_debugging_any_system_sync) -> immediately visible.
    enable_behavior_debugging(&ctx, SYS_A, 920_001);
    assert!(h.view().npc_runtime.behavior_debugging_active.contains(&920_001));
    assert!(!ctx
        .systems
        .remove_behavior_debugging_any_system_sync(920_001, Some(SYS_A)));
    assert!(!h.view().npc_runtime.behavior_debugging_active.contains(&920_001));

    // 7. remove_extended_npc -> removes entity + weapon runtime immediately.
    assert!(remove_extended_npc(&ctx, SYS_A, 920_001).is_some());
    assert!(!h.view().npc_runtime.npc_entities.contains_key(&920_001));
    assert!(!h
        .view()
        .npc_runtime
        .extended_npc_weapon_runtime
        .contains_key(&920_001));

    drop(h);
    assert!(ctx.systems.stop_system(SYS_A).await);
}

#[test]
fn t3_zero_cold_wakes_on_all_npc_runtime_ops() {
    let reg = new_test_registry();
    let assert_both_cold = |stage: &str| {
        assert_eq!(
            reg.system_lifecycle_state(SYS_A),
            SystemLifecycleState::Cold,
            "{stage}: SYS_A must remain Cold"
        );
        assert_eq!(
            reg.system_lifecycle_state(SYS_B),
            SystemLifecycleState::Cold,
            "{stage}: SYS_B must remain Cold"
        );
    };

    // Reads on empty Cold systems.
    assert!(reg.snapshot_npc_runtime_for_system(SYS_A).is_empty());
    assert!(reg.read_npc_runtime_for_system_with(SYS_B, SystemNpcRuntime::is_empty));
    assert_both_cold("empty reads");

    // Cold mutations + empty-partition pruning (including panic safety).
    let ent_a = make_test_npc_entity(930_001, 10_001, SYS_A, "Pirate");
    {
        let ea = ent_a.clone();
        reg.mutate_npc_runtime_for_system_sync(SYS_A, move |part| {
            part.npc_entities.insert(ea.ball_id, ea);
            part.behavior_debugging_active.insert(930_001);
        });
    }
    let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = reg.try_mutate_npc_runtime_for_system_sync(SYS_B, |_part| {
            panic!("intentional panic to verify PruneEmptyColdNpcPartitionGuard");
        });
    }));
    assert!(panic_res.is_err());
    assert!(!reg.has_npc_runtime_partition(SYS_B));
    assert_both_cold("cold mutations and panic prune");

    // find_npc_system_id, mutate_npc_any_system_sync, visit_all_npc_runtime_partitions.
    assert_eq!(reg.find_npc_system_id(930_001), Some(SYS_A));
    assert_eq!(reg.find_npc_system_id(999_999), None);
    assert_eq!(
        reg.mutate_npc_any_system_sync(930_001, |npc| {
            npc.bounty_isk = 42_000.0;
            npc.solar_system_id
        }),
        Some(SYS_A)
    );
    let mut visited = Vec::new();
    reg.visit_all_npc_runtime_partitions(|sid, part| {
        visited.push((sid, part.npc_entities.len()));
    });
    assert_eq!(visited, vec![(SYS_A, 1)]);
    assert_both_cold("find/mutate_any/visit_all");

    // remove_behavior_debugging_any_system_sync & remove_npc_any_system_sync.
    assert!(!reg.remove_behavior_debugging_any_system_sync(930_001, Some(SYS_A)));
    assert!(reg.remove_npc_any_system_sync(930_001).is_some());
    assert!(!reg.has_npc_runtime_partition(SYS_A));
    assert_both_cold("remove_behavior_debugging & remove_npc_any");

    // replace_all_npc_runtime_sync & clear_all_npc_runtime_sync.
    let mut part_b = SystemNpcRuntime::default();
    let ent_b = make_test_npc_entity(930_002, 10_002, SYS_B, "Sleeper");
    part_b.npc_entities.insert(ent_b.ball_id, ent_b);
    reg.replace_all_npc_runtime_sync([(SYS_B, part_b)]);
    assert_eq!(reg.find_npc_system_id(930_002), Some(SYS_B));
    assert_both_cold("replace_all_npc_runtime_sync");

    reg.clear_all_npc_runtime_sync();
    assert_eq!(reg.npc_runtime_partition_count(), 0);
    assert_both_cold("clear_all_npc_runtime_sync");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t4_loader_thread_loading_and_publishing_no_self_deadlock_and_concurrent_wait() {
    const NPC_SEEDED: i64 = 940_001;
    const NPC_POST_COMMIT: i64 = 940_002;
    const NPC_CONCURRENT: i64 = 940_003;

    struct NpcRuntimeActivationProvider {
        target_sys: SolarSystemId,
        post_commit_ran: Arc<AtomicBool>,
    }

    impl SystemContentProvider for NpcRuntimeActivationProvider {
        fn name(&self) -> &'static str {
            "t4_npc_runtime_activation_provider"
        }

        fn seed(&self, ctx: &mut SystemContentSeedContext<'_>) -> Result<(), String> {
            if ctx.solar_system_id != self.target_sys {
                return Ok(());
            }
            let sys_id = ctx.solar_system_id;
            let seeded = make_test_npc_entity(NPC_SEEDED, 10_001, sys_id, "Pirate");
            ctx.registry
                .mutate_npc_runtime_for_system_sync(sys_id, move |part| {
                    part.npc_entities.insert(seeded.ball_id, seeded);
                });
            let saw_seeded = ctx
                .registry
                .read_npc_runtime_for_system_with(sys_id, |part| {
                    part.npc_entities.contains_key(&NPC_SEEDED)
                });
            if !saw_seeded {
                return Err("seed() read did not see seeded NPC".into());
            }
            // Cross-system visit on the loader thread during Loading must not self-deadlock.
            let mut visited_seeded = false;
            ctx.registry.visit_all_npc_runtime_partitions(|sid, part| {
                if sid == sys_id && part.npc_entities.contains_key(&NPC_SEEDED) {
                    visited_seeded = true;
                }
            });
            if !visited_seeded {
                return Err("visit_all_npc_runtime_partitions on loader thread missed seeded NPC".into());
            }

            let post_commit_flag = Arc::clone(&self.post_commit_ran);
            ctx.stage_post_commit_with_handle(move |_handle, registry| {
                // During Publishing, loader thread reads seeded NPC and mutates NPC runtime without self-deadlocking.
                assert!(registry.read_npc_runtime_for_system_with(sys_id, |part| {
                    part.npc_entities.contains_key(&NPC_SEEDED)
                }));
                assert_eq!(registry.find_npc_system_id(NPC_SEEDED), Some(sys_id));
                let post_ent = make_test_npc_entity(NPC_POST_COMMIT, 10_002, sys_id, "Drifter");
                registry.mutate_npc_runtime_for_system_sync(sys_id, move |part| {
                    part.npc_entities.insert(post_ent.ball_id, post_ent);
                });
                post_commit_flag.store(true, Ordering::Release);
            });
            Ok(())
        }
    }

    let reg = new_test_registry();
    let post_commit_ran = Arc::new(AtomicBool::new(false));
    reg.register_content_provider(Arc::new(NpcRuntimeActivationProvider {
        target_sys: SYS_A,
        post_commit_ran: Arc::clone(&post_commit_ran),
    }))
    .expect("register activation provider");

    // Pause loader thread during Loading right before Publishing via before_publish_hook.
    let pre_pub_gate = TestGate::new();
    let pre_pub_hook = Arc::clone(&pre_pub_gate);
    let hook_rel = GateRelease(Arc::clone(&pre_pub_gate));
    reg.set_before_publish_hook_for_test(Some(Arc::new(move |sys_id, _| {
        if sys_id == SYS_A {
            pre_pub_hook.enter_and_wait();
        }
    })));

    let reg_wake = Arc::clone(&reg);
    let wake_task = tokio::task::spawn_blocking(move || {
        reg_wake.wake_for_session_arrival(SYS_A, SessionArrivalWakeReason::Undock)
    });

    let wait_entered = Arc::clone(&pre_pub_gate);
    tokio::task::spawn_blocking(move || wait_entered.wait_until_entered())
        .await
        .unwrap();

    // Non-owner thread sees WaitGate while Loading is paused on the loader thread.
    assert!(matches!(
        reg.probe_system_cold_or_live_for_probes(SYS_A),
        lifecycle_sm::ProbeColdOrLive::WaitGate(_)
    ));

    // Spawn second thread mutating SYS_A during Loading; it waits cleanly on Loading gate and applies after Live publish.
    let (mutator_started_tx, mutator_started_rx) = tokio::sync::oneshot::channel();
    let mutator_done = Arc::new(AtomicBool::new(false));
    let mutator_done_bg = Arc::clone(&mutator_done);
    let reg_mut = Arc::clone(&reg);
    let mutator_task = tokio::task::spawn_blocking(move || {
        let _ = mutator_started_tx.send(());
        let concurrent_ent = make_test_npc_entity(NPC_CONCURRENT, 10_003, SYS_A, "Sleeper");
        let observed = reg_mut.mutate_npc_runtime_for_system_sync(SYS_A, move |part| {
            let saw_seeded = part.npc_entities.contains_key(&NPC_SEEDED);
            let saw_post_commit = part.npc_entities.contains_key(&NPC_POST_COMMIT);
            part.npc_entities.insert(concurrent_ent.ball_id, concurrent_ent);
            (saw_seeded, saw_post_commit)
        });
        mutator_done_bg.store(true, Ordering::Release);
        observed
    });
    mutator_started_rx.await.unwrap();
    assert!(
        !mutator_done.load(Ordering::Acquire),
        "non-owner mutator must wait on Loading gate until publish completes"
    );

    // Release loader thread to finish Publishing -> Live.
    drop(hook_rel);
    reg.set_before_publish_hook_for_test(None);

    let handle = wake_task.await.unwrap().expect("wake succeeds without self-deadlock");
    let (saw_seeded, saw_post_commit) = mutator_task.await.unwrap();

    assert!(post_commit_ran.load(Ordering::Acquire));
    assert!(
        saw_seeded && saw_post_commit,
        "concurrent mutator must execute after Live publish and see both seed() and stage_post_commit_with_handle NPCs"
    );
    {
        let rt = &handle.view().npc_runtime;
        assert!(rt.npc_entities.contains_key(&NPC_SEEDED));
        assert!(rt.npc_entities.contains_key(&NPC_POST_COMMIT));
        assert!(rt.npc_entities.contains_key(&NPC_CONCURRENT));
    }

    drop(handle);
    assert!(reg.stop_system(SYS_A).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t5_bulk_replacement_and_closed_publish_and_late_shutdown_recovery() {
    let reg = new_test_registry();

    // Part A: Live + Cold bulk replacement updates both and never resurrects replaced entries on step or stop.
    let h_a = reg
        .wake_for_session_arrival_async(SYS_A, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake SYS_A");
    reg.mutate_npc_runtime_for_system_sync(SYS_A, |part| {
        let old_a = make_test_npc_entity(950_001, 10_001, SYS_A, "Pirate");
        part.npc_entities.insert(old_a.ball_id, old_a);
    });
    reg.mutate_npc_runtime_for_system_sync(SYS_B, |part| {
        let old_b = make_test_npc_entity(950_002, 10_002, SYS_B, "Pirate");
        part.npc_entities.insert(old_b.ball_id, old_b);
    });
    assert_eq!(reg.system_lifecycle_state(SYS_B), SystemLifecycleState::Cold);

    let mut new_part_a = SystemNpcRuntime::default();
    let new_a = make_test_npc_entity(950_011, 10_011, SYS_A, "Sleeper");
    new_part_a.npc_entities.insert(new_a.ball_id, new_a);
    let mut new_part_b = SystemNpcRuntime::default();
    let new_b = make_test_npc_entity(950_012, 10_012, SYS_B, "Drifter");
    new_part_b.npc_entities.insert(new_b.ball_id, new_b);

    reg.replace_all_npc_runtime_sync([(SYS_A, new_part_a), (SYS_B, new_part_b)]);
    assert_eq!(reg.system_lifecycle_state(SYS_B), SystemLifecycleState::Cold);
    assert!(h_a.view().npc_runtime.npc_entities.contains_key(&950_011));
    assert!(!h_a.view().npc_runtime.npc_entities.contains_key(&950_001));
    reg.read_npc_runtime_for_system_with(SYS_B, |part| {
        assert!(part.npc_entities.contains_key(&950_012));
        assert!(!part.npc_entities.contains_key(&950_002));
    });

    // Step live actor -> replaced entry 950_001 must never resurrect.
    let _ = h_a.step_manual(0.1).await;
    assert!(h_a.view().npc_runtime.npc_entities.contains_key(&950_011));
    assert!(!h_a.view().npc_runtime.npc_entities.contains_key(&950_001));

    // Clear all -> live & Cold become empty and stay empty across step + stop.
    reg.clear_all_npc_runtime_sync();
    let _ = h_a.step_manual(0.1).await;
    assert!(h_a.view().npc_runtime.is_empty());
    assert_eq!(reg.system_lifecycle_state(SYS_B), SystemLifecycleState::Cold);
    assert!(!reg.has_npc_runtime_partition(SYS_B));
    drop(h_a);
    assert!(reg.stop_system(SYS_A).await);
    assert!(!reg.has_npc_runtime_partition(SYS_A));

    // Part B: Closed-publish (AwaitingPublish exit after published_live=true) restores Cold NPC runtime cleanly.
    reg.mutate_npc_runtime_for_system_sync(SYS_A, |part| {
        let ent = make_test_npc_entity(950_021, 10_021, SYS_A, "Pirate");
        part.npc_entities.insert(ent.ball_id, ent);
        part.encounter_waves
            .insert(7501, make_test_encounter(7501, SYS_A, 950_021));
    });
    reg.publish_closed_handle_with_mode_for_probe_test(SYS_A, true)
        .await;
    reg.read_npc_runtime_for_system_with(SYS_A, |part| {
        assert!(
            part.npc_entities.contains_key(&950_021),
            "closed publish must restore Cold npc_entities"
        );
        assert!(
            part.encounter_waves.contains_key(&7501),
            "closed publish must restore Cold encounter_waves"
        );
    });
    reg.clear_all_npc_runtime_sync();

    // Part C: Late-shutdown ReplaceNpcRuntime recovery after flush_shutdown_probes + epoch guard (zero sleeps).
    let h_c = reg
        .wake_for_session_arrival_async(SYS_A, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake SYS_A for Part C");
    reg.mutate_npc_runtime_for_system_sync(SYS_A, |part| {
        let ent = make_test_npc_entity(950_031, 10_031, SYS_A, "Pirate");
        part.npc_entities.insert(ent.ball_id, ent);
    });
    let flush_gate = TestGate::new();
    let flush_rel = GateRelease(Arc::clone(&flush_gate));
    let flush_hook = Arc::clone(&flush_gate);
    reg.set_after_shutdown_view_clear_hook_for_test(Some(Arc::new(move |sid| {
        if sid == SYS_A {
            flush_hook.enter_and_wait();
        }
    })));
    let (shut_tx, shut_rx) = tokio::sync::oneshot::channel();
    h_c.cmd_tx
        .send(SystemCommand::ShutdownActor { reply: shut_tx })
        .await
        .unwrap();
    let flush_wait = Arc::clone(&flush_gate);
    tokio::task::spawn_blocking(move || flush_wait.wait_until_entered())
        .await
        .unwrap();

    // Actor has finished flush_shutdown_probes (parked 950_031) and is paused right before cmd_rx.close().
    // Enqueue a current-epoch ReplaceNpcRuntime (must recover into Cold) and a stale-epoch one (must be ignored).
    let new_ep = reg
        .npc_runtime_replace_epoch
        .fetch_add(2, Ordering::AcqRel)
        + 2;
    let mut recovered_part = SystemNpcRuntime::default();
    let recovered_ent = make_test_npc_entity(950_032, 10_032, SYS_A, "Sleeper");
    recovered_part
        .npc_entities
        .insert(recovered_ent.ball_id, recovered_ent);
    let mut stale_part = SystemNpcRuntime::default();
    let stale_ent = make_test_npc_entity(950_033, 10_033, SYS_A, "Drifter");
    stale_part.npc_entities.insert(stale_ent.ball_id, stale_ent);

    let (r1_tx, _r1_rx) = tokio::sync::oneshot::channel();
    let (r2_tx, _r2_rx) = tokio::sync::oneshot::channel();
    h_c.cmd_tx
        .send(SystemCommand::ReplaceNpcRuntime {
            state: Arc::new(recovered_part),
            epoch: new_ep,
            recover_on_late_shutdown: true,
            reply: r1_tx,
        })
        .await
        .unwrap();
    h_c.cmd_tx
        .send(SystemCommand::ReplaceNpcRuntime {
            state: Arc::new(stale_part),
            epoch: new_ep - 1,
            recover_on_late_shutdown: true,
            reply: r2_tx,
        })
        .await
        .unwrap();

    drop(flush_rel);
    let _ = shut_rx.await;
    drop(h_c);
    let _ = reg.stop_system(SYS_A).await;

    reg.read_npc_runtime_for_system_with(SYS_A, |part| {
        assert!(
            part.npc_entities.contains_key(&950_032),
            "late-shutdown ReplaceNpcRuntime at current epoch must recover into Cold store"
        );
        assert!(
            !part.npc_entities.contains_key(&950_031),
            "late-shutdown ReplaceNpcRuntime must replace older parked Cold entry"
        );
        assert!(
            !part.npc_entities.contains_key(&950_033),
            "stale lower-epoch ReplaceNpcRuntime must be ignored by epoch guard"
        );
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t6_converted_r5_combined_sections_on_live_actor() {
    let base_unix = 1_776_100_000_u64;
    let char_id: i64 = 90_099_001;
    let ship_id: i64 = 1_099_001;

    let mut sde = SdeRegistry::with_canonical_seed();
    sde.types
        .insert(500_001, make_npc_inv_type(500_001, 150_000.0));
    let ship_tid = sde
        .types
        .values()
        .find(|t| t.category_id == 6 && t.group_id == 25 && t.capacity > 50.0)
        .map(|t| t.type_id)
        .unwrap_or(587);
    let sde = Arc::new(sde);

    let db = Arc::new(WorldRepository::new_empty());
    db.provision_gm_account("t6_r5_pilot", "pw", char_id, "T6R5Pilot");
    let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db))
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED);
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(base_unix)));
    let now_ft = ctx.now_blueos_filetime_ticks();

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = SYS_A;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
            ch.security_status = 1.0;
            ch.balance = IskCents(0);
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: ship_tid,
                owner_id: char_id,
                location_id: i64::from(SYS_A),
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        let mut cfg = snap
            .seasons_and_campaigns
            .season_configuration
            .clone()
            .unwrap_or_default();
        cfg.season_id = 99;
        cfg.season_name = "Winter Nexus".into();
        let day_ticks = 86_400_i64 * 10_000_000;
        cfg.start_time_ft = now_ft - day_ticks;
        cfg.end_time_ft = now_ft + 7 * day_ticks;
        snap.seasons_and_campaigns.season_configuration = Some(cfg);
    });

    // Wake SYS_A so all five converted R5 call sites execute against a Live system actor.
    let handle = ctx
        .systems
        .wake_for_gm_command_async(SYS_A, "t6_r5_live")
        .await
        .expect("wake SYS_A");

    // R5(a): step_manual lethal turret shot routes destroyed_balls through death_pipeline::on_ball_destroyed_sync on Live actor.
    // Suspend ServerContext's npc_death_hook for R5(a) (restored immediately before R5(b)) so
    // handle_npc_destroyed_in_space_with_ctx does not pre-remove ent_a into destroyed_npc_cache
    // before system_step_hook invokes death_pipeline::on_ball_destroyed_sync's ExtendedNpcEntity cleanup branch.
    let npc_a = 960_001_i64;
    handle
        .spawn_ball_with_meta(
            make_test_ball(ship_id, ship_tid, DVec3::ZERO),
            CombatState::default(),
            SlimItemMeta {
                owner_id: char_id,
                char_id: Some(char_id),
                ..Default::default()
            },
        )
        .await
        .expect("spawn attacker ship ball");
    let ent_a = make_test_npc_entity(npc_a, 500_001, SYS_A, "Pirate");
    insert_extended_npc(&ctx, SYS_A, ent_a);
    store_extended_npc_weapon_runtime(&ctx, SYS_A, npc_a, make_test_weapon_runtime(500_001, 1.5));
    handle
        .spawn_ball_with_meta(
            make_test_ball(npc_a, 500_001, DVec3::new(2_000.0, 0.0, 0.0)),
            CombatState {
                structure_hp: 100.0,
                max_structure_hp: 100.0,
                ..CombatState::default()
            },
            SlimItemMeta::default(),
        )
        .await
        .expect("spawn npc_a ball");
    handle
        .add_module_cycle(ActiveModuleCycle {
            ship_id,
            module_id: 760_001,
            module_type_id: 484,
            owner_char_id: Some(char_id),
            effect_name: "targetAttack".into(),
            target_id: Some(npc_a),
            repeat: 0,
            duration_s: 1.0,
            elapsed_s: 0.99,
            damage_vector: DamageVector::new(50_000.0, 50_000.0, 50_000.0, 50_000.0),
            ..Default::default()
        })
        .await
        .expect("queue lethal turret cycle");
    let saved_npc_death_hook = handle
        .npc_death_hook
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    let step_a_res = handle.step_manual(1.0).await;
    *handle
        .npc_death_hook
        .write()
        .unwrap_or_else(|e| e.into_inner()) = saved_npc_death_hook;
    let _ = step_a_res.expect("step lethal cycle");
    assert!(!handle.view().npc_runtime.npc_entities.contains_key(&npc_a));
    assert!(!handle
        .view()
        .npc_runtime
        .extended_npc_weapon_runtime
        .contains_key(&npc_a));
    assert!(ctx.db.with_snapshot(|s| {
        s.combat_crimewatch_state.is_recently_destroyed_item_id(npc_a)
    }));

    // R5(b): apply_damage_with_attacker invokes npc_death_hook (handle_npc_destroyed_in_space_with_ctx),
    // crediting DB bounty + caching destroyed NPC on Live actor.
    let npc_b = 960_002_i64;
    let mut ent_b = make_test_npc_entity(npc_b, 500_001, SYS_A, "Pirate");
    ent_b.bounty_isk = 55_000.0;
    insert_extended_npc(&ctx, SYS_A, ent_b);
    handle
        .spawn_ball_with_meta(
            make_test_ball(npc_b, 500_001, DVec3::new(2_500.0, 0.0, 0.0)),
            CombatState {
                structure_hp: 100.0,
                max_structure_hp: 100.0,
                ..CombatState::default()
            },
            SlimItemMeta::default(),
        )
        .await
        .expect("spawn npc_b ball");
    let _ = handle
        .apply_damage_with_attacker(
            npc_b,
            DamageVector::new(1_000.0, 0.0, 0.0, 0.0),
            Some(char_id),
        )
        .await
        .expect("apply lethal damage to npc_b");
    assert!(!handle.view().npc_runtime.npc_entities.contains_key(&npc_b));
    assert!(handle.view().npc_runtime.destroyed_npc_cache.contains_key(&npc_b));
    ctx.db.with_snapshot(|s| {
        assert!(s.combat_crimewatch_state.bounty_credited_balls.contains(&npc_b));
        assert!(
            s.combat_crimewatch_state
                .pending_bounty_ticks
                .get(&(SYS_A, char_id))
                .copied()
                .unwrap_or(0.0)
                >= 55_000.0
        );
    });

    // R5(c): step_manual entropic spool destruction triggers handle_ship_or_npc_destruction,
    // creating killmail, crediting DB bounty + clearing destroyed_npc_cache on Live actor.
    let npc_c = 960_003_i64;
    let spool_mod_id = 760_003_i64;
    let spool_charge_id = 760_004_i64;
    const LIGHT_ENTROPIC_DISINTEGRATOR_I: u32 = 47_272;
    const BARYON_EXOTIC_PLASMA_S: u32 = 47_924;
    let npc_c_ball = make_test_ball(npc_c, 500_001, DVec3::new(3_000.0, 0.0, 0.0));
    handle
        .spawn_ball_with_meta(
            npc_c_ball.clone(),
            CombatState {
                structure_hp: 100.0,
                max_structure_hp: 100.0,
                signature_radius: 500.0,
                ..CombatState::default()
            },
            SlimItemMeta::default(),
        )
        .await
        .expect("spawn npc_c ball");
    ctx.systems
        .mutate_npc_runtime_for_system_sync(SYS_A, move |part| {
            let cached = make_test_npc_entity(npc_c, 500_001, SYS_A, "Pirate");
            part.destroyed_npc_cache.insert(npc_c, cached);
        });
    assert!(handle.view().npc_runtime.destroyed_npc_cache.contains_key(&npc_c));
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            spool_mod_id,
            InventoryItemRecord {
                item_id: spool_mod_id,
                type_id: LIGHT_ENTROPIC_DISINTEGRATOR_I,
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
            spool_charge_id,
            InventoryItemRecord {
                item_id: spool_charge_id,
                type_id: BARYON_EXOTIC_PLASMA_S,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 5,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_active_states.insert(spool_mod_id);
    });
    handle
        .add_target_lock(
            ship_id,
            eve_destiny::TargetLock {
                target_id: npc_c,
                lock_time_ms: 0.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: Some(50_000.0),
            },
        )
        .await
        .expect("lock npc_c");
    handle
        .upsert_entropic_spool_activation_sync(
            crate::system_actor::weapon_effects::EntropicSpoolState {
                target_id: npc_c,
                solar_system_id: SYS_A,
                attacker_char_id: char_id,
                attacker_ship_id: ship_id,
                module_id: spool_mod_id,
                module_type_id: LIGHT_ENTROPIC_DISINTEGRATOR_I,
                charge_item_id: Some(spool_charge_id),
                base_damage: DamageVector::new(0.0, 5_000.0, 0.0, 5_000.0),
                cap_need: 0.0,
                duration_s: 1.0,
                cycles: 0,
                elapsed_in_cycle: 0.99,
                per_cycle_bonus: 0.07,
                max_bonus: 2.125,
                current_multiplier: 1.0,
            },
            false,
        )
        .expect("upsert entropic spool targeting npc_c");
    let kms_before = ctx.db.with_snapshot(|s| s.killmails.len());
    let _ = handle.step_manual(1.0).await.expect("step entropic spool");
    assert!(ctx.db.with_snapshot(|s| {
        s.killmails.len() > kms_before
            && s.combat_crimewatch_state.bounty_credited_balls.contains(&npc_c)
    }));
    assert!(!handle.view().npc_runtime.destroyed_npc_cache.contains_key(&npc_c));

    // R5(e): Seasonal reconcile on Live actor via content maintenance rebuilds cleared seasonal NPC entries without deadlock.
    ctx.systems
        .run_content_maintenance_for_handle(SYS_A, &handle, ctx.now_unix())
        .expect("seasonal tick content maintenance");
    let initial_sites = ctx.db.with_snapshot(|s| {
        s.pve_special_sites
            .seasonal_event_sites
            .get(&SYS_A)
            .cloned()
            .unwrap_or_default()
    });
    assert_eq!(initial_sites.len(), 1);
    let boss_id = initial_sites[0].boss_npc_ball_id;
    assert!(handle.view().npc_runtime.npc_entities.contains_key(&boss_id));

    retain_extended_npcs_in_system(&ctx, SYS_A, |_, _| false);
    assert!(!handle.view().npc_runtime.npc_entities.contains_key(&boss_id));

    ctx.systems
        .run_content_maintenance_for_handle(SYS_A, &handle, ctx.now_unix())
        .expect("seasonal reconcile content maintenance");
    let reconciled_sites = ctx.db.with_snapshot(|s| {
        s.pve_special_sites
            .seasonal_event_sites
            .get(&SYS_A)
            .cloned()
            .unwrap_or_default()
    });
    assert_eq!(reconciled_sites.len(), 1);
    assert!(
        handle.view().npc_runtime.npc_entities.contains_key(&boss_id),
        "R5(e) seasonal reconcile on Live actor must rebuild missing NPC entry"
    );

    // R5(d): Seasonal expire on Live actor prunes expired site from DB and removes NPCs from Live actor.
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(
        base_unix + 10 * 86_400,
    )));
    ctx.systems
        .run_content_maintenance_for_handle(SYS_A, &handle, ctx.now_unix())
        .expect("seasonal expire content maintenance");
    let after_expire = ctx.db.with_snapshot(|s| {
        s.pve_special_sites
            .seasonal_event_sites
            .get(&SYS_A)
            .cloned()
            .unwrap_or_default()
    });
    assert!(after_expire.is_empty());
    assert!(
        !handle.view().npc_runtime.npc_entities.contains_key(&boss_id),
        "R5(d) seasonal expire on Live actor must remove expired boss NPC"
    );

    drop(handle);
    assert!(ctx.systems.stop_system(SYS_A).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn f01_remove_behavior_debugging_across_shutdown_view_clear_cleans_cold() {
    let reg = new_test_registry();
    let entity_a: i64 = 960_001;
    let entity_b: i64 = 960_002;

    // Part A: Single-system shutdown paused right after `view.npc_runtime` clear and before
    // `probes_flushed_gate` resolves (mirrors T5 Part C, zero sleeps, zero new production hooks).
    let h_a = reg
        .wake_for_session_arrival_async(SYS_A, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake SYS_A for F-01 Part A");
    reg.mutate_npc_runtime_for_system_sync(SYS_A, move |part| {
        part.behavior_debugging_active.insert(entity_a);
    });
    assert!(
        h_a.view()
            .npc_runtime
            .behavior_debugging_active
            .contains(&entity_a)
    );

    let flush_gate_a = TestGate::new();
    let flush_rel_a = GateRelease(Arc::clone(&flush_gate_a));
    let flush_hook_a = Arc::clone(&flush_gate_a);
    reg.set_after_shutdown_view_clear_hook_for_test(Some(Arc::new(move |sid| {
        if sid == SYS_A {
            flush_hook_a.enter_and_wait();
        }
    })));
    let (shut_tx_a, shut_rx_a) = tokio::sync::oneshot::channel();
    h_a.cmd_tx
        .send(SystemCommand::ShutdownActor { reply: shut_tx_a })
        .await
        .unwrap();
    let flush_wait_a = Arc::clone(&flush_gate_a);
    tokio::task::spawn_blocking(move || flush_wait_a.wait_until_entered())
        .await
        .unwrap();

    // `view.npc_runtime` is cleared while `probes_flushed_gate` is still pending and `is_actor_closed()` is true.
    assert!(
        !h_a.view()
            .npc_runtime
            .behavior_debugging_active
            .contains(&entity_a)
    );
    assert!(h_a.probes_flushed_gate.is_pending());
    assert!(h_a.is_actor_closed());
    assert!(
        matches!(
            SystemRegistry::remove_behavior_debugging_on_live_handle(&h_a, entity_a),
            handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(())
        ),
        "live fast-path must fail closed with ClosedBeforeEnqueue when view is cleared during shutdown"
    );

    let (started_tx_a, started_rx_a) = tokio::sync::oneshot::channel();
    let worker_a_done = Arc::new(AtomicBool::new(false));
    let worker_a_done_bg = Arc::clone(&worker_a_done);
    let reg_a = Arc::clone(&reg);
    let worker_a = tokio::task::spawn_blocking(move || {
        let _ = started_tx_a.send(());
        let res = reg_a.remove_behavior_debugging_any_system_sync(entity_a, Some(SYS_A));
        worker_a_done_bg.store(true, Ordering::Release);
        res
    });
    started_rx_a.await.unwrap();
    assert!(
        !worker_a_done.load(Ordering::Acquire),
        "remove_behavior_debugging_any_system_sync must wait on probes_flushed_gate until flush finishes"
    );

    drop(flush_rel_a);
    let _ = shut_rx_a.await;
    let still_active_a = worker_a.await.unwrap();
    drop(h_a);
    let _ = reg.stop_system(SYS_A).await;

    assert!(
        !still_active_a,
        "remove_behavior_debugging_any_system_sync must return false after cleaning SYS_A"
    );
    reg.read_npc_runtime_for_system_with(SYS_A, |part| {
        assert!(!part.behavior_debugging_active.contains(&entity_a));
    });
    assert!(
        !reg.has_npc_runtime_partition(SYS_A),
        "empty Cold partition for SYS_A must be pruned after behavior_debugging removal"
    );

    // Part B: End-to-end two-system (`SYS_A < SYS_B`) race where `SYS_B` is collected into
    // `targets` while Live, then parks `entity_b` into Cold and clears `view.npc_runtime` before
    // `run_across_live_and_cold_probe_systems` invokes `live_op` on `h_b` in the same pass.
    assert!(SYS_A < SYS_B);
    let h_a2 = reg
        .wake_for_session_arrival_async(SYS_A, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake SYS_A for F-01 Part B");
    let h_b2 = reg
        .wake_for_session_arrival_async(SYS_B, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake SYS_B for F-01 Part B");
    reg.mutate_npc_runtime_for_system_sync(SYS_A, move |part| {
        part.behavior_debugging_active.insert(entity_b);
    });
    reg.mutate_npc_runtime_for_system_sync(SYS_B, move |part| {
        part.behavior_debugging_active.insert(entity_b);
    });

    // Pause SYS_A's actor inside a MutateNpcRuntime gate so `remove_behavior_debugging_any_system_sync`
    // collects `targets = [SYS_A, SYS_B]` while both are Live and then waits on SYS_A.
    let sys_a_gate = TestGate::new();
    let sys_a_rel = GateRelease(Arc::clone(&sys_a_gate));
    let sys_a_block = Arc::clone(&sys_a_gate);
    let (block_reply_tx, block_reply_rx) = tokio::sync::oneshot::channel();
    h_a2.cmd_tx
        .send(SystemCommand::MutateNpcRuntime {
            op: NpcRuntimeMutOp::new(move |_| {
                sys_a_block.enter_and_wait();
            }),
            reply: block_reply_tx,
        })
        .await
        .unwrap();
    let sys_a_wait = Arc::clone(&sys_a_gate);
    tokio::task::spawn_blocking(move || sys_a_wait.wait_until_entered())
        .await
        .unwrap();

    let cap_before = h_a2.cmd_tx.capacity();
    let reg_b = Arc::clone(&reg);
    let worker_b = tokio::task::spawn_blocking(move || {
        reg_b.remove_behavior_debugging_any_system_sync(entity_b, Some(SYS_B))
    });
    // Wait without sleeping until `worker_b` has collected `[SYS_A, SYS_B]` and enqueued SYS_A's MutateNpcRuntime.
    let cmd_tx_check = h_a2.cmd_tx.clone();
    tokio::task::spawn_blocking(move || {
        while cmd_tx_check.capacity() == cap_before {
            std::thread::yield_now();
        }
    })
    .await
    .unwrap();

    // Now shut down SYS_B across `after_shutdown_view_clear_hook` so `h_b2.view().npc_runtime` is
    // cleared and `entity_b` is parked in Cold before `worker_b` visits `h_b2` from `targets`.
    let flush_gate_b = TestGate::new();
    let flush_rel_b = GateRelease(Arc::clone(&flush_gate_b));
    let flush_hook_b = Arc::clone(&flush_gate_b);
    reg.set_after_shutdown_view_clear_hook_for_test(Some(Arc::new(move |sid| {
        if sid == SYS_B {
            flush_hook_b.enter_and_wait();
        }
    })));
    let (shut_tx_b, shut_rx_b) = tokio::sync::oneshot::channel();
    h_b2.cmd_tx
        .send(SystemCommand::ShutdownActor { reply: shut_tx_b })
        .await
        .unwrap();
    let flush_wait_b = Arc::clone(&flush_gate_b);
    tokio::task::spawn_blocking(move || flush_wait_b.wait_until_entered())
        .await
        .unwrap();
    assert!(
        !h_b2
            .view()
            .npc_runtime
            .behavior_debugging_active
            .contains(&entity_b)
    );
    assert!(h_b2.probes_flushed_gate.is_pending());
    assert!(h_b2.is_actor_closed());

    // Let SYS_B finish parking into Cold, then release SYS_A so `worker_b` advances in the same
    // target loop onto the already-captured closed `h_b2` handle with cleared view.
    drop(flush_rel_b);
    let _ = shut_rx_b.await;
    drop(sys_a_rel);
    let _ = block_reply_rx.await;

    let still_active_b = worker_b.await.unwrap();
    drop(h_a2);
    drop(h_b2);
    let _ = reg.stop_system(SYS_A).await;
    let _ = reg.stop_system(SYS_B).await;

    assert!(
        !still_active_b,
        "end-to-end remove_behavior_debugging_any_system_sync must retry Cold for SYS_B and return false"
    );
    reg.read_npc_runtime_for_system_with(SYS_B, |part| {
        assert!(!part.behavior_debugging_active.contains(&entity_b));
    });
    assert!(
        !reg.has_npc_runtime_partition(SYS_B),
        "empty Cold partition for SYS_B must be pruned after fallback retry"
    );
}
