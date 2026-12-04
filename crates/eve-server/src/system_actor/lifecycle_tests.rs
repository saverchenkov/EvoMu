//! Unit tests for `#1542` Track 1a solar-system lifecycle types, wake reasons,
//! `SystemActivationError` formatting, `SystemContentProvider` registration/defaults,
//! and live-repo `system_lifecycle_ratchet` enforcement.

use super::*;
use eve_db::lock_rank::{RankedMutex, RankedRwLock};
use eve_testkit::system_lifecycle_ratchet::{
    SystemLifecycleRatchet, RULE_GET_OR_SPAWN, RULE_SEED_IF_MISSING,
};
use std::collections::HashSet;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};
use std::sync::Mutex;

const JITA_SYSTEM_ID: SolarSystemId = 30_000_142;

fn dummy_system_handle(solar_system_id: SolarSystemId) -> SystemHandle {
    let (cmd_tx, _cmd_rx) = mpsc::channel::<SystemCommand>(1);
    let (event_tx, _) = broadcast::channel::<TickBroadcast>(8);
    let (view_tx, view_rx) = tokio::sync::watch::channel(Arc::new(SystemView::default()));
    let view_tx = Arc::new(view_tx);
    let tidi_factor_bits = Arc::new(AtomicU64::new(1.0_f64.to_bits()));
    let tethered_balls = Arc::new(RankedRwLock::new(HashSet::new()));
    let committed_warp_balls = Arc::new(RankedRwLock::new(HashMap::new()));
    SystemHandle {
        solar_system_id,
        cmd_tx,
        post_unlock_tx: mpsc::unbounded_channel().0,
        worker_cb_tx: mpsc::unbounded_channel().0,
        ct_driver: None,
        actor_rt_handle: None,
        post_unlock_worker_thread_id: Arc::new(std::sync::OnceLock::new()),
        post_unlock_in_flight: Arc::new(AtomicUsize::new(0)),
        completed_post_unlock_seq: Arc::new(AtomicU64::new(0)),
        fighters_needs_hydration: Arc::new(AtomicBool::new(false)),
        fighter_ctx: Arc::new(Default::default()),
        event_tx,
        ball_positions: Arc::new(celestials::BallPositionSyncCache::new(
            Arc::clone(&committed_warp_balls),
            Arc::clone(&tethered_balls),
        )),
        scrambled_balls: Arc::new(RankedRwLock::new(HashSet::new())),
        tethered_balls,
        committed_warp_balls,
        warp_stopped_at: Arc::new(RankedRwLock::new(HashMap::new())),
        active_module_ships: Arc::new(RankedRwLock::new(HashSet::new())),
        handle_ref_token: Arc::new(()),
        drone_hydration: Default::default(),
        view_tx,
        view_rx,
        last_auto_stepped_unix: Arc::new(AtomicU64::new(0)),
        tidi_factor_bits,
        sim_elapsed_secs_bits: Arc::new(AtomicU64::new(0.0_f64.to_bits())),
        last_visible_stamp: Arc::new(AtomicU64::new(0)),
        last_fx_stamp: Arc::new(AtomicU64::new(0)),
        hibernated: Arc::new(AtomicBool::new(true)),
        hibernated_since_unix: Arc::new(AtomicU64::new(0)),
        idle_ticks: Arc::new(AtomicU64::new(0)),
        dynamic_ball_count: Arc::new(AtomicUsize::new(0)),
        command_panics: Arc::new(AtomicU64::new(0)),
        pending_destroyed_balls: PendingDestroyedOutbox::default(),
        pending_cold_probes: Arc::new(std::sync::Mutex::new(
            super::types::ColdProbeHandoffState::default(),
        )),
        panic_next_command_for_test: Arc::new(AtomicBool::new(false)),
        panic_on_command_countdown_for_test: Arc::new(AtomicUsize::new(0)),
        panic_after_destruction_for_test: Arc::new(AtomicBool::new(false)),
        panic_after_command_guards_for_test: Arc::new(AtomicBool::new(false)),
        before_step_reply_hook_for_test: Arc::new(RankedMutex::new(None)),
        npc_death_hook: Arc::new(RankedRwLock::new(None)),
        module_deactivation_hook: Arc::new(RankedRwLock::new(None)),
        module_deactivation_post_unlock_hook: Arc::new(RankedRwLock::new(None)),
        target_lock_completed_hook: Arc::new(RankedRwLock::new(None)),
        system_step_hook: Arc::new(RankedRwLock::new(None)),
        post_unlock_actions: Arc::new(RankedMutex::new(Vec::new())),
        post_unlock_actions_in_flight: Arc::new(AtomicUsize::new(0)),
        post_unlock_fallback: Arc::new(crate::system_actor::post_unlock::FallbackCoordinator::new()),
        actor_shutting_down: Arc::new(AtomicBool::new(false)),
        probes_flushed_gate: Arc::new(super::lifecycle_sm::LifecycleGate::new_stopping()),
        published_live: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cooldown_persist_gate: Arc::new(super::CooldownPersistGate::default()),
    }
}

#[test]
fn lifecycle_state_is_loaded_matches_cold_vs_active_states() {
    assert!(!SystemLifecycleState::Cold.is_loaded());
    assert!(SystemLifecycleState::Loading.is_loaded());
    assert!(SystemLifecycleState::Live.is_loaded());
    assert!(SystemLifecycleState::Hibernating.is_loaded());
    assert!(!SystemLifecycleState::Stopping.is_loaded());

    let distinct: HashSet<SystemLifecycleState> = [
        SystemLifecycleState::Cold,
        SystemLifecycleState::Loading,
        SystemLifecycleState::Live,
        SystemLifecycleState::Hibernating,
        SystemLifecycleState::Stopping,
    ]
    .into_iter()
    .collect();
    assert_eq!(distinct.len(), 5);
}

#[test]
fn wake_reason_variants_and_activation_error_display_messages() {
    let reasons: HashSet<SystemWakeReason> = [
        SystemWakeReason::SessionArrival(SessionArrivalWakeReason::LoginInSpace),
        SystemWakeReason::SessionArrival(SessionArrivalWakeReason::Undock),
        SystemWakeReason::SessionArrival(SessionArrivalWakeReason::Jump),
        SystemWakeReason::SessionArrival(SessionArrivalWakeReason::CloneJump),
        SystemWakeReason::ClusterTick(ClusterTickWakeReason::SelfDestructDue),
        SystemWakeReason::ClusterTick(ClusterTickWakeReason::DisconnectedShip),
        SystemWakeReason::ClusterTick(ClusterTickWakeReason::SafeLogoffCompleted),
        SystemWakeReason::ClusterTick(ClusterTickWakeReason::MobileWarpDisruptorActivation),
        SystemWakeReason::ClusterTick(ClusterTickWakeReason::ScheduledWork),
        SystemWakeReason::GmCommand("/wake jita".to_string()),
        SystemWakeReason::LegacyGetOrSpawn,
    ]
    .into_iter()
    .collect();
    assert_eq!(reasons.len(), 11);

    let errors = [
        SystemActivationError::NoTokioRuntime {
            solar_system_id: JITA_SYSTEM_ID,
        },
        SystemActivationError::ReentrantLoading {
            solar_system_id: JITA_SYSTEM_ID,
        },
        SystemActivationError::ConcurrentActivationAborted {
            solar_system_id: JITA_SYSTEM_ID,
        },
        SystemActivationError::ContentProviderFailed {
            solar_system_id: JITA_SYSTEM_ID,
            provider: "pve_sites".to_string(),
            message: "bad seed".to_string(),
        },
        SystemActivationError::InvalidGmCommand {
            solar_system_id: JITA_SYSTEM_ID,
        },
        SystemActivationError::InvalidContentProvider {
            provider: "".to_string(),
            message: "empty".to_string(),
        },
        SystemActivationError::WaitRejectedWhileHoldingLocks {
            solar_system_id: JITA_SYSTEM_ID,
        },
        SystemActivationError::PoisonedLock {
            solar_system_id: Some(JITA_SYSTEM_ID),
            lock: "content_providers",
        },
        SystemActivationError::PoisonedLock {
            solar_system_id: None,
            lock: "content_providers",
        },
    ];
    for err in &errors {
        let msg = err.to_string();
        assert!(!msg.trim().is_empty(), "empty Display for {err:?}");
        let dyn_err: &dyn std::error::Error = err;
        assert!(dyn_err.source().is_none());
    }
    assert!(errors[3].to_string().contains("pve_sites"));
    assert!(errors[7].to_string().contains("30000142"));
    assert!(errors[8].to_string().contains("content_providers"));
}

#[test]
fn content_provider_trait_defaults_registration_order_and_duplicate_rejection() {
    struct DefaultMetaProvider {
        calls: Arc<Mutex<Vec<&'static str>>>,
    }
    impl SystemContentProvider for DefaultMetaProvider {
        fn name(&self) -> &'static str {
            "alpha"
        }

        fn seed(&self, ctx: &mut SystemContentSeedContext<'_>) -> Result<(), String> {
            assert_eq!(ctx.solar_system_id, JITA_SYSTEM_ID);
            assert!(ctx.db_read_safe);
            assert_eq!(ctx.belt_respawn_interval_secs, 3600);
            assert_eq!(ctx.downtime_utc_secs_of_day, 39_600);
            let _ = (
                ctx.wake_reason,
                ctx.registry.active_systems_count(),
                &ctx.ballpark.solar_system_id,
                &ctx.actor_state.sim_elapsed_secs,
                ctx.sde,
                ctx.db,
                ctx.mechanic_rng,
            );
            self.calls.lock().unwrap().push("alpha");
            Ok(())
        }
    }

    struct TickAndExpireProvider {
        provider_name: &'static str,
        has_tick: bool,
        has_expire: bool,
    }
    impl SystemContentProvider for TickAndExpireProvider {
        fn name(&self) -> &'static str {
            self.provider_name
        }

        fn metadata(&self) -> SystemContentProviderMetadata {
            SystemContentProviderMetadata {
                name: self.provider_name,
                has_tick: self.has_tick,
                has_expire: self.has_expire,
            }
        }

        fn seed(&self, _ctx: &mut SystemContentSeedContext<'_>) -> Result<(), String> {
            Ok(())
        }
    }

    let reg = SystemRegistry::new();
    let calls = Arc::new(Mutex::new(Vec::new()));

    assert_eq!(
        reg.register_content_provider(Arc::new(DefaultMetaProvider {
            calls: Arc::clone(&calls),
        })),
        Ok(true)
    );
    assert_eq!(
        reg.register_content_provider(Arc::new(TickAndExpireProvider {
            provider_name: "beta",
            has_tick: true,
            has_expire: false,
        })),
        Ok(true)
    );
    assert_eq!(
        reg.register_content_provider(Arc::new(TickAndExpireProvider {
            provider_name: "gamma",
            has_tick: false,
            has_expire: true,
        })),
        Ok(true)
    );
    // Duplicate provider names are ignored idempotently without reordering or replacing existing entries.
    assert_eq!(
        reg.register_content_provider(Arc::new(TickAndExpireProvider {
            provider_name: "alpha",
            has_tick: true,
            has_expire: true,
        })),
        Ok(false)
    );

    assert_eq!(
        reg.registered_content_providers(),
        Ok(vec![
            SystemContentProviderMetadata {
                name: "alpha",
                has_tick: false,
                has_expire: false,
            },
            SystemContentProviderMetadata {
                name: "beta",
                has_tick: true,
                has_expire: false,
            },
            SystemContentProviderMetadata {
                name: "gamma",
                has_tick: false,
                has_expire: true,
            },
        ])
    );

    let snapshot = reg
        .content_providers
        .snapshot_for_test()
        .expect("snapshot providers");
    assert_eq!(snapshot.len(), 3);

    let mut ballpark = Ballpark::new(JITA_SYSTEM_ID);
    let mut actor_state = SystemActorState::default();
    let wake_reason = SystemWakeReason::SessionArrival(SessionArrivalWakeReason::LoginInSpace);
    let rng = Arc::new(crate::rng::MechanicRng::os());
    let mut seed_post_unlock_ops = super::post_unlock::PostUnlockOps::default();
    let mut seed_ctx = SystemContentSeedContext {
        solar_system_id: JITA_SYSTEM_ID,
        wake_reason: &wake_reason,
        registry: &reg,
        ballpark: &mut ballpark,
        actor_state: &mut actor_state,
        sde: None,
        db: None,
        db_read_safe: true,
        belt_respawn_interval_secs: 3600,
        downtime_utc_secs_of_day: 39_600,
        mechanic_rng: &rng,
        staged_special_site_balls: std::collections::HashSet::new(),
        staged_wh_ore_anomalies: std::collections::HashSet::new(),
        staged_post_unlock_ops: &mut seed_post_unlock_ops,
        staged_post_commit_callbacks: Vec::new(),
    };
    assert_eq!(snapshot[0].seed(&mut seed_ctx), Ok(()));
    assert_eq!(*calls.lock().unwrap(), vec!["alpha"]);

    let handle = dummy_system_handle(JITA_SYSTEM_ID);
    let maint_ctx = SystemContentMaintenanceContext {
        solar_system_id: JITA_SYSTEM_ID,
        registry: &reg,
        handle: &handle,
        sde: None,
        db: None,
        now_unix_secs: 1_700_000_000,
    };
    assert_eq!(snapshot[0].tick(&maint_ctx), Ok(()));
    assert_eq!(snapshot[0].expire(&maint_ctx), Ok(()));
    assert!(!reg.is_system_loaded(JITA_SYSTEM_ID));
}

#[test]
fn register_content_provider_rejects_empty_blank_and_mismatched_names() {
    struct InvalidProvider {
        name: &'static str,
        meta_name: &'static str,
    }
    impl SystemContentProvider for InvalidProvider {
        fn name(&self) -> &'static str {
            self.name
        }

        fn metadata(&self) -> SystemContentProviderMetadata {
            SystemContentProviderMetadata {
                name: self.meta_name,
                has_tick: false,
                has_expire: false,
            }
        }

        fn seed(&self, _ctx: &mut SystemContentSeedContext<'_>) -> Result<(), String> {
            Ok(())
        }
    }

    let reg = SystemRegistry::new();
    for (name, meta_name) in [("", ""), ("   ", "   "), ("alpha", "other")] {
        let err = reg
            .register_content_provider(Arc::new(InvalidProvider { name, meta_name }))
            .expect_err("invalid provider must fail registration");
        assert!(matches!(
            err,
            SystemActivationError::InvalidContentProvider { .. }
        ));
    }
    assert_eq!(reg.registered_content_providers(), Ok(Vec::new()));
}

#[test]
fn poisoned_provider_lock_fails_closed_for_register_and_list() {
    struct ProbeProvider;
    impl SystemContentProvider for ProbeProvider {
        fn name(&self) -> &'static str {
            "probe"
        }

        fn seed(&self, _ctx: &mut SystemContentSeedContext<'_>) -> Result<(), String> {
            Ok(())
        }
    }

    let reg = SystemRegistry::new();
    reg.content_providers.poison_for_test();

    assert_eq!(
        reg.register_content_provider(Arc::new(ProbeProvider)),
        Err(SystemActivationError::PoisonedLock {
            solar_system_id: None,
            lock: "content_providers",
        })
    );
    assert_eq!(
        reg.registered_content_providers(),
        Err(SystemActivationError::PoisonedLock {
            solar_system_id: None,
            lock: "content_providers",
        })
    );
}

#[test]
fn system_lifecycle_ratchet_passes_against_live_repo() {
    let ratchet =
        SystemLifecycleRatchet::load_default().expect("load system_lifecycle_ratchet.json");
    let report = ratchet
        .verify_default()
        .expect("live crates/eve-server/src satisfies system_lifecycle_ratchet.json");
    assert!(report.rules[RULE_GET_OR_SPAWN].observed_total <= report.rules[RULE_GET_OR_SPAWN].baseline_total);
    assert!(
        report.rules[RULE_SEED_IF_MISSING].observed_total
            <= report.rules[RULE_SEED_IF_MISSING].baseline_total
    );
    assert!(
        !report.rules[RULE_GET_OR_SPAWN]
            .observed
            .contains_key("system_actor/lifecycle.rs")
    );
    assert!(
        !report.rules[RULE_GET_OR_SPAWN]
            .observed
            .contains_key("system_actor/lifecycle_sm.rs")
    );
    assert_eq!(
        report.rules[RULE_GET_OR_SPAWN]
            .observed
            .get("system_actor.rs")
            .copied()
            .unwrap_or(0),
        0
    );
}

#[test]
fn content_provider_registry_uses_leaf_lock_rank_and_drops_guard_before_trait_calls() {
    use eve_db::lock_rank::{held_lock_ranks, RANK_LEAF, RANK_SYSTEM_REGISTRY};

    struct LockProbingProvider {
        inner_leaf: RankedMutex<usize, RANK_LEAF>,
        observed_outer_ranks: Arc<Mutex<Vec<Vec<u16>>>>,
    }

    impl SystemContentProvider for LockProbingProvider {
        fn name(&self) -> &'static str {
            let ranks = held_lock_ranks();
            assert!(
                !ranks.contains(&RANK_LEAF),
                "provider.name() must not run while content_providers RANK_LEAF lock is held: {ranks:?}"
            );
            self.observed_outer_ranks.lock().unwrap().push(ranks);
            let mut n = self.inner_leaf.lock().unwrap();
            *n += 1;
            "rank-probe"
        }

        fn metadata(&self) -> SystemContentProviderMetadata {
            let ranks = held_lock_ranks();
            assert!(
                !ranks.contains(&RANK_LEAF),
                "provider.metadata() must not run while content_providers RANK_LEAF lock is held: {ranks:?}"
            );
            self.observed_outer_ranks.lock().unwrap().push(ranks);
            let mut n = self.inner_leaf.lock().unwrap();
            *n += 1;
            SystemContentProviderMetadata {
                name: "rank-probe",
                has_tick: true,
                has_expire: false,
            }
        }

        fn seed(&self, _ctx: &mut SystemContentSeedContext<'_>) -> Result<(), String> {
            Ok(())
        }
    }

    let reg = SystemRegistry::new();
    assert!(reg
        .content_providers
        .read_held_ranks_for_test()
        .contains(&RANK_LEAF));
    assert!(!held_lock_ranks().contains(&RANK_LEAF));

    let observed_outer_ranks = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(LockProbingProvider {
        inner_leaf: RankedMutex::new(0),
        observed_outer_ranks: Arc::clone(&observed_outer_ranks),
    });

    assert_eq!(reg.register_content_provider(Arc::clone(&provider) as _), Ok(true));
    assert_eq!(
        reg.register_content_provider(Arc::clone(&provider) as _),
        Ok(false)
    );
    assert_eq!(
        reg.registered_content_providers(),
        Ok(vec![SystemContentProviderMetadata {
            name: "rank-probe",
            has_tick: true,
            has_expire: false,
        }])
    );

    // Registering and listing under outer RANK_SYSTEM_REGISTRY leaves RANK_LEAF unheld during callbacks.
    {
        let _sys_guard = reg.systems.read().expect("systems RANK_SYSTEM_REGISTRY read guard");
        assert_eq!(
            reg.registered_content_providers(),
            Ok(vec![SystemContentProviderMetadata {
                name: "rank-probe",
                has_tick: true,
                has_expire: false,
            }])
        );
    }

    let calls = observed_outer_ranks.lock().unwrap();
    // 2x register (name + metadata each) + 2x registered_content_providers (metadata each) = 6 checks.
    assert_eq!(calls.len(), 6);
    assert_eq!(calls[0..5], vec![Vec::<u16>::new(); 5]);
    assert_eq!(calls[5], vec![RANK_SYSTEM_REGISTRY]);
    assert_eq!(*provider.inner_leaf.lock().unwrap(), 6);
}

#[derive(Default)]
struct TestGate {
    state: Mutex<(bool, bool)>,
    cvar: std::sync::Condvar,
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

fn new_test_registry_with_db(db: Arc<eve_db::WorldRepository>) -> Arc<SystemRegistry> {
    Arc::new(SystemRegistry::with_sde_and_db(
        Arc::new(eve_sde::SdeRegistry::with_canonical_seed()),
        db,
    ))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn content_provider_seed_order_reentrancy_gm_validation_and_dynamic_hibernation() {
    struct OrderingSeedProvider {
        provider_name: &'static str,
        order: Arc<Mutex<Vec<&'static str>>>,
        check_reentrant: bool,
    }

    impl SystemContentProvider for OrderingSeedProvider {
        fn name(&self) -> &'static str {
            self.provider_name
        }

        fn seed(&self, ctx: &mut SystemContentSeedContext<'_>) -> Result<(), String> {
            assert_eq!(
                ctx.registry.system_lifecycle_state(ctx.solar_system_id),
                SystemLifecycleState::Loading
            );
            if self.check_reentrant {
                let reentrant = ctx.registry.wake_for_session_arrival(
                    ctx.solar_system_id,
                    SessionArrivalWakeReason::Jump,
                );
                assert_eq!(
                    reentrant.err(),
                    Some(SystemActivationError::ReentrantLoading {
                        solar_system_id: ctx.solar_system_id,
                    })
                );
            }
            self.order.lock().unwrap().push(self.provider_name);
            Ok(())
        }
    }

    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(db);
    let order = Arc::new(Mutex::new(Vec::new()));
    assert_eq!(
        reg.register_content_provider(Arc::new(OrderingSeedProvider {
            provider_name: "first",
            order: Arc::clone(&order),
            check_reentrant: true,
        })),
        Ok(true)
    );
    assert_eq!(
        reg.register_content_provider(Arc::new(OrderingSeedProvider {
            provider_name: "second",
            order: Arc::clone(&order),
            check_reentrant: false,
        })),
        Ok(true)
    );

    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Cold
    );
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), None);
    assert_eq!(reg.last_wake_reason(JITA_SYSTEM_ID), None);

    assert_eq!(
        reg.wake_for_gm_command(JITA_SYSTEM_ID, "   \t  ").err(),
        Some(SystemActivationError::InvalidGmCommand {
            solar_system_id: JITA_SYSTEM_ID,
        })
    );
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Cold
    );

    let handle = reg
        .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::LoginInSpace)
        .expect("wake from Cold succeeds");
    assert_eq!(*order.lock().unwrap(), vec!["first", "second"]);
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), Some(1));
    assert_eq!(
        reg.last_wake_reason_with_generation(JITA_SYSTEM_ID),
        Some((
            1,
            SystemWakeReason::SessionArrival(SessionArrivalWakeReason::LoginInSpace),
        ))
    );
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Hibernating
    );

    // Hibernation is queried live without mutating the registry slot.
    let sub = handle.event_tx.subscribe();
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Live
    );
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), Some(1));
    drop(sub);
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Hibernating
    );

    drop(handle);
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Cold
    );
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), None);
    assert_eq!(reg.last_wake_reason(JITA_SYSTEM_ID), None);
    let states: Vec<SystemLifecycleState> = reg
        .recent_lifecycle_transitions()
        .into_iter()
        .map(|rec| rec.to)
        .collect();
    assert!(states.contains(&SystemLifecycleState::Loading));
    assert!(states.contains(&SystemLifecycleState::Live));
    assert!(states.contains(&SystemLifecycleState::Stopping));
    assert!(states.contains(&SystemLifecycleState::Cold));
}

#[test]
fn no_tokio_runtime_fails_closed_without_partial_state() {
    let reg = SystemRegistry::new();
    let err = reg
        .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
        .err();
    assert_eq!(
        err,
        Some(SystemActivationError::NoTokioRuntime {
            solar_system_id: JITA_SYSTEM_ID,
        })
    );
    assert!(matches!(
        reg.try_wake_if_runtime(JITA_SYSTEM_ID, SystemWakeReason::LegacyGetOrSpawn),
        Ok(None)
    ));
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Cold
    );
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r1_01_eviction_race_vs_rewake_prevents_orphaned_or_evicted_live_handle() {
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(db);

    // Part A: concurrent re-wake acquires a strong handle before eviction commits -> eviction skips.
    let h1 = reg
        .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::LoginInSpace)
        .expect("wake gen 1");
    drop(h1);

    let evict_gate = TestGate::new();
    let evict_gate_hook = Arc::clone(&evict_gate);
    reg.set_before_evict_commit_hook_for_test(Some(Arc::new(move |sys_id, lifecycle_gen| {
        if sys_id == JITA_SYSTEM_ID && lifecycle_gen == 1 {
            evict_gate_hook.enter_and_wait();
        }
    })));

    let reg_evict = Arc::clone(&reg);
    let evict_task = tokio::spawn(async move { reg_evict.evict_idle_systems(0).await });
    let evict_wait_gate = Arc::clone(&evict_gate);
    tokio::task::spawn_blocking(move || evict_wait_gate.wait_until_entered())
        .await
        .unwrap();

    let rewake_h1 = reg
        .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Jump)
        .expect("concurrent rewake acquires handle");
    evict_gate.release();

    let evicted = evict_task.await.unwrap();
    assert!(evicted.is_empty(), "eviction must abort when handle refcount rose above 3");
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), Some(1));
    assert!(Arc::ptr_eq(
        &reg.get_handle(JITA_SYSTEM_ID).unwrap().handle_ref_token,
        &rewake_h1.handle_ref_token
    ));

    // Part B: re-wake arrives after eviction transitioned Live -> Stopping -> waits for Stopping -> Cold, then wakes gen 2.
    reg.set_before_evict_commit_hook_for_test(None);
    let old_bp_weak = Arc::downgrade(&rewake_h1.handle_ref_token);
    drop(rewake_h1);

    let stop_gate = TestGate::new();
    let stop_gate_hook = Arc::clone(&stop_gate);
    reg.set_before_stop_finish_hook_for_test(Some(Arc::new(move |sys_id, lifecycle_gen| {
        if sys_id == JITA_SYSTEM_ID && lifecycle_gen == 1 {
            stop_gate_hook.enter_and_wait();
        }
    })));

    let reg_evict2 = Arc::clone(&reg);
    let evict_task2 = tokio::spawn(async move { reg_evict2.evict_idle_systems(0).await });
    let stop_wait_gate = Arc::clone(&stop_gate);
    tokio::task::spawn_blocking(move || stop_wait_gate.wait_until_entered())
        .await
        .unwrap();
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Stopping
    );

    let reg_rewake = Arc::clone(&reg);
    let rewake_task = tokio::task::spawn_blocking(move || {
        reg_rewake.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Jump)
    });
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Stopping
    );

    stop_gate.release();
    assert_eq!(evict_task2.await.unwrap(), vec![JITA_SYSTEM_ID]);
    assert!(
        old_bp_weak.upgrade().is_none(),
        "evicted gen-1 ballpark must be fully dropped once Stopping finishes"
    );
    let h2 = rewake_task
        .await
        .unwrap()
        .expect("rewake after Stopping -> Cold must succeed");
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), Some(2));
    assert_eq!(
        reg.last_wake_reason_with_generation(JITA_SYSTEM_ID),
        Some((
            2,
            SystemWakeReason::SessionArrival(SessionArrivalWakeReason::Jump),
        ))
    );

    drop(h2);
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r1_02_loading_to_live_window_never_exposes_cold_or_unregistered_live() {
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(Arc::clone(&db));

    let pub_gate = TestGate::new();
    let pub_gate_hook = Arc::clone(&pub_gate);
    reg.set_before_publish_hook_for_test(Some(Arc::new(move |sys_id, _| {
        if sys_id == JITA_SYSTEM_ID {
            pub_gate_hook.enter_and_wait();
        }
    })));

    let reg_w1 = Arc::clone(&reg);
    let w1 = tokio::task::spawn_blocking(move || {
        reg_w1.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
    });

    let pub_wait_gate = Arc::clone(&pub_gate);
    tokio::task::spawn_blocking(move || pub_wait_gate.wait_until_entered())
        .await
        .unwrap();

    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Loading
    );
    assert!(reg.get_handle(JITA_SYSTEM_ID).is_none());
    assert!(super::celestials::db_ballpark_entry_for_test(&db, JITA_SYSTEM_ID).is_none());

    let reg_w2 = Arc::clone(&reg);
    let w2 = tokio::task::spawn_blocking(move || {
        reg_w2.wake_for_cluster_tick(
            JITA_SYSTEM_ID,
            ClusterTickWakeReason::SelfDestructDue,
        )
    });

    let stop_polling = Arc::new(AtomicBool::new(false));
    let stop_polling_obs = Arc::clone(&stop_polling);
    let reg_obs = Arc::clone(&reg);
    let db_obs = Arc::clone(&db);
    let observer = tokio::task::spawn_blocking(move || {
        while !stop_polling_obs.load(std::sync::atomic::Ordering::Acquire) {
            let state = reg_obs.system_lifecycle_state(JITA_SYSTEM_ID);
            assert_ne!(
                state,
                SystemLifecycleState::Cold,
                "Loading -> Live window must never expose Cold"
            );
            if reg_obs.get_handle(JITA_SYSTEM_ID).is_some() {
                assert!(
                    super::celestials::db_ballpark_entry_for_test(&db_obs, JITA_SYSTEM_ID)
                        .is_some(),
                    "Live handle must never be visible before DB ballpark registration"
                );
            }
            std::thread::yield_now();
        }
    });

    pub_gate.release();
    let h1 = w1.await.unwrap().expect("primary wake succeeds");
    let h2 = w2.await.unwrap().expect("waiter wake joins cleanly");
    stop_polling.store(true, std::sync::atomic::Ordering::Release);
    observer.await.unwrap();

    assert!(Arc::ptr_eq(&h1.handle_ref_token, &h2.handle_ref_token));
    let db_bp = super::celestials::db_ballpark_entry_for_test(&db, JITA_SYSTEM_ID).unwrap();
    assert!(Arc::ptr_eq(&db_bp.upgrade().unwrap(), &h1.handle_ref_token));

    drop((h1, h2));
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r1_03_no_gate_wait_while_holding_db_registry_or_ballpark_locks() {
    const OTHER_SYS_ID: SolarSystemId = 30_000_144;
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(Arc::clone(&db));
    let other_handle = reg
        .wake_for_session_arrival(OTHER_SYS_ID, SessionArrivalWakeReason::LoginInSpace)
        .expect("other system wakes cleanly");

    let pub_gate = TestGate::new();
    let pub_gate_hook = Arc::clone(&pub_gate);
    reg.set_before_publish_hook_for_test(Some(Arc::new(move |sys_id, _| {
        if sys_id == JITA_SYSTEM_ID {
            pub_gate_hook.enter_and_wait();
        }
    })));

    let reg_w1 = Arc::clone(&reg);
    let w1 = tokio::task::spawn_blocking(move || {
        reg_w1.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::LoginInSpace)
    });
    let pub_wait_gate = Arc::clone(&pub_gate);
    tokio::task::spawn_blocking(move || pub_wait_gate.wait_until_entered())
        .await
        .unwrap();

    // 1. Holding RANK_SYSTEM_REGISTRY must immediately reject gate wait (and Cold claim).
    {
        let _sys_guard = reg.systems.read().expect("registry read lock");
        let err = reg
            .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Jump)
            .err();
        assert_eq!(
            err,
            Some(SystemActivationError::WaitRejectedWhileHoldingLocks {
                solar_system_id: JITA_SYSTEM_ID,
            })
        );
        let cold_err = reg
            .wake_for_session_arrival(30_000_145, SessionArrivalWakeReason::Jump)
            .err();
        assert_eq!(
            cold_err,
            Some(SystemActivationError::WaitRejectedWhileHoldingLocks {
                solar_system_id: 30_000_145,
            })
        );
        assert_eq!(
            reg.system_lifecycle_state(30_000_145),
            SystemLifecycleState::Cold
        );
    }

    // 2. Holding RANK_LEAF must immediately reject gate wait.
    {
        let _bp_guard = other_handle.ball_positions.read().expect("ball_positions read lock");
        let err = reg
            .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Jump)
            .err();
        assert_eq!(
            err,
            Some(SystemActivationError::WaitRejectedWhileHoldingLocks {
                solar_system_id: JITA_SYSTEM_ID,
            })
        );
    }

    // 3. Holding DB write lock (RANK_WORLD_INNER) must immediately reject gate wait.
    {
        let res = db.tx("r1_03_hold_db", |_wtx| {
            let err = reg
                .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Jump)
                .err();
            assert_eq!(
                err,
                Some(SystemActivationError::WaitRejectedWhileHoldingLocks {
                    solar_system_id: JITA_SYSTEM_ID,
                })
            );
            Ok::<_, eve_db::TxError>(())
        });
        assert!(res.is_ok());
    }

    pub_gate.release();
    let h = w1.await.unwrap().expect("owner completes cleanly");
    drop((h, other_handle));
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    assert!(reg.stop_system(OTHER_SYS_ID).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_01_wouldblock_timeout_and_provider_failure_leave_zero_orphans() {
    struct FailingProvider;
    impl SystemContentProvider for FailingProvider {
        fn name(&self) -> &'static str {
            "failing_provider"
        }

        fn seed(&self, _ctx: &mut SystemContentSeedContext<'_>) -> Result<(), String> {
            Err("simulated provider seed failure".to_string())
        }
    }

    // Case A: ContentProvider seed failure fails before spawning and rolls back Loading -> Cold.
    let db_a = Arc::new(eve_db::WorldRepository::new_empty());
    let reg_a = new_test_registry_with_db(Arc::clone(&db_a));
    assert_eq!(
        reg_a.register_content_provider(Arc::new(FailingProvider)),
        Ok(true)
    );
    let err_a = reg_a
        .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
        .err();
    assert_eq!(
        err_a,
        Some(SystemActivationError::ContentProviderFailed {
            solar_system_id: JITA_SYSTEM_ID,
            provider: "failing_provider".to_string(),
            message: "simulated provider seed failure".to_string(),
        })
    );
    assert_eq!(
        reg_a.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Cold
    );
    assert_eq!(reg_a.active_systems_count(), 0);
    assert!(reg_a.last_wake_reason(JITA_SYSTEM_ID).is_none());
    assert!(super::celestials::db_ballpark_entry_for_test(&db_a, JITA_SYSTEM_ID).is_none());

    // Case B: Publish WouldBlock / contention shuts down unregistered handle and rolls back cleanly.
    let db_b = Arc::new(eve_db::WorldRepository::new_empty());
    let reg_b = new_test_registry_with_db(Arc::clone(&db_b));
    reg_b.set_force_publish_wouldblock_for_test(true);
    let err_b = reg_b
        .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
        .err();
    assert_eq!(
        err_b,
        Some(SystemActivationError::ConcurrentActivationAborted {
            solar_system_id: JITA_SYSTEM_ID,
        })
    );
    assert_eq!(
        reg_b.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Cold
    );
    assert!(reg_b.get_handle(JITA_SYSTEM_ID).is_none());
    assert_eq!(reg_b.active_systems_count(), 0);
    assert!(reg_b.last_wake_reason(JITA_SYSTEM_ID).is_none());
    assert!(super::celestials::db_ballpark_entry_for_test(&db_b, JITA_SYSTEM_ID).is_none());

    // Subsequent normal wake succeeds cleanly after rollback.
    let h_after = reg_b
        .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
        .expect("wake after publish rollback succeeds");
    assert_eq!(reg_b.current_system_generation(JITA_SYSTEM_ID), Some(2));
    drop(h_after);
    assert!(reg_b.stop_system(JITA_SYSTEM_ID).await);

    // Case C: Waiter gate timeout fails closed without disrupting owner activation.
    let pub_gate = TestGate::new();
    let pub_gate_hook = Arc::clone(&pub_gate);
    reg_b.set_before_publish_hook_for_test(Some(Arc::new(move |sys_id, _| {
        if sys_id == JITA_SYSTEM_ID {
            pub_gate_hook.enter_and_wait();
        }
    })));
    reg_b.set_gate_wait_timeout_for_test(Some(std::time::Duration::from_millis(40)));

    let reg_owner = Arc::clone(&reg_b);
    let owner_task = tokio::task::spawn_blocking(move || {
        reg_owner.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Jump)
    });
    let wait_gate = Arc::clone(&pub_gate);
    tokio::task::spawn_blocking(move || wait_gate.wait_until_entered())
        .await
        .unwrap();

    let reg_waiter = Arc::clone(&reg_b);
    let waiter_res = tokio::task::spawn_blocking(move || {
        reg_waiter.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::LoginInSpace)
    })
    .await
    .unwrap();
    assert_eq!(
        waiter_res.err(),
        Some(SystemActivationError::ConcurrentActivationAborted {
            solar_system_id: JITA_SYSTEM_ID,
        })
    );

    pub_gate.release();
    let owner_h = owner_task.await.unwrap().expect("owner still finishes cleanly");
    assert_eq!(reg_b.current_system_generation(JITA_SYSTEM_ID), Some(3));
    drop(owner_h);
    assert!(reg_b.stop_system(JITA_SYSTEM_ID).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_02_publish_and_stop_keep_wake_reason_generation_consistent() {
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(db);

    let h1 = reg
        .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::LoginInSpace)
        .expect("gen 1");
    assert_eq!(
        reg.last_wake_reason_with_generation(JITA_SYSTEM_ID),
        Some((
            1,
            SystemWakeReason::SessionArrival(SessionArrivalWakeReason::LoginInSpace),
        ))
    );
    drop(h1);
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    assert_eq!(reg.last_wake_reason(JITA_SYSTEM_ID), None);

    let h2 = reg
        .wake_for_cluster_tick(JITA_SYSTEM_ID, ClusterTickWakeReason::SafeLogoffCompleted)
        .expect("gen 2");
    assert_eq!(
        reg.last_wake_reason_with_generation(JITA_SYSTEM_ID),
        Some((
            2,
            SystemWakeReason::ClusterTick(ClusterTickWakeReason::SafeLogoffCompleted),
        ))
    );
    drop(h2);
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    assert_eq!(reg.last_wake_reason(JITA_SYSTEM_ID), None);

    // Preempted gen 3 cannot overwrite cleared/newer gen 4 wake reason on late publish.
    let gate = TestGate::new();
    let gate_hook = Arc::clone(&gate);
    reg.set_before_publish_hook_for_test(Some(Arc::new(move |sys_id, lifecycle_gen| {
        if sys_id == JITA_SYSTEM_ID && lifecycle_gen == 3 {
            gate_hook.enter_and_wait();
        }
    })));
    let reg_g3 = Arc::clone(&reg);
    let g3_task = tokio::task::spawn_blocking(move || {
        reg_g3.wake_for_gm_command(JITA_SYSTEM_ID, "/wake jita")
    });
    let wait_g3 = Arc::clone(&gate);
    tokio::task::spawn_blocking(move || wait_g3.wait_until_entered())
        .await
        .unwrap();

    assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    assert_eq!(reg.last_wake_reason(JITA_SYSTEM_ID), None);

    reg.set_before_publish_hook_for_test(None);
    let h4 = reg
        .wake_for_cluster_tick(JITA_SYSTEM_ID, ClusterTickWakeReason::DisconnectedShip)
        .expect("gen 4");
    gate.release();
    assert_eq!(
        g3_task.await.unwrap().err(),
        Some(SystemActivationError::ConcurrentActivationAborted {
            solar_system_id: JITA_SYSTEM_ID,
        })
    );
    assert_eq!(
        reg.last_wake_reason_with_generation(JITA_SYSTEM_ID),
        Some((
            4,
            SystemWakeReason::ClusterTick(ClusterTickWakeReason::DisconnectedShip),
        ))
    );
    drop(h4);
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_01_already_live_handoff_does_not_drop_concurrent_stop() {
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(db);

    let h1 = reg
        .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::LoginInSpace)
        .expect("gen 1");
    let h1_bp = Arc::clone(&h1.handle_ref_token);

    let stop_gate = TestGate::new();
    let stop_gate_hook = Arc::clone(&stop_gate);
    reg.set_before_stop_finish_hook_for_test(Some(Arc::new(move |sys_id, lifecycle_gen| {
        if sys_id == JITA_SYSTEM_ID && lifecycle_gen == 1 {
            stop_gate_hook.enter_and_wait();
        }
    })));

    let reg_stop = Arc::clone(&reg);
    let stop_task = tokio::spawn(async move { reg_stop.stop_system(JITA_SYSTEM_ID).await });
    let wait_stop = Arc::clone(&stop_gate);
    tokio::task::spawn_blocking(move || wait_stop.wait_until_entered())
        .await
        .unwrap();
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Stopping
    );

    // Concurrent wake while stopping re-reads the slot rather than handing back the closing handle.
    let reg_wake = Arc::clone(&reg);
    let wake_task = tokio::task::spawn_blocking(move || {
        reg_wake.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::CloneJump)
    });
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    stop_gate.release();

    assert!(stop_task.await.unwrap());
    assert!(h1.cmd_tx.is_closed());
    let h2 = wake_task
        .await
        .unwrap()
        .expect("wake resumes after Stopping -> Cold");
    assert!(!Arc::ptr_eq(&h2.handle_ref_token, &h1_bp));
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), Some(2));
    drop((h1, h2));
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn generation_race_stop_and_rewake_discards_stale_completion_cleanly() {
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(Arc::clone(&db));

    let stale_gate = TestGate::new();
    let stale_gate_hook = Arc::clone(&stale_gate);
    reg.set_before_publish_hook_for_test(Some(Arc::new(move |sys_id, lifecycle_gen| {
        if sys_id == JITA_SYSTEM_ID && lifecycle_gen == 1 {
            stale_gate_hook.enter_and_wait();
        }
    })));

    let reg_gen1 = Arc::clone(&reg);
    let gen1_task = tokio::task::spawn_blocking(move || {
        reg_gen1.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::LoginInSpace)
    });

    let wait_gen1 = Arc::clone(&stale_gate);
    tokio::task::spawn_blocking(move || wait_gen1.wait_until_entered())
        .await
        .unwrap();
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Loading
    );
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), Some(1));

    // Stop generation 1 and immediately re-wake generation 2 while generation 1 is still finishing.
    reg.set_before_publish_hook_for_test(None);
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Cold
    );

    let h2 = reg
        .wake_for_cluster_tick(
            JITA_SYSTEM_ID,
            ClusterTickWakeReason::MobileWarpDisruptorActivation,
        )
        .expect("rewake generation 2 succeeds immediately");
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), Some(2));

    // Allow stale generation 1 completion to attempt publish -> must be discarded cleanly.
    stale_gate.release();
    let gen1_res = gen1_task.await.unwrap();
    assert_eq!(
        gen1_res.err(),
        Some(SystemActivationError::ConcurrentActivationAborted {
            solar_system_id: JITA_SYSTEM_ID,
        })
    );

    assert_eq!(reg.discarded_stale_completions_for_test(), 1);
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), Some(2));
    assert!(Arc::ptr_eq(
        &reg.get_handle(JITA_SYSTEM_ID).unwrap().handle_ref_token,
        &h2.handle_ref_token
    ));
    assert_eq!(
        reg.last_wake_reason_with_generation(JITA_SYSTEM_ID),
        Some((
            2,
            SystemWakeReason::ClusterTick(ClusterTickWakeReason::MobileWarpDisruptorActivation),
        ))
    );
    let db_bp = super::celestials::db_ballpark_entry_for_test(&db, JITA_SYSTEM_ID).unwrap();
    assert!(Arc::ptr_eq(&db_bp.upgrade().unwrap(), &h2.handle_ref_token));

    drop(h2);
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bf01_real_publish_contention_and_higher_rank_lock_fail_closed_without_wedging() {
    const OTHER_SYS_ID: SolarSystemId = 30_000_144;
    const COLD_LEAF_SYS_ID: SolarSystemId = 30_000_145;
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(Arc::clone(&db));
    let other_handle = reg
        .wake_for_session_arrival(OTHER_SYS_ID, SessionArrivalWakeReason::LoginInSpace)
        .expect("other system wakes");

    // Part A: Calling wake on a Cold system while holding >= RANK_SYSTEM_REGISTRY
    // (RANK_WORLD_INNER=40, RANK_LEAF=100) fails closed with
    // WaitRejectedWhileHoldingLocks even under simultaneous systems.read() contention,
    // without panicking on telemetry/cluster_nodes locks and without wedging the slot.
    {
        let _sys_read = reg.systems.read().expect("registry read guard");
        let _bp_read = other_handle.ball_positions.read().expect("ball_positions read guard");
        assert_eq!(
            reg.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Jump)
                .err(),
            Some(SystemActivationError::WaitRejectedWhileHoldingLocks {
                solar_system_id: JITA_SYSTEM_ID,
            })
        );
        assert_eq!(
            reg.system_lifecycle_state(JITA_SYSTEM_ID),
            SystemLifecycleState::Cold
        );
    }
    {
        let res = db.tx("bf01_world_inner", |_wtx| {
            assert_eq!(
                reg.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Jump)
                    .err(),
                Some(SystemActivationError::WaitRejectedWhileHoldingLocks {
                    solar_system_id: JITA_SYSTEM_ID,
                })
            );
            Ok::<_, eve_db::TxError>(())
        });
        assert!(res.is_ok());
        assert_eq!(
            reg.system_lifecycle_state(JITA_SYSTEM_ID),
            SystemLifecycleState::Cold
        );
    }
    {
        let _leaf_read = reg.lifecycle_telemetry.read().expect("telemetry read guard");
        assert_eq!(
            reg.wake_for_session_arrival(COLD_LEAF_SYS_ID, SessionArrivalWakeReason::Jump)
                .err(),
            Some(SystemActivationError::WaitRejectedWhileHoldingLocks {
                solar_system_id: COLD_LEAF_SYS_ID,
            })
        );
        assert_eq!(
            reg.system_lifecycle_state(COLD_LEAF_SYS_ID),
            SystemLifecycleState::Cold
        );
    }

    // Part B: Real systems.read() contention during publish_loading_slot blocks cleanly on
    // ranked systems.write() without failing spuriously or wedging Loading.
    let pub_gate = TestGate::new();
    let pub_gate_hook = Arc::clone(&pub_gate);
    reg.set_before_publish_hook_for_test(Some(Arc::new(move |sys_id, _| {
        if sys_id == JITA_SYSTEM_ID {
            pub_gate_hook.enter_and_wait();
        }
    })));

    let reg_wake = Arc::clone(&reg);
    let wake_task = tokio::task::spawn_blocking(move || {
        reg_wake.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
    });
    let pub_wait = Arc::clone(&pub_gate);
    tokio::task::spawn_blocking(move || pub_wait.wait_until_entered())
        .await
        .unwrap();

    let reader_entered = TestGate::new();
    let reader_entered_bg = Arc::clone(&reader_entered);
    let reg_reader = Arc::clone(&reg);
    let reader_task = tokio::task::spawn_blocking(move || {
        let _guard = reg_reader.systems.read().expect("real reader contention");
        reader_entered_bg.enter_and_wait();
    });
    let reader_wait = Arc::clone(&reader_entered);
    tokio::task::spawn_blocking(move || reader_wait.wait_until_entered())
        .await
        .unwrap();

    // Release owner publish while reader still holds systems.read(), then release reader.
    pub_gate.release();
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    reader_entered.release();
    reader_task.await.unwrap();

    let jita_h = wake_task
        .await
        .unwrap()
        .expect("publish waits for systems.read() cleanly without WouldBlock");
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Hibernating
    );

    reg.set_before_publish_hook_for_test(None);
    drop((jita_h, other_handle));
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    assert!(reg.stop_system(OTHER_SYS_ID).await);
}

#[test]
fn bf02_tokio_spawn_worker_reuse_on_single_worker_during_stopping() {
    let actor_rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("actor runtime builds");
    let worker_rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("single-worker runtime builds");

    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(db);

    let wait_until_stopping = |reg: Arc<SystemRegistry>| async move {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        // Check the slot map directly without cloning `SystemHandle`, which would temporarily
        // bump `ballpark` strong_count above 3 and cause `evict_idle_systems` to abort eviction.
        while !matches!(
            reg.systems
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(&JITA_SYSTEM_ID),
            Some(lifecycle_sm::SystemLifecycleSlot::Stopping { .. })
        ) {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for Stopping state"
            );
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    };

    // Part A: Eviction -> Stopping on single worker thread -> concurrent tokio::spawn sync + async
    // wakes reuse that exact worker thread without owner_thread false abort or deadlock.
    let h1 = actor_rt.block_on(async {
        reg.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::LoginInSpace)
            .expect("gen 1")
    });
    let h1_cmd_tx = h1.cmd_tx.clone();
    let h1_step_hook = Arc::clone(&h1.before_step_reply_hook_for_test);
    drop(h1);

    let step_gate1 = TestGate::new();
    let step_gate1_hook = Arc::clone(&step_gate1);
    reg.set_before_evict_commit_hook_for_test(Some(Arc::new(move |sys_id, lifecycle_gen| {
        if sys_id == JITA_SYSTEM_ID && lifecycle_gen == 1 {
            let pause_gate = Arc::clone(&step_gate1_hook);
            *h1_step_hook.lock().unwrap() = Some(Box::new(move || {
                pause_gate.enter_and_wait();
            }));
            let (tx1, _rx1) = tokio::sync::oneshot::channel();
            assert!(h1_cmd_tx
                .try_send(SystemCommand::StepManual { dt: 0.1, reply: tx1 })
                .is_ok());
            step_gate1_hook.wait_until_entered();
        }
    })));

    worker_rt.block_on(async {
        let worker_tid = tokio::spawn(async { std::thread::current().id() })
            .await
            .unwrap();
        let reg_evict = Arc::clone(&reg);
        let evict_task = tokio::spawn(async move {
            assert_eq!(std::thread::current().id(), worker_tid);
            reg_evict.evict_idle_systems(0).await
        });
        wait_until_stopping(Arc::clone(&reg)).await;

        let reg_async = Arc::clone(&reg);
        let async_wake = tokio::spawn(async move {
            reg_async
                .wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Jump)
                .await
        });
        let reg_sync = Arc::clone(&reg);
        let sync_wake = tokio::spawn(async move {
            reg_sync.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
        });

        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        assert_eq!(
            reg.system_lifecycle_state(JITA_SYSTEM_ID),
            SystemLifecycleState::Stopping
        );
        step_gate1.release();

        assert_eq!(evict_task.await.unwrap(), vec![JITA_SYSTEM_ID]);
        let h2_a = async_wake
            .await
            .unwrap()
            .expect("async wake during eviction succeeds");
        let h2_b = sync_wake
            .await
            .unwrap()
            .expect("sync block_in_place wake during eviction succeeds");
        assert!(Arc::ptr_eq(&h2_a.handle_ref_token, &h2_b.handle_ref_token));
        assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), Some(2));
        drop((h2_a, h2_b));
    });
    reg.set_before_evict_commit_hook_for_test(None);

    // Part B: stop_system -> Stopping on single worker thread -> concurrent tokio::spawn sync + async wakes.
    // Re-wake gen 2 on actor_rt first so its actor stays paused on actor_rt during stop_system on worker_rt.
    worker_rt.block_on(async {
        assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    });
    let h2 = actor_rt.block_on(async {
        reg.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::LoginInSpace)
            .expect("gen 3")
    });
    let step_gate2 = TestGate::new();
    let step_gate2_hook = Arc::clone(&step_gate2);
    *h2.before_step_reply_hook_for_test.lock().unwrap() = Some(Box::new(move || {
        step_gate2_hook.enter_and_wait();
    }));
    let (tx2, _rx2) = tokio::sync::oneshot::channel();
    assert!(h2
        .cmd_tx
        .try_send(SystemCommand::StepManual { dt: 0.1, reply: tx2 })
        .is_ok());
    step_gate2.wait_until_entered();
    drop(h2);

    worker_rt.block_on(async {
        let reg_stop = Arc::clone(&reg);
        let stop_task = tokio::spawn(async move { reg_stop.stop_system(JITA_SYSTEM_ID).await });
        wait_until_stopping(Arc::clone(&reg)).await;

        let reg_async2 = Arc::clone(&reg);
        let async_wake2 = tokio::spawn(async move {
            reg_async2
                .wake_for_session_arrival_async(
                    JITA_SYSTEM_ID,
                    SessionArrivalWakeReason::CloneJump,
                )
                .await
        });
        let reg_sync2 = Arc::clone(&reg);
        let sync_wake2 = tokio::spawn(async move {
            reg_sync2.wake_for_session_arrival(
                JITA_SYSTEM_ID,
                SessionArrivalWakeReason::LoginInSpace,
            )
        });

        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        assert_eq!(
            reg.system_lifecycle_state(JITA_SYSTEM_ID),
            SystemLifecycleState::Stopping
        );
        step_gate2.release();

        assert!(stop_task.await.unwrap());
        let h4_a = async_wake2
            .await
            .unwrap()
            .expect("async wake during stop succeeds");
        let h4_b = sync_wake2
            .await
            .unwrap()
            .expect("sync wake during stop succeeds");
        assert!(Arc::ptr_eq(&h4_a.handle_ref_token, &h4_b.handle_ref_token));
        assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), Some(4));
        drop((h4_a, h4_b));
        assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    });
}

#[test]
fn bf02_current_thread_runtime_async_wake_succeeds_and_sync_wait_fails_closed() {
    struct NotifyWaker(Arc<tokio::sync::Notify>);
    impl std::task::Wake for NotifyWaker {
        fn wake(self: Arc<Self>) {
            self.0.notify_one();
        }
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current_thread runtime builds");

    rt.block_on(async {
        let db = Arc::new(eve_db::WorldRepository::new_empty());
        let reg = new_test_registry_with_db(db);

        let h1 = reg
            .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::LoginInSpace)
            .expect("cold wake on current_thread succeeds");
        drop(h1);

        let wake_notify = Arc::new(tokio::sync::Notify::new());
        let waker = std::task::Waker::from(Arc::new(NotifyWaker(Arc::clone(&wake_notify))));
        let mut stop_fut = std::pin::pin!(reg.stop_system(JITA_SYSTEM_ID));
        assert!(stop_fut
            .as_mut()
            .poll(&mut std::task::Context::from_waker(&waker))
            .is_pending());
        assert_eq!(
            reg.system_lifecycle_state(JITA_SYSTEM_ID),
            SystemLifecycleState::Stopping
        );

        // Synchronous wait on a Pending gate under current_thread must fail closed immediately
        // instead of blocking the sole executor thread.
        assert_eq!(
            reg.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Jump)
                .err(),
            Some(SystemActivationError::ConcurrentActivationAborted {
                solar_system_id: JITA_SYSTEM_ID,
            })
        );

        // Async wake on the same current_thread runtime awaits SettledToCold and wakes gen 2 cleanly.
        let drive_stop = async {
            loop {
                let notified = wake_notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if let std::task::Poll::Ready(stopped) =
                    stop_fut.as_mut().poll(&mut std::task::Context::from_waker(&waker))
                {
                    return stopped;
                }
                notified.await;
            }
        };
        let (stopped, wake_res) = tokio::join!(
            drive_stop,
            reg.wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Jump)
        );
        assert!(stopped);
        let h2 = wake_res.expect("async wake on current_thread settles cleanly");
        assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), Some(2));
        drop(h2);
        assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shared_world_repository_multi_registry_and_pointer_clear_isolation() {
    const OTHER_SYS_ID: SolarSystemId = 30_000_144;
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg1 = new_test_registry_with_db(Arc::clone(&db));

    let h_other = reg1
        .wake_for_session_arrival(OTHER_SYS_ID, SessionArrivalWakeReason::LoginInSpace)
        .expect("reg1 gen 1");
    let h_jita = reg1
        .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
        .expect("reg1 gen 2");
    assert_eq!(reg1.current_system_generation(JITA_SYSTEM_ID), Some(2));
    drop(h_jita);
    assert!(reg1.stop_system(JITA_SYSTEM_ID).await);
    assert!(super::celestials::db_ballpark_entry_for_test(&db, JITA_SYSTEM_ID).is_none());

    // Second SystemRegistry sharing the same WorldRepository wakes cleanly and overwrites
    // the weak DB ballpark entry for OTHER_SYS_ID without collision.
    let reg2 = new_test_registry_with_db(Arc::clone(&db));
    let h2_other = reg2
        .wake_for_session_arrival(OTHER_SYS_ID, SessionArrivalWakeReason::Jump)
        .expect("reg2 replaces live DB ballpark cleanly");
    let h2_jita = reg2
        .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Jump)
        .expect("reg2 wakes previously stopped system cleanly");
    assert_eq!(reg2.current_system_generation(OTHER_SYS_ID), Some(3));
    assert_eq!(reg2.current_system_generation(JITA_SYSTEM_ID), Some(4));

    let db_other = super::celestials::db_ballpark_entry_for_test(&db, OTHER_SYS_ID).unwrap();
    assert!(Arc::ptr_eq(&db_other.upgrade().unwrap(), &h2_other.handle_ref_token));
    let db_jita = super::celestials::db_ballpark_entry_for_test(&db, JITA_SYSTEM_ID).unwrap();
    assert!(Arc::ptr_eq(&db_jita.upgrade().unwrap(), &h2_jita.handle_ref_token));

    // Stopping reg1's older handle must NOT clear reg2's newer DB ballpark pointer.
    drop(h_other);
    assert!(reg1.stop_system(OTHER_SYS_ID).await);
    let db_other_after_reg1 =
        super::celestials::db_ballpark_entry_for_test(&db, OTHER_SYS_ID).unwrap();
    assert!(Arc::ptr_eq(
        &db_other_after_reg1.upgrade().unwrap(),
        &h2_other.handle_ref_token
    ));

    // Stopping reg2's matching handles clears both entries cleanly.
    drop((h2_other, h2_jita));
    assert!(reg2.stop_system(OTHER_SYS_ID).await);
    assert!(reg2.stop_system(JITA_SYSTEM_ID).await);
    assert!(super::celestials::db_ballpark_entry_for_test(&db, OTHER_SYS_ID).is_none());
    assert!(super::celestials::db_ballpark_entry_for_test(&db, JITA_SYSTEM_ID).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p2_cancelled_stop_completes_and_closed_handle_generation_and_drop_order() {
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(Arc::clone(&db));

    // Part A: Closed Live handle reports Cold AND None generation consistently.
    let dead_handle = dummy_system_handle(JITA_SYSTEM_ID);
    assert!(dead_handle.cmd_tx.is_closed());
    reg.replace_live_handle_for_test(JITA_SYSTEM_ID, dead_handle);
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Cold
    );
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), None);

    // Subsequent wake allocates generation 2 and replaces the terminated Live slot cleanly.
    let h1 = reg
        .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
        .expect("wake over closed handle succeeds");
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), Some(2));

    // Part B1: Dropping a stop_system caller future while the actor mailbox is full does NOT cancel
    // or roll back Stopping -> Live; the spawned stop task keeps DB ballpark intact until ShutdownActor
    // sends, lets a concurrent stop_system wait on the gate, and drives teardown cleanly to Cold.
    let step_gate1 = TestGate::new();
    let step_gate1_hook = Arc::clone(&step_gate1);
    *h1.before_step_reply_hook_for_test.lock().unwrap() = Some(Box::new(move || {
        step_gate1_hook.enter_and_wait();
    }));
    let (tx1, _rx1) = tokio::sync::oneshot::channel();
    assert!(h1
        .cmd_tx
        .try_send(SystemCommand::StepManual { dt: 0.1, reply: tx1 })
        .is_ok());
    let wait_step1 = Arc::clone(&step_gate1);
    tokio::task::spawn_blocking(move || wait_step1.wait_until_entered())
        .await
        .unwrap();

    let mut drain_rxs = Vec::new();
    loop {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if h1
            .cmd_tx
            .try_send(SystemCommand::StepManual { dt: 0.0, reply: tx })
            .is_err()
        {
            break;
        }
        drain_rxs.push(rx);
    }

    let h1_weak = Arc::downgrade(&h1.handle_ref_token);
    let h1_cmd_tx = h1.cmd_tx.clone();
    drop(h1);

    tokio::select! {
        _ = reg.stop_system(JITA_SYSTEM_ID) => panic!("stop_system should block on full mailbox"),
        _ = tokio::time::sleep(std::time::Duration::from_millis(25)) => {}
    }

    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Stopping
    );
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), Some(2));
    assert!(!h1_cmd_tx.is_closed());
    assert!(super::celestials::db_ballpark_entry_for_test(&db, JITA_SYSTEM_ID).is_some());

    let reg_stop2 = Arc::clone(&reg);
    let stop2 = tokio::spawn(async move { reg_stop2.stop_system(JITA_SYSTEM_ID).await });
    tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    assert!(!stop2.is_finished());

    step_gate1.release();
    for rx in drain_rxs {
        let _ = rx.await;
    }

    assert!(stop2.await.unwrap());
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Cold
    );
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), None);
    assert!(h1_cmd_tx.is_closed());
    assert!(
        h1_weak.upgrade().is_none(),
        "actor handle_ref_token Arc must be fully dropped when spawned stop settles"
    );
    assert!(super::celestials::db_ballpark_entry_for_test(&db, JITA_SYSTEM_ID).is_none());
    assert!(!reg.stop_system(JITA_SYSTEM_ID).await);

    // Part B2: Dropping stop_system AFTER ShutdownActor is sent completes to Cold without a second
    // stop_system call, clears DB ballpark once, and unblocks a concurrent wake for gen 4.
    let h2 = reg
        .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::LoginInSpace)
        .expect("wake gen 3 succeeds");
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), Some(3));
    let step_gate2 = TestGate::new();
    let step_gate2_hook = Arc::clone(&step_gate2);
    *h2.before_step_reply_hook_for_test.lock().unwrap() = Some(Box::new(move || {
        step_gate2_hook.enter_and_wait();
    }));
    let (tx2, _rx2) = tokio::sync::oneshot::channel();
    assert!(h2
        .cmd_tx
        .try_send(SystemCommand::StepManual { dt: 0.1, reply: tx2 })
        .is_ok());
    let wait_step2 = Arc::clone(&step_gate2);
    tokio::task::spawn_blocking(move || wait_step2.wait_until_entered())
        .await
        .unwrap();

    let h2_weak = Arc::downgrade(&h2.handle_ref_token);
    let h2_cmd_tx = h2.cmd_tx.clone();
    drop(h2);
    tokio::select! {
        _ = reg.stop_system(JITA_SYSTEM_ID) => panic!("stop_system should wait for paused actor shutdown reply"),
        _ = tokio::time::sleep(std::time::Duration::from_millis(25)) => {}
    }
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Stopping
    );
    assert!(super::celestials::db_ballpark_entry_for_test(&db, JITA_SYSTEM_ID).is_none());

    let reg_wake = Arc::clone(&reg);
    let wake_task = tokio::task::spawn_blocking(move || {
        reg_wake.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Jump)
    });
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    assert!(!wake_task.is_finished());

    step_gate2.release();
    let h3 = wake_task
        .await
        .unwrap()
        .expect("wake resumes once cancelled stop task settles to Cold");
    assert!(h2_cmd_tx.is_closed());
    assert!(
        h2_weak.upgrade().is_none(),
        "actor handle_ref_token Arc must be fully dropped before Stopping settles to Cold"
    );
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), Some(4));
    assert!(!reg
        .recent_lifecycle_transitions()
        .into_iter()
        .any(|rec| rec.from == SystemLifecycleState::Stopping && rec.to == SystemLifecycleState::Live));

    drop(h3);
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bf01_write_lock_cold_and_stopping_races_wait_cleanly() {
    const OTHER_SYS_ID: SolarSystemId = 30_000_144;
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(Arc::clone(&db));

    // 1. Write-lock `Loading` Pending wait: Caller 2 sees Cold in read probe, then enters
    //    `claim_loading_under_write_lock` after Caller 1 inserts Loading -> waits cleanly via `Wait`.
    let probe_gate1 = TestGate::new();
    let probe_hook1 = Arc::clone(&probe_gate1);
    let fired1 = Arc::new(AtomicBool::new(false));
    let fired1_hook = Arc::clone(&fired1);
    reg.set_after_read_probe_hook_for_test(Some(Arc::new(move |sys_id| {
        if sys_id == JITA_SYSTEM_ID
            && !fired1_hook.swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            probe_hook1.enter_and_wait();
        }
    })));
    let reg_c2 = Arc::clone(&reg);
    let c2_load = tokio::task::spawn_blocking(move || {
        reg_c2.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Jump)
    });
    let wait_probe1 = Arc::clone(&probe_gate1);
    tokio::task::spawn_blocking(move || wait_probe1.wait_until_entered())
        .await
        .unwrap();
    reg.set_after_read_probe_hook_for_test(None);

    let pub_gate1 = TestGate::new();
    let pub_hook1 = Arc::clone(&pub_gate1);
    reg.set_before_publish_hook_for_test(Some(Arc::new(move |sys_id, _| {
        if sys_id == JITA_SYSTEM_ID {
            pub_hook1.enter_and_wait();
        }
    })));
    let reg_c1 = Arc::clone(&reg);
    let c1_load = tokio::task::spawn_blocking(move || {
        reg_c1.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
    });
    let wait_pub1 = Arc::clone(&pub_gate1);
    tokio::task::spawn_blocking(move || wait_pub1.wait_until_entered())
        .await
        .unwrap();
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Loading
    );

    probe_gate1.release();
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    assert!(!c2_load.is_finished());

    pub_gate1.release();
    let h1 = c1_load.await.unwrap().expect("owner completes gen 1");
    let h2 = c2_load
        .await
        .unwrap()
        .expect("write-lock racer over Loading Pending waits cleanly");
    assert!(Arc::ptr_eq(&h1.handle_ref_token, &h2.handle_ref_token));
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), Some(1));
    reg.set_before_publish_hook_for_test(None);
    drop((h1, h2));
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);

    // 2. Write-lock `Stopping` Pending wait: Caller 2 sees Cold in read probe, then enters
    //    `claim_loading_under_write_lock` while Stopping (Pending) is active.
    let probe_gate2 = TestGate::new();
    let probe_hook2 = Arc::clone(&probe_gate2);
    let fired2 = Arc::new(AtomicBool::new(false));
    let fired2_hook = Arc::clone(&fired2);
    reg.set_after_read_probe_hook_for_test(Some(Arc::new(move |sys_id| {
        if sys_id == JITA_SYSTEM_ID
            && !fired2_hook.swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            probe_hook2.enter_and_wait();
        }
    })));
    let reg_c2_stop = Arc::clone(&reg);
    let c2_stop = tokio::task::spawn_blocking(move || {
        reg_c2_stop.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Jump)
    });
    let wait_probe2 = Arc::clone(&probe_gate2);
    tokio::task::spawn_blocking(move || wait_probe2.wait_until_entered())
        .await
        .unwrap();
    reg.set_after_read_probe_hook_for_test(None);

    let h_tmp = reg
        .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
        .expect("wake gen 2");
    drop(h_tmp);
    let stop_gate = TestGate::new();
    let stop_hook = Arc::clone(&stop_gate);
    reg.set_before_stop_finish_hook_for_test(Some(Arc::new(move |sys_id, _| {
        if sys_id == JITA_SYSTEM_ID {
            stop_hook.enter_and_wait();
        }
    })));
    let reg_stop = Arc::clone(&reg);
    let stop_task = tokio::spawn(async move { reg_stop.stop_system(JITA_SYSTEM_ID).await });
    let wait_stop = Arc::clone(&stop_gate);
    tokio::task::spawn_blocking(move || wait_stop.wait_until_entered())
        .await
        .unwrap();
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Stopping
    );

    probe_gate2.release();
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    assert!(!c2_stop.is_finished());

    stop_gate.release();
    assert!(stop_task.await.unwrap());
    let h3 = c2_stop
        .await
        .unwrap()
        .expect("write-lock racer over Stopping Pending waits and wakes gen 3 cleanly");
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), Some(3));
    reg.set_before_stop_finish_hook_for_test(None);
    drop(h3);
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);

    // 3. Write-lock `Stopping` race after caller future drops mid-drain still waits on Pending gate.
    let probe_gate3 = TestGate::new();
    let probe_hook3 = Arc::clone(&probe_gate3);
    let fired3 = Arc::new(AtomicBool::new(false));
    let fired3_hook = Arc::clone(&fired3);
    reg.set_after_read_probe_hook_for_test(Some(Arc::new(move |sys_id| {
        if sys_id == JITA_SYSTEM_ID
            && !fired3_hook.swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            probe_hook3.enter_and_wait();
        }
    })));
    let reg_c2_drain = Arc::clone(&reg);
    let c2_drain = tokio::task::spawn_blocking(move || {
        reg_c2_drain
            .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::LoginInSpace)
    });
    let wait_probe3 = Arc::clone(&probe_gate3);
    tokio::task::spawn_blocking(move || wait_probe3.wait_until_entered())
        .await
        .unwrap();
    reg.set_after_read_probe_hook_for_test(None);

    let h4 = reg
        .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
        .expect("wake gen 4");
    let step_gate = TestGate::new();
    let step_hook = Arc::clone(&step_gate);
    *h4.before_step_reply_hook_for_test.lock().unwrap() = Some(Box::new(move || {
        step_hook.enter_and_wait();
    }));
    let (tx4, _rx4) = tokio::sync::oneshot::channel();
    assert!(h4
        .cmd_tx
        .try_send(SystemCommand::StepManual { dt: 0.1, reply: tx4 })
        .is_ok());
    let wait_step4 = Arc::clone(&step_gate);
    tokio::task::spawn_blocking(move || wait_step4.wait_until_entered())
        .await
        .unwrap();
    drop(h4);
    tokio::select! {
        _ = reg.stop_system(JITA_SYSTEM_ID) => panic!("stop_system should pause awaiting ShutdownActor reply"),
        _ = tokio::time::sleep(std::time::Duration::from_millis(25)) => {}
    }

    probe_gate3.release();
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    assert!(!c2_drain.is_finished());

    step_gate.release();
    let h5 = c2_drain
        .await
        .unwrap()
        .expect("write-lock racer over cancelled draining Stopping waits cleanly via gate");
    assert_eq!(reg.current_system_generation(JITA_SYSTEM_ID), Some(5));
    drop(h5);
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);

    // 4. Lower-ranked lock (`RANK_NPC_SPAWNS = 5 < RANK_SYSTEM_REGISTRY`) sampled before
    //    `systems.write()` may still claim Cold systems, but must reject Wait inside write lock.
    let probe_gate4 = TestGate::new();
    let probe_hook4 = Arc::clone(&probe_gate4);
    let fired4 = Arc::new(AtomicBool::new(false));
    let fired4_hook = Arc::clone(&fired4);
    reg.set_after_read_probe_hook_for_test(Some(Arc::new(move |sys_id| {
        if sys_id == JITA_SYSTEM_ID
            && !fired4_hook.swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            probe_hook4.enter_and_wait();
        }
    })));
    let reg_npc = Arc::clone(&reg);
    let npc_task = tokio::task::spawn_blocking(move || {
        let npc_lock: RankedMutex<(), { eve_db::lock_rank::RANK_NPC_SPAWNS }> =
            RankedMutex::new(());
        let _npc_guard = npc_lock.lock().unwrap();
        let other_h = reg_npc
            .wake_for_session_arrival(OTHER_SYS_ID, SessionArrivalWakeReason::Undock)
            .expect("Cold claim under RANK_NPC_SPAWNS < RANK_SYSTEM_REGISTRY succeeds");
        drop(other_h);
        reg_npc.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Jump)
    });
    let wait_probe4 = Arc::clone(&probe_gate4);
    tokio::task::spawn_blocking(move || wait_probe4.wait_until_entered())
        .await
        .unwrap();
    reg.set_after_read_probe_hook_for_test(None);

    let pub_gate4 = TestGate::new();
    let pub_hook4 = Arc::clone(&pub_gate4);
    reg.set_before_publish_hook_for_test(Some(Arc::new(move |sys_id, _| {
        if sys_id == JITA_SYSTEM_ID {
            pub_hook4.enter_and_wait();
        }
    })));
    let reg_owner4 = Arc::clone(&reg);
    let owner4 = tokio::task::spawn_blocking(move || {
        reg_owner4.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
    });
    let wait_pub4 = Arc::clone(&pub_gate4);
    tokio::task::spawn_blocking(move || wait_pub4.wait_until_entered())
        .await
        .unwrap();

    probe_gate4.release();
    assert_eq!(
        npc_task.await.unwrap().err(),
        Some(SystemActivationError::WaitRejectedWhileHoldingLocks {
            solar_system_id: JITA_SYSTEM_ID,
        })
    );

    pub_gate4.release();
    reg.set_before_publish_hook_for_test(None);
    drop(owner4.await.unwrap().unwrap());
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    assert!(reg.stop_system(OTHER_SYS_ID).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bf03_full_mailbox_unregistered_handle_shutdown() {
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(Arc::clone(&db));

    // `shutdown_unregistered_handle` spawns async delivery when the mailbox is full.
    let h2 = reg
        .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Jump)
        .expect("wake gen 1");
    let step_gate = TestGate::new();
    let step_hook = Arc::clone(&step_gate);
    *h2.before_step_reply_hook_for_test.lock().unwrap() = Some(Box::new(move || {
        step_hook.enter_and_wait();
    }));
    let (tx_pause, _rx_pause) = tokio::sync::oneshot::channel();
    assert!(h2
        .cmd_tx
        .try_send(SystemCommand::StepManual {
            dt: 0.1,
            reply: tx_pause,
        })
        .is_ok());
    let wait_step = Arc::clone(&step_gate);
    tokio::task::spawn_blocking(move || wait_step.wait_until_entered())
        .await
        .unwrap();

    let mut drain_rxs = Vec::new();
    loop {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if h2
            .cmd_tx
            .try_send(SystemCommand::StepManual { dt: 0.0, reply: tx })
            .is_err()
        {
            break;
        }
        drain_rxs.push(rx);
    }

    let h2_weak = Arc::downgrade(&h2.handle_ref_token);
    let h2_cmd_tx = h2.cmd_tx.clone();
    reg.replace_live_handle_for_test(JITA_SYSTEM_ID, dummy_system_handle(JITA_SYSTEM_ID));
    reg.shutdown_unregistered_handle(h2);
    assert!(!h2_cmd_tx.is_closed());

    step_gate.release();
    for rx in drain_rxs {
        let _ = rx.await;
    }
    tokio::time::timeout(std::time::Duration::from_secs(2), h2_cmd_tx.closed())
        .await
        .expect("spawned delivery task must drain full mailbox and close actor");
    assert!(h2_weak.upgrade().is_none());
    assert!(!reg.stop_system(JITA_SYSTEM_ID).await);
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Cold
    );
}

#[test]
fn bf04_non_tokio_runtime_helpers_return_none_while_holding_locks() {
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(Arc::clone(&db));

    // Holding DB write lock (`RANK_WORLD_INNER`) on a non-Tokio thread returns None cleanly.
    let db_res = db.tx("bf04_non_tokio_db_write", |_wtx| {
        assert!(matches!(
            reg.try_wake_if_runtime(JITA_SYSTEM_ID, SystemWakeReason::LegacyGetOrSpawn),
            Ok(None)
        ));
        assert!(reg.get_or_spawn_if_runtime(JITA_SYSTEM_ID).is_none());
        Ok::<_, eve_db::TxError>(())
    });
    assert!(db_res.is_ok());

    // Holding `RANK_LEAF` on a non-Tokio thread returns None cleanly.
    let leaf_lock: RankedRwLock<(), { eve_db::lock_rank::RANK_LEAF }> = RankedRwLock::new(());
    {
        let _leaf_guard = leaf_lock.read().unwrap();
        assert!(matches!(
            reg.try_wake_if_runtime(JITA_SYSTEM_ID, SystemWakeReason::LegacyGetOrSpawn),
            Ok(None)
        ));
        assert!(reg.get_or_spawn_if_runtime(JITA_SYSTEM_ID).is_none());
    }

    // Holding `RANK_SYSTEM_REGISTRY` on a non-Tokio thread returns None cleanly.
    {
        let _sys_guard = reg.systems.read().unwrap();
        assert!(matches!(
            reg.try_wake_if_runtime(JITA_SYSTEM_ID, SystemWakeReason::LegacyGetOrSpawn),
            Ok(None)
        ));
        assert!(reg.get_or_spawn_if_runtime(JITA_SYSTEM_ID).is_none());
    }

    // Already-Live system remains accessible on a non-Tokio thread even while holding DB/leaf locks.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let live_handle = rt.block_on(async {
        reg.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
            .expect("wake live handle")
    });
    {
        let _bp_guard = live_handle.ball_positions.read().unwrap();
        let got = reg
            .get_or_spawn_if_runtime(JITA_SYSTEM_ID)
            .expect("live handle returned cleanly off-runtime");
        assert!(Arc::ptr_eq(&got.handle_ref_token, &live_handle.handle_ref_token));
        assert!(matches!(
            reg.try_wake_if_runtime(JITA_SYSTEM_ID, SystemWakeReason::LegacyGetOrSpawn),
            Ok(Some(_))
        ));
    }
    drop(live_handle);
    assert!(rt.block_on(reg.stop_system(JITA_SYSTEM_ID)));
}

fn make_probe_for_lifecycle_test(probe_id: i64, solar_system_id: SolarSystemId) -> crate::router::ActiveScannerProbe {
    crate::router::ActiveScannerProbe {
        probe_id,
        probe_type_id: 30_013,
        owner_char_id: 90_000_001,
        ship_id: 100_000_001,
        launcher_module_id: 0,
        solar_system_id,
        position: [1_000.0, 0.0, 0.0],
        destination: [1_000.0, 0.0, 0.0],
        range_step: 4,
        scan_range_m: 4.0 * crate::services::space_destiny::AU_IN_METERS,
        base_sensor_strength: 40.0,
        max_flight_time_s: 3_600.0,
        launched_at_unix: 1_800_000_000,
        state: 0,
        warp_end_ft: None,
    }
}

fn make_moon_for_lifecycle_test(probe_id: i64, solar_system_id: SolarSystemId) -> crate::router::ActiveMoonSurveyProbe {
    crate::router::ActiveMoonSurveyProbe {
        probe_id,
        probe_type_id: 17_938,
        owner_char_id: 90_000_001,
        solar_system_id,
        hit_moon_id: None,
        arrival_unix_secs: 1_800_000_060,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3q_r2_p1_01_pending_cold_probes_atomic_publish_view_guard_and_closed_restore() {
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(Arc::clone(&db));

    // Seed Cold scanner + moon probes before waking Jita.
    reg.replace_all_scanner_probes_sync(HashMap::from([(
        998_001,
        make_probe_for_lifecycle_test(998_001, JITA_SYSTEM_ID),
    )]));
    reg.replace_all_moon_probes_sync(vec![make_moon_for_lifecycle_test(998_002, JITA_SYSTEM_ID)]);

    // Part A: While Loading pauses before publish, Cold probes remain observable and serialized;
    // upon publish, view() immediately exposes them and clearing/replacing cannot be resurrected.
    let pre_pub_gate = TestGate::new();
    let pre_pub_hook = Arc::clone(&pre_pub_gate);
    let fired = Arc::new(AtomicBool::new(false));
    let fired_hook = Arc::clone(&fired);
    reg.set_before_publish_hook_for_test(Some(Arc::new(move |sys_id, _| {
        if sys_id == JITA_SYSTEM_ID
            && !fired_hook.swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            pre_pub_hook.enter_and_wait();
        }
    })));

    let reg_wake = Arc::clone(&reg);
    let wake_task = tokio::task::spawn_blocking(move || {
        reg_wake.wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
    });
    let wait_gate = Arc::clone(&pre_pub_gate);
    tokio::task::spawn_blocking(move || wait_gate.wait_until_entered())
        .await
        .unwrap();

    // Concurrent lock-held Cold moon push while Loading stays serialized under read_systems_slot_map (`G3Q-R2-P1-02`),
    // while an unlocked concurrent push waits on WaitGate until publish finishes.
    db.with_mut_snapshot(|_| {
        reg.push_moon_probe_for_system_sync(make_moon_for_lifecycle_test(998_003, JITA_SYSTEM_ID));
    });
    assert!(reg.get_scanner_probe(998_001).is_some());
    assert_eq!(reg.snapshot_all_moon_probes().len(), 2);
    let reg_push = Arc::clone(&reg);
    let unlocked_push_task = tokio::task::spawn_blocking(move || {
        reg_push.push_moon_probe_for_system_sync(make_moon_for_lifecycle_test(998_007, JITA_SYSTEM_ID));
    });

    pre_pub_gate.release();
    reg.set_before_publish_hook_for_test(None);
    let h = wake_task.await.unwrap().expect("wake succeeds");
    unlocked_push_task.await.unwrap();
    assert!(h.view().active_scanner_probes.contains_key(&998_001));
    assert_eq!(h.view().active_moon_probes.len(), 3);

    // Replace with empty & step: probes stay gone and are never resurrected.
    assert!(h.replace_scanner_probes_sync(HashMap::new()));
    assert!(h.replace_moon_probes_sync(Vec::new()));
    let _ = h.step_manual(0.1).await;
    assert!(h.view().active_scanner_probes.is_empty());
    assert!(h.view().active_moon_probes.is_empty());
    drop(h);
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);

    // Part B: send_view_preserving_atomic_tidi preserves unconsumed pending_cold_probes even if next view is empty.
    let dummy = dummy_system_handle(JITA_SYSTEM_ID);
    {
        let mut handoff = dummy.pending_cold_probes.lock().unwrap();
        *handoff = super::types::ColdProbeHandoffState::PendingAdoption(super::types::AdoptedColdProbes {
            scanner: HashMap::from([(998_004, make_probe_for_lifecycle_test(998_004, JITA_SYSTEM_ID))]),
            moon: vec![make_moon_for_lifecycle_test(998_005, JITA_SYSTEM_ID)],
            scan_contexts: HashMap::new(),
            scanner_epoch: 0,
            moon_epoch: 0,
            npc_runtime: Arc::default(),
            npc_runtime_epoch: 0,
            npc_spawns: None,
            npc_spawn_entity_ids: Arc::default(),
        });
    }
    super::celestials::send_view_preserving_atomic_tidi(
        &dummy.view_tx,
        &dummy.tidi_factor_bits,
        Some(&dummy.pending_cold_probes),
        SystemView::default(),
    );
    assert!(dummy.view().active_scanner_probes.contains_key(&998_004));
    assert!(dummy.view().active_moon_probes.iter().any(|p| p.probe_id == 998_005));

    // Part C: If actor handoff slot is Closed before publish_loading_slot locks it, probes restore to cold_*.
    reg.replace_all_scanner_probes_sync(HashMap::from([(
        998_006,
        make_probe_for_lifecycle_test(998_006, JITA_SYSTEM_ID),
    )]));
    reg.publish_closed_handle_for_probe_test(JITA_SYSTEM_ID).await;
    assert!(
        reg.cold_scanner_probes
            .read()
            .unwrap()
            .by_system
            .get(&JITA_SYSTEM_ID)
            .is_some_and(|m| m.contains_key(&998_006)),
        "Closed handoff slot must immediately restore Cold probes into cold_scanner_probes"
    );
    assert!(reg.get_scanner_probe(998_006).is_some());
    let _ = reg.stop_system(JITA_SYSTEM_ID).await;
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Cold
    );
}

async fn pause_actor_on_test_gate(
    h: &SystemHandle,
) -> (Arc<TestGate>, tokio::sync::oneshot::Receiver<()>) {
    let g = TestGate::new();
    let hook = Arc::clone(&g);
    let (tx, rx) = tokio::sync::oneshot::channel();
    h.cmd_tx
        .send(SystemCommand::TestAccess {
            op: super::commands::TestAccessOp::new(move |_, _| hook.enter_and_wait()),
            mutated: false,
            reply: tx,
        })
        .await
        .expect("send TestAccess");
    let gw = Arc::clone(&g);
    tokio::task::spawn_blocking(move || gw.wait_until_entered()).await.unwrap();
    (g, rx)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3q_r2_p1_03_locked_replace_all_empty_after_nonempty_clears_when_view_is_empty() {
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(Arc::clone(&db));
    let live_h = reg
        .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
        .expect("wake live handle");

    // Pause the actor task on a blocking TestAccess command so subsequent fire-and-forget writes queue while view() is still empty.
    let (block_gate, rx) = pause_actor_on_test_gate(&live_h).await;

    // Hold DB write lock so replace_all_* uses fire-and-forget enqueue; actor view() stays empty throughout!
    db.with_mut_snapshot(|_| {
        reg.replace_all_scanner_probes_sync(HashMap::from([(
            998_011,
            make_probe_for_lifecycle_test(998_011, JITA_SYSTEM_ID),
        )]));
        reg.replace_all_moon_probes_sync(vec![make_moon_for_lifecycle_test(998_012, JITA_SYSTEM_ID)]);
        assert!(live_h.view().active_scanner_probes.is_empty());
        assert!(live_h.view().active_moon_probes.is_empty());

        reg.replace_all_scanner_probes_sync(HashMap::new());
        reg.replace_all_moon_probes_sync(Vec::new());
        reg.clear_all_probe_scan_contexts_sync();
    });

    block_gate.release();
    rx.await.expect("TestAccess completed");
    // Drain actor mailbox synchronously after unblocking to observe FIFO clear.
    let _ = live_h.step_manual(0.1).await;
    assert!(
        live_h.view().active_scanner_probes.is_empty(),
        "empty replace_all_scanner_probes_sync after queued fire-and-forget must clear actor"
    );
    assert!(
        live_h.view().active_moon_probes.is_empty(),
        "empty replace_all_moon_probes_sync after queued fire-and-forget must clear actor"
    );
    drop(live_h);
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3q_r2_p1_03_stale_stopping_flush_epoch_guard_and_closed_fire_and_forget_returns_false() {
    // Part A: send_unit_cmd_sync_or_fire_and_forget returns false when Full->Closed or leaf-locked Full.
    let (cmd_tx, cmd_rx) = mpsc::channel::<SystemCommand>(1);
    let mut handle = dummy_system_handle(JITA_SYSTEM_ID);
    handle.cmd_tx = cmd_tx;
    let (fill_tx, _) = tokio::sync::oneshot::channel();
    handle
        .cmd_tx
        .try_send(SystemCommand::ClearProbeScanContexts { reply: fill_tx })
        .expect("fill capacity-1 mailbox");

    let leaf: RankedRwLock<(), { eve_db::lock_rank::RANK_LEAF }> = RankedRwLock::new(());
    let h_non_tokio = handle.clone();
    std::thread::spawn(move || {
        let leaf_inner: RankedRwLock<(), { eve_db::lock_rank::RANK_LEAF }> = RankedRwLock::new(());
        let _leaf_guard = leaf_inner.read().unwrap();
        // Leaf-locked Full on a non-Tokio thread with actor_rt_handle == None cannot queue or spawn -> must return false.
        assert!(!h_non_tokio.replace_scanner_probes_sync(HashMap::new()));
    })
    .join()
    .unwrap();
    drop(cmd_rx);
    {
        let _leaf_guard = leaf.read().unwrap();
        assert!(!handle.replace_moon_probes_sync(Vec::new()));
    }

    // Part B: Stale Stopping flush_shutdown_probes with older epoch does NOT resurrect probes over replace_all_*.
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let ctx = crate::router::ServerContext::with_repository(Arc::clone(&db));
    let reg = &ctx.systems;
    let live_h = reg
        .wake_for_session_arrival(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
        .expect("wake live handle");
    assert!(live_h.replace_scanner_probes_sync(HashMap::from([(
        998_021,
        make_probe_for_lifecycle_test(998_021, JITA_SYSTEM_ID),
    )])));
    assert!(live_h.replace_moon_probes_sync(vec![make_moon_for_lifecycle_test(998_022, JITA_SYSTEM_ID)]));

    let (stop_block, _rx_stop) = pause_actor_on_test_gate(&live_h).await;
    let stop_cmd_tx = live_h.cmd_tx.clone();
    drop(live_h);

    let reg_stop = Arc::clone(reg);
    let stop_task = tokio::spawn(async move { reg_stop.stop_system(JITA_SYSTEM_ID).await });
    for _ in 0..100 {
        if reg.system_lifecycle_state(JITA_SYSTEM_ID) == SystemLifecycleState::Stopping {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(
        reg.system_lifecycle_state(JITA_SYSTEM_ID),
        SystemLifecycleState::Stopping
    );

    // Locked non-empty replace -> readers & DB sync see replacement immediately while Stopping.
    db.with_mut_snapshot(|_| {
        reg.replace_all_scanner_probes_sync(HashMap::from([(
            998_099,
            make_probe_for_lifecycle_test(998_099, JITA_SYSTEM_ID),
        )]));
        reg.replace_all_moon_probes_sync(vec![make_moon_for_lifecycle_test(998_100, JITA_SYSTEM_ID)]);
    });
    assert!(reg.get_scanner_probe(998_021).is_none() && reg.get_scanner_probe(998_099).is_some());
    assert!(reg.snapshot_all_moon_probes().iter().any(|p| p.probe_id == 998_100) && !reg.snapshot_all_moon_probes().iter().any(|p| p.probe_id == 998_022));
    crate::services::space_probe_scanning::sync_scanner_probes_to_db(&ctx);
    assert!(ctx.db.with_snapshot(|s| s.sp6_lifecycle.active_scanner_probes.contains_key(&998_099) && !s.sp6_lifecycle.active_scanner_probes.contains_key(&998_021)));
    // Locked empty wipe -> readers & DB sync see empty immediately while Stopping, and older shutdown cmd is ignored.
    db.with_mut_snapshot(|_| {
        reg.replace_all_scanner_probes_sync(HashMap::new());
        reg.replace_all_moon_probes_sync(Vec::new());
    });
    assert!(reg.get_scanner_probe(998_099).is_none() && reg.snapshot_all_moon_probes().is_empty());
    crate::services::space_probe_scanning::sync_scanner_probes_to_db(&ctx);
    assert!(ctx.db.with_snapshot(|s| s.sp6_lifecycle.active_scanner_probes.is_empty()));
    let (st_tx, st_rx) = tokio::sync::oneshot::channel();
    stop_cmd_tx.try_send(SystemCommand::ReplaceScannerProbes { probes: HashMap::from([(998_021, make_probe_for_lifecycle_test(998_021, JITA_SYSTEM_ID))]), epoch: 1, recover_on_late_shutdown: false, reply: st_tx }).unwrap();
    db.with_mut_snapshot(|_| {
        reg.replace_all_scanner_probes_sync(HashMap::from([(998_099, make_probe_for_lifecycle_test(998_099, JITA_SYSTEM_ID))]));
        reg.replace_all_moon_probes_sync(vec![make_moon_for_lifecycle_test(998_100, JITA_SYSTEM_ID)]);
    });

    stop_block.release();
    st_rx.await.unwrap();
    assert!(stop_task.await.unwrap());

    assert!(
        reg.get_scanner_probe(998_021).is_none(),
        "stale Stopping actor flush_shutdown_probes must not resurrect old scanner probes"
    );
    assert!(
        reg.get_scanner_probe(998_099).is_some(),
        "newer replace_all_scanner_probes_sync probe must survive Stopping flush"
    );
    let moons = reg.snapshot_all_moon_probes();
    assert!(!moons.iter().any(|p| p.probe_id == 998_022));
    assert!(moons.iter().any(|p| p.probe_id == 998_100));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3q_r3_p1_01_mid_pass_live_to_cold_preserves_replaced_probes_and_unlocked_timeout_returns_false() {
    // Part A: Unlocked send_unit_cmd_sync_or_fire_and_forget returns false on FailedOrTimedOut (dropped reply).
    let (cmd_tx, mut cmd_rx) = mpsc::channel::<SystemCommand>(4);
    let mut dummy = dummy_system_handle(JITA_SYSTEM_ID);
    dummy.cmd_tx = cmd_tx;
    let dropper = tokio::spawn(async move {
        if let Some(SystemCommand::ReplaceScannerProbes { reply, .. }) = cmd_rx.recv().await {
            drop(reply);
        }
    });
    let dummy_call = dummy.clone();
    let ok = tokio::task::spawn_blocking(move || dummy_call.replace_scanner_probes_sync(HashMap::new()))
        .await
        .unwrap();
    assert!(!ok, "unlocked FailedOrTimedOut must return false, not true");
    dropper.await.unwrap();

    // Part B: Mid-pass Live -> Cold stop preserves replaced scanner & moon probes in cold_*.
    const OTHER_SYS_ID: SolarSystemId = 30_000_144;
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(Arc::clone(&db));
    let h_a = reg
        .wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake Jita");
    let h_b = reg
        .wake_for_session_arrival_async(OTHER_SYS_ID, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake Perimeter");

    // Block B so Pass 1 updates A first, then waits on B.
    let (b_gate_scan, b_rx_scan) = pause_actor_on_test_gate(&h_b).await;

    let reg_rep_scan = Arc::clone(&reg);
    let rep_scan_task = tokio::task::spawn_blocking(move || {
        reg_rep_scan.replace_all_scanner_probes_sync(HashMap::from([
            (998_201, make_probe_for_lifecycle_test(998_201, JITA_SYSTEM_ID)),
            (998_202, make_probe_for_lifecycle_test(998_202, OTHER_SYS_ID)),
        ]));
    });
    for _ in 0..200 {
        if h_a.view().active_scanner_probes.contains_key(&998_201) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(h_a.view().active_scanner_probes.contains_key(&998_201));
    // Transition Jita Live -> Cold mid-pass AFTER Pass 1 dispatched to Jita and BEFORE Pass 2 finishes!
    drop(h_a);
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    b_gate_scan.release();
    b_rx_scan.await.unwrap();
    rep_scan_task.await.unwrap();

    assert!(
        reg.get_scanner_probe(998_201).is_some(),
        "mid-pass Live -> Cold stop must preserve 998_201 in cold_scanner_probes"
    );
    assert_eq!(reg.system_lifecycle_state(JITA_SYSTEM_ID), SystemLifecycleState::Cold);
    assert!(h_b.view().active_scanner_probes.contains_key(&998_202));

    // Same mid-pass Live -> Cold stop preservation check for replace_all_moon_probes_sync.
    let h_a2 = reg
        .wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
        .await
        .expect("rewake Jita");
    let (b_gate_moon, b_rx_moon) = pause_actor_on_test_gate(&h_b).await;

    let reg_rep_moon = Arc::clone(&reg);
    let rep_moon_task = tokio::task::spawn_blocking(move || {
        reg_rep_moon.replace_all_moon_probes_sync(vec![
            make_moon_for_lifecycle_test(998_203, JITA_SYSTEM_ID),
            make_moon_for_lifecycle_test(998_204, OTHER_SYS_ID),
        ]);
    });
    for _ in 0..200 {
        if h_a2.view().active_moon_probes.iter().any(|p| p.probe_id == 998_203) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    drop(h_a2);
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    b_gate_moon.release();
    b_rx_moon.await.unwrap();
    rep_moon_task.await.unwrap();
    assert!(
        reg.snapshot_all_moon_probes()
            .iter()
            .any(|p| p.probe_id == 998_203),
        "mid-pass Live -> Cold stop must preserve 998_203 in cold_moon_probes"
    );
    assert!(h_b.view().active_moon_probes.iter().any(|p| p.probe_id == 998_204));
    drop(h_b);
    assert!(reg.stop_system(OTHER_SYS_ID).await);

    // Part C: Locked-Full rt.spawn recovery writes replaced probes into cold_* when actor shuts down before receiving cmd.
    let h_full = reg
        .wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake Jita for locked Full closed recovery");
    let (full_gate, _rx_full) = pause_actor_on_test_gate(&h_full).await;
    while h_full
        .cmd_tx
        .try_send(SystemCommand::ClearProbeScanContexts {
            reply: tokio::sync::oneshot::channel().0,
        })
        .is_ok()
    {}
    db.with_mut_snapshot(|_| {
        reg.replace_all_scanner_probes_sync(HashMap::from([(
            998_205,
            make_probe_for_lifecycle_test(998_205, JITA_SYSTEM_ID),
        )]));
    });
    drop(h_full);
    let reg_stop = Arc::clone(&reg);
    let stop_task = tokio::spawn(async move { reg_stop.stop_system(JITA_SYSTEM_ID).await });
    for _ in 0..100 {
        if reg.system_lifecycle_state(JITA_SYSTEM_ID) == SystemLifecycleState::Stopping {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    full_gate.release();
    assert!(stop_task.await.unwrap());
    for _ in 0..100 {
        if reg.get_scanner_probe(998_205).is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(
        reg.get_scanner_probe(998_205).is_some(),
        "locked-Full async send closed recovery must preserve 998_205 into cold_scanner_probes"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3q_r3_p1_02_cold_to_live_wake_and_closed_respawn_retry_across_mutators() {
    const SYS_B: SolarSystemId = 30_000_144;
    const SYS_C: SolarSystemId = 30_000_145;
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(Arc::clone(&db));

    // Seed Cold overdue scanner probe + Cold scan context + Cold arrived moon probe across B & C.
    let mut overdue_b = make_probe_for_lifecycle_test(998_301, SYS_B);
    overdue_b.owner_char_id = 777;
    overdue_b.launched_at_unix = 100;
    overdue_b.max_flight_time_s = 10.0;
    overdue_b.state = 1;
    reg.replace_all_scanner_probes_sync(HashMap::from([(998_301, overdue_b)]));

    let mut moon_b = make_moon_for_lifecycle_test(998_302, SYS_B);
    moon_b.arrival_unix_secs = 50;
    let mut moon_c = make_moon_for_lifecycle_test(998_303, SYS_C);
    moon_c.arrival_unix_secs = 50;
    reg.replace_all_moon_probes_sync(vec![moon_b, moon_c]);

    reg.push_probe_scan_context_for_system_sync(
        SYS_B,
        777,
        crate::system_actor::actor_state_types::ActiveProbeScanContext {
            probe_ids: vec![998_301],
            sys_id: SYS_B,
            ship_id: 100_000_001,
            system_epoch: 1,
            online_session_id: Some(1),
            rpc_session_id: 1,
        },
    );

    let h_a = reg
        .wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake Jita");

    let pause_sys_a = |h: &SystemHandle| {
        let gate = TestGate::new();
        let hook = Arc::clone(&gate);
        let (tx, rx) = tokio::sync::oneshot::channel();
        h.cmd_tx
            .try_send(SystemCommand::TestAccess {
                op: super::commands::TestAccessOp::new(move |_, _| {
                    hook.enter_and_wait();
                }),
                mutated: false,
                reply: tx,
            })
            .expect("send TestAccess to Jita");
        (gate, rx)
    };

    // 1. Mid-pass Cold -> Live wake on claim_overdue_scanner_probes_for_char_sync.
    let (a_gate_1, a_rx_1) = pause_sys_a(&h_a);
    let wait_a_1 = Arc::clone(&a_gate_1);
    tokio::task::spawn_blocking(move || wait_a_1.wait_until_entered())
        .await
        .unwrap();
    let max_cap = h_a.cmd_tx.max_capacity();
    let reg_claim = Arc::clone(&reg);
    let claim_task =
        tokio::task::spawn_blocking(move || reg_claim.claim_overdue_scanner_probes_for_char_sync(777, 1_000));
    while h_a.cmd_tx.capacity() == max_cap {
        tokio::task::yield_now().await;
    }
    let h_b = reg
        .wake_for_session_arrival_async(SYS_B, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake SYS_B mid-pass");
    a_gate_1.release();
    a_rx_1.await.unwrap();
    let claimed = claim_task.await.unwrap();
    assert_eq!(claimed.len(), 1, "Pass 2 must catch newly woken SYS_B overdue probe");
    assert_eq!(claimed[0].probe_id, 998_301);
    assert_eq!(h_b.view().active_scanner_probes.get(&998_301).unwrap().state, -1);

    // 2. Mid-pass Cold -> Live wake + ClosedBeforeEnqueue respawn retry on moon & scan-context mutators.
    // Re-seed Cold arrived moon probe on C and check Cold->Live wake for take_matching_probe_scan_context_sync & drain_all_arrived_moon_probes_sync.
    let (a_gate_2, a_rx_2) = pause_sys_a(&h_a);
    let wait_a_2 = Arc::clone(&a_gate_2);
    tokio::task::spawn_blocking(move || wait_a_2.wait_until_entered())
        .await
        .unwrap();
    let reg_drain = Arc::clone(&reg);
    let drain_task =
        tokio::task::spawn_blocking(move || reg_drain.drain_all_arrived_moon_probes_sync(1_000));
    while h_a.cmd_tx.capacity() == max_cap {
        tokio::task::yield_now().await;
    }
    // While Pass 1 blocks on Jita (having snapshotted h_b gen_1):
    // - Stop + respawn SYS_B so h_b gen_1 hits ClosedBeforeEnqueue -> retry gen_2!
    // - Wake Cold SYS_C mid-pass so Pass 2 catches newly woken C!
    drop(h_b);
    assert!(reg.stop_system(SYS_B).await);
    let h_b2 = reg
        .wake_for_session_arrival_async(SYS_B, SessionArrivalWakeReason::Undock)
        .await
        .expect("respawn SYS_B gen_2 mid-pass");
    let h_c = reg
        .wake_for_session_arrival_async(SYS_C, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake SYS_C mid-pass");
    a_gate_2.release();
    a_rx_2.await.unwrap();
    let mut arrived_ids: Vec<i64> = drain_task
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.probe_id)
        .collect();
    arrived_ids.sort_unstable();
    assert_eq!(
        arrived_ids,
        vec![998_302, 998_303],
        "bounded convergence must retry ClosedBeforeEnqueue respawned SYS_B and catch mid-pass Cold->Live SYS_C"
    );
    assert!(h_b2.view().active_moon_probes.is_empty());
    assert!(h_c.view().active_moon_probes.is_empty());

    // Also verify ClosedBeforeEnqueue respawn retry on take_matching_probe_scan_context_sync (B holds ctx 998_321).
    reg.push_probe_scan_context_for_system_sync(
        SYS_B,
        888,
        crate::system_actor::actor_state_types::ActiveProbeScanContext {
            probe_ids: vec![998_321],
            sys_id: SYS_B,
            ship_id: 100_000_002,
            system_epoch: 2,
            online_session_id: Some(2),
            rpc_session_id: 2,
        },
    );
    // Stop SYS_B so stopping preserves moon/scanner, then rewake? Remember scan contexts are ephemeral across stop,
    // so place Cold context on Cold C (after stopping C), wake C mid-pass AND verify take_matching catches C!
    drop(h_c);
    assert!(reg.stop_system(SYS_C).await);
    reg.push_probe_scan_context_for_system_sync(
        SYS_C,
        889,
        crate::system_actor::actor_state_types::ActiveProbeScanContext {
            probe_ids: vec![998_322],
            sys_id: SYS_C,
            ship_id: 100_000_003,
            system_epoch: 3,
            online_session_id: Some(3),
            rpc_session_id: 3,
        },
    );
    let (a_gate_3, a_rx_3) = pause_sys_a(&h_a);
    let wait_a_3 = Arc::clone(&a_gate_3);
    tokio::task::spawn_blocking(move || wait_a_3.wait_until_entered())
        .await
        .unwrap();
    let reg_take_ctx = Arc::clone(&reg);
    let take_ctx_task =
        tokio::task::spawn_blocking(move || reg_take_ctx.take_matching_probe_scan_context_sync(889, &[998_322]));
    while h_a.cmd_tx.capacity() == max_cap {
        tokio::task::yield_now().await;
    }
    let h_c2 = reg
        .wake_for_session_arrival_async(SYS_C, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake SYS_C mid-pass for take_matching");
    a_gate_3.release();
    a_rx_3.await.unwrap();
    let taken_ctx = take_ctx_task
        .await
        .unwrap()
        .expect("Pass 2 must catch newly woken SYS_C scan context");
    assert_eq!(taken_ctx.ship_id, 100_000_003);
    assert!(!h_c2.view().active_probe_scan_contexts.contains_key(&889));

    drop((h_a, h_b2, h_c2));
    assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    assert!(reg.stop_system(SYS_B).await);
    assert!(reg.stop_system(SYS_C).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3q_r4_p1_03_04_stopping_gate_waited_cold_epoch_handoff_and_empty_shutdown_replace() {
    const SYS_B: SolarSystemId = 30_000_144;
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(Arc::clone(&db));

    // Part A (G3Q-R4-P1-03): Stopping system gate is awaited before cold_op runs.
    let h_a = reg
        .wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake Jita");
    let mut m = make_moon_for_lifecycle_test(998_401, JITA_SYSTEM_ID);
    m.arrival_unix_secs = 50;
    assert!(h_a.replace_moon_probes_sync(vec![m]));

    let (stop_gate, _rx_stop) = pause_actor_on_test_gate(&h_a).await;
    drop(h_a);

    let reg_stop = Arc::clone(&reg);
    let stop_task = tokio::spawn(async move { reg_stop.stop_system(JITA_SYSTEM_ID).await });
    for _ in 0..100 {
        if reg.system_lifecycle_state(JITA_SYSTEM_ID) == SystemLifecycleState::Stopping {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let reg_drain = Arc::clone(&reg);
    let drain_task =
        tokio::task::spawn_blocking(move || reg_drain.drain_all_arrived_moon_probes_sync(1_000));
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert!(!drain_task.is_finished(), "drain must wait for pending Stopping gate before cold_op");
    stop_gate.release();
    assert!(stop_task.await.unwrap());
    let drained = drain_task.await.unwrap();
    assert_eq!(drained.iter().map(|p| p.probe_id).collect::<Vec<_>>(), vec![998_401]);

    // Part B (G3Q-R4-P1-04): drain_cold_probes_for_publish uses committed Cold epoch (not bumped in-flight epoch),
    // and empty flush_shutdown_probes removes any pre-existing Cold entry rather than resurrecting via extend.
    reg.replace_all_scanner_probes_sync(HashMap::from([(
        998_402,
        make_probe_for_lifecycle_test(998_402, SYS_B),
    )]));
    let committed_epoch = reg.cold_scanner_probe_epoch.load(std::sync::atomic::Ordering::Acquire);
    assert!(committed_epoch >= 1);
    reg.scanner_probe_replace_epoch
        .store(committed_epoch + 5, std::sync::atomic::Ordering::Release);
    let (_, _, _, _, drained_scanner_epoch, _, _) = reg.drain_cold_probes_for_publish(SYS_B);
    assert_eq!(
        drained_scanner_epoch, committed_epoch,
        "publish must adopt committed Cold epoch rather than in-flight replace_epoch"
    );
    reg.scanner_probe_replace_epoch
        .store(committed_epoch, std::sync::atomic::Ordering::Release);
    reg.replace_all_scanner_probes_sync(HashMap::from([(
        998_402,
        make_probe_for_lifecycle_test(998_402, SYS_B),
    )]));
    let h_b = reg
        .wake_for_session_arrival_async(SYS_B, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake SYS_B");
    reg.cold_scanner_probes
        .write()
        .unwrap()
        .by_system
        .insert(SYS_B, HashMap::from([(998_403, make_probe_for_lifecycle_test(998_403, SYS_B))]));
    assert!(h_b.replace_scanner_probes_sync(HashMap::new()));
    let _ = h_b.step_manual(0.1).await;
    drop(h_b);
    assert!(reg.stop_system(SYS_B).await);
    assert!(
        !reg.cold_scanner_probes.read().unwrap().by_system.contains_key(&SYS_B),
        "empty flush_shutdown_probes at >= replace_epoch must remove Cold entry instead of resurrecting 998_403"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3q_r6_p1_01_awaiting_publish_exit_after_published_live_preserves_cold_probes() {
    let reg = new_test_registry_with_db(Arc::new(eve_db::WorldRepository::new_empty()));
    reg.mutate_scanner_probes_for_system_sync(JITA_SYSTEM_ID, |m| {
        m.insert(998_501, make_probe_for_lifecycle_test(998_501, JITA_SYSTEM_ID));
    });
    reg.cold_moon_probes
        .write()
        .unwrap()
        .by_system
        .insert(JITA_SYSTEM_ID, vec![make_moon_for_lifecycle_test(998_502, JITA_SYSTEM_ID)]);

    reg.publish_closed_handle_with_mode_for_probe_test(JITA_SYSTEM_ID, true)
        .await;

    assert!(
        reg.cold_scanner_probes.read().unwrap().by_system.get(&JITA_SYSTEM_ID).is_some_and(|m| m.contains_key(&998_501)),
        "AwaitingPublish exit after published_live=true must preserve Cold scanner probes"
    );
    assert!(
        reg.cold_moon_probes.read().unwrap().by_system.get(&JITA_SYSTEM_ID).is_some_and(|v| v.iter().any(|p| p.probe_id == 998_502)),
        "AwaitingPublish exit after published_live=true must preserve Cold moon probes"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3q_r7_p1_01_mid_pass_rewake_restop_and_stopping_recovery() {
    const SYS_B: SolarSystemId = 30_000_144;
    let reg = new_test_registry_with_db(Arc::new(eve_db::WorldRepository::new_empty()));
    let h_b = reg.wake_for_session_arrival_async(SYS_B, SessionArrivalWakeReason::Undock).await.unwrap();
    for clear in [false, true] {
        let h_a = reg.wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock).await.unwrap();
        let (g, rx) = pause_actor_on_test_gate(&h_b).await;
        let (r1, r2) = (Arc::clone(&reg), Arc::clone(&reg));
        let t1 = tokio::task::spawn_blocking(move || {
            let mut m = HashMap::from([(998_602, make_probe_for_lifecycle_test(998_602, SYS_B))]);
            if !clear { m.insert(998_601, make_probe_for_lifecycle_test(998_601, JITA_SYSTEM_ID)); }
            r1.replace_all_scanner_probes_sync(m);
        });
        for _ in 0..200 { if h_a.view().active_scanner_probes.contains_key(&998_601) != clear { break; } tokio::time::sleep(std::time::Duration::from_millis(5)).await; }
        drop(h_a); assert!(reg.stop_system(JITA_SYSTEM_ID).await);
        drop(reg.wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock).await.unwrap());
        assert!(reg.stop_system(JITA_SYSTEM_ID).await);
        g.release(); rx.await.unwrap(); t1.await.unwrap();
        assert_eq!(reg.cold_scanner_probes.read().unwrap().by_system.get(&JITA_SYSTEM_ID).is_some_and(|m| m.contains_key(&998_601)), !clear);

        let h_m = reg.wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock).await.unwrap();
        let (gm, rxm) = pause_actor_on_test_gate(&h_b).await;
        let t2 = tokio::task::spawn_blocking(move || {
            let mut v = vec![make_moon_for_lifecycle_test(998_605, SYS_B)];
            if !clear { v.push(make_moon_for_lifecycle_test(998_604, JITA_SYSTEM_ID)); }
            r2.replace_all_moon_probes_sync(v);
        });
        for _ in 0..200 { if h_m.view().active_moon_probes.iter().any(|p| p.probe_id == 998_604) != clear { break; } tokio::time::sleep(std::time::Duration::from_millis(5)).await; }
        drop(h_m); assert!(reg.stop_system(JITA_SYSTEM_ID).await);
        drop(reg.wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock).await.unwrap());
        assert!(reg.stop_system(JITA_SYSTEM_ID).await);
        gm.release(); rxm.await.unwrap(); t2.await.unwrap();
        assert_eq!(reg.cold_moon_probes.read().unwrap().by_system.get(&JITA_SYSTEM_ID).is_some_and(|v| v.iter().any(|p| p.probe_id == 998_604)), !clear);
    }
    reg.replace_all_scanner_probes_sync(HashMap::new());
    let (sg, _srx) = pause_actor_on_test_gate(&h_b).await;
    drop(h_b);
    let r_stop = Arc::clone(&reg);
    let stop_task = tokio::spawn(async move { r_stop.stop_system(SYS_B).await });
    for _ in 0..100 { if reg.system_lifecycle_state(SYS_B) == SystemLifecycleState::Stopping { break; } tokio::time::sleep(std::time::Duration::from_millis(5)).await; }
    let epoch = reg.scanner_probe_replace_epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    make_scanner_probe_replace_recovery(SYS_B, Arc::downgrade(&reg.systems), Arc::clone(&reg.cold_scanner_probes), Arc::clone(&reg.scanner_probe_replace_epoch), Arc::clone(&reg.cold_scanner_probe_epoch), Some(reg.scanner_probe_seq_refs()), 8)(make_scanner_probe_replace_cmd(HashMap::from([(998_610, make_probe_for_lifecycle_test(998_610, SYS_B))]), epoch));
    assert!(!reg.cold_scanner_probes.read().unwrap().by_system.contains_key(&SYS_B));
    sg.release(); assert!(stop_task.await.unwrap());
    for _ in 0..100 { if reg.get_scanner_probe(998_610).is_some() { break; } tokio::time::sleep(std::time::Duration::from_millis(5)).await; }
    assert!(reg.get_scanner_probe(998_610).is_some(), "Stopping gate wait must keep 998_610 after empty shutdown flush");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3q_r9_p1_stopping_view_republish_midpass_epoch_and_recovery_guards() {
    const SYS_B: SolarSystemId = 30_000_144;
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let ctx = crate::router::ServerContext::with_repository(Arc::clone(&db));
    let reg = &ctx.systems;

    // 1. Paused Stopping between apply_shutdown_probe_cmd and flush_shutdown_probes must republish view_tx & DB sync.
    let h = reg.wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock).await.unwrap();
    reg.mutate_scanner_probes_for_system_sync(JITA_SYSTEM_ID, |m| { m.insert(998_701, make_probe_for_lifecycle_test(998_701, JITA_SYSTEM_ID)); });
    reg.push_moon_probe_for_system_sync(make_moon_for_lifecycle_test(998_702, JITA_SYSTEM_ID));
    let wk_gate = TestGate::new();
    let hook = Arc::clone(&wk_gate);
    h.enqueue_post_unlock_action(Box::new(move || hook.enter_and_wait()));
    let w_wait = Arc::clone(&wk_gate);
    tokio::task::spawn_blocking(move || w_wait.wait_until_entered()).await.unwrap();
    let cmd_tx = h.cmd_tx.clone();
    drop(h);
    let r_stop = Arc::clone(reg);
    let stop_task = tokio::spawn(async move { r_stop.stop_system(JITA_SYSTEM_ID).await });
    for _ in 0..100 { if reg.system_lifecycle_state(JITA_SYSTEM_ID) == SystemLifecycleState::Stopping { break; } tokio::time::sleep(std::time::Duration::from_millis(5)).await; }
    let next_sc_ep = || reg.scanner_probe_replace_epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let send_rep = |p, ep| {
        let c = cmd_tx.clone();
        async move {
            let (tx, rx) = tokio::sync::oneshot::channel();
            c.try_send(SystemCommand::ReplaceScannerProbes { probes: p, epoch: ep, recover_on_late_shutdown: false, reply: tx }).unwrap();
            rx.await.unwrap();
        }
    };
    send_rep(HashMap::new(), next_sc_ep()).await;
    assert!(reg.snapshot_all_scanner_probes().is_empty());
    let (s1, q1, snap1) = reg.snapshot_all_scanner_probes_with_seq();
    assert!(q1 && snap1.is_empty());
    crate::services::space_probe_scanning::sync_scanner_probes_to_db(&ctx);
    assert!(ctx.db.with_snapshot(|s| s.sp6_lifecycle.active_scanner_probes.is_empty()));
    send_rep(HashMap::from([(998_703, make_probe_for_lifecycle_test(998_703, JITA_SYSTEM_ID))]), next_sc_ep()).await;
    assert!(reg.get_scanner_probe(998_703).is_some());
    let (s2, q2, snap2) = reg.snapshot_all_scanner_probes_with_seq();
    assert!(q2 && s2 > s1 && snap2.contains_key(&998_703));
    crate::services::space_probe_scanning::sync_scanner_probes_to_db(&ctx);
    assert!(ctx.db.with_snapshot(|s| s.sp6_lifecycle.active_scanner_probes.contains_key(&998_703)));
    let next_mn_ep = || reg.moon_probe_replace_epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let (mtx, mrx) = tokio::sync::oneshot::channel();
    cmd_tx.try_send(SystemCommand::ReplaceMoonProbes { probes: Vec::new(), epoch: next_mn_ep(), recover_on_late_shutdown: false, reply: mtx }).unwrap();
    mrx.await.unwrap();
    assert!(reg.snapshot_all_moon_probes().is_empty());
    let (mtx2, mrx2) = tokio::sync::oneshot::channel();
    cmd_tx.try_send(SystemCommand::ReplaceMoonProbes { probes: vec![make_moon_for_lifecycle_test(998_704, JITA_SYSTEM_ID)], epoch: next_mn_ep(), recover_on_late_shutdown: false, reply: mtx2 }).unwrap();
    mrx2.await.unwrap();
    assert!(reg.snapshot_all_moon_probes().iter().any(|p| p.probe_id == 998_704));
    wk_gate.release(); assert!(stop_task.await.unwrap());
    assert!(reg.get_scanner_probe(998_703).is_some() && reg.snapshot_all_moon_probes().iter().any(|p| p.probe_id == 998_704));

    // 2. Mid-pass gen-1 stop -> gen-2 wake -> live mutation not clobbered by same-epoch re-dispatch.
    let h_a = reg.wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock).await.unwrap();
    let h_b = reg.wake_for_session_arrival_async(SYS_B, SessionArrivalWakeReason::Undock).await.unwrap();
    let (b_gate, brx) = pause_actor_on_test_gate(&h_b).await;
    let reg_rep = Arc::clone(reg);
    let rep_task = tokio::task::spawn_blocking(move || {
        reg_rep.replace_all_scanner_probes_sync(HashMap::from([(998_705, make_probe_for_lifecycle_test(998_705, JITA_SYSTEM_ID)), (998_706, make_probe_for_lifecycle_test(998_706, SYS_B))]));
    });
    for _ in 0..200 { if h_a.view().active_scanner_probes.contains_key(&998_705) { break; } tokio::time::sleep(std::time::Duration::from_millis(5)).await; }
    drop(h_a); assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    let h_a2 = reg.wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock).await.unwrap();
    reg.mutate_scanner_probes_for_system_sync(JITA_SYSTEM_ID, |m| { m.clear(); m.insert(998_707, make_probe_for_lifecycle_test(998_707, JITA_SYSTEM_ID)); });
    b_gate.release(); brx.await.unwrap(); rep_task.await.unwrap();
    assert!(h_a2.view().active_scanner_probes.contains_key(&998_707) && !h_a2.view().active_scanner_probes.contains_key(&998_705));

    // 3. Locked write_non_live_cold_probes preserves unsettled sys_ep, and strict cmd_epoch > sys_ep blocks replay.
    drop(h_a2); assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    let h_l = reg.wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock).await.unwrap();
    let rep_ep = reg.scanner_probe_replace_epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let rank_lock = eve_db::lock_rank::RankedMutex::<(), { eve_db::lock_rank::RANK_WORLD_INNER }>::new(());
    {
        let _held = rank_lock.lock().unwrap();
        let sys_guard = reg.read_systems_slot_map();
        write_non_live_cold_probes(&sys_guard, &reg.cold_scanner_probes, &reg.scanner_probe_replace_epoch, &reg.cold_scanner_probe_epoch, None, rep_ep, &HashMap::from([(JITA_SYSTEM_ID, 1)]), HashMap::new(), HashMap::is_empty);
    }
    let (_, _, _, _, drained_ep, _, _) = reg.drain_cold_probes_for_publish(JITA_SYSTEM_ID);
    assert!(drained_ep < rep_ep, "locked unsettled system must keep prior epoch < rep_ep");
    drop(h_l); assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    reg.mutate_scanner_probes_for_system_sync(JITA_SYSTEM_ID, |m| { m.insert(998_708, make_probe_for_lifecycle_test(998_708, JITA_SYSTEM_ID)); });
    make_scanner_probe_replace_recovery(JITA_SYSTEM_ID, Arc::downgrade(&reg.systems), Arc::clone(&reg.cold_scanner_probes), Arc::clone(&reg.scanner_probe_replace_epoch), Arc::clone(&reg.cold_scanner_probe_epoch), Some(reg.scanner_probe_seq_refs()), 8)(make_scanner_probe_replace_cmd(HashMap::from([(998_709, make_probe_for_lifecycle_test(998_709, JITA_SYSTEM_ID))]), rep_ep));
    assert!(reg.get_scanner_probe(998_709).is_some() && reg.get_scanner_probe(998_708).is_none());
    reg.mutate_scanner_probes_for_system_sync(JITA_SYSTEM_ID, |m| { m.clear(); });
    make_scanner_probe_replace_recovery(JITA_SYSTEM_ID, Arc::downgrade(&reg.systems), Arc::clone(&reg.cold_scanner_probes), Arc::clone(&reg.scanner_probe_replace_epoch), Arc::clone(&reg.cold_scanner_probe_epoch), Some(reg.scanner_probe_seq_refs()), 8)(make_scanner_probe_replace_cmd(HashMap::from([(998_709, make_probe_for_lifecycle_test(998_709, JITA_SYSTEM_ID))]), rep_ep));
    assert!(reg.get_scanner_probe(998_709).is_none(), "strict cmd_epoch > sys_ep must block same-epoch replay");
    // 4. Path B flag parity (unlocked=false, locked=true) + locked gen-1 stop -> gen-2 wake Live recovery.
    let (dtx, mut drx) = mpsc::channel::<SystemCommand>(4);
    let mut d = dummy_system_handle(JITA_SYSTEM_ID); d.cmd_tx = dtx;
    let d1 = d.clone();
    let f1 = tokio::task::spawn_blocking(move || d1.replace_scanner_probes_sync_with_epoch_recover(HashMap::new(), 1, Some(Box::new(|_| {}))));
    if let Some(SystemCommand::ReplaceScannerProbes { recover_on_late_shutdown, reply, .. }) = drx.recv().await { assert!(!recover_on_late_shutdown); let _ = reply.send(()); }
    assert!(f1.await.unwrap());
    let f2 = tokio::task::spawn_blocking(move || { let _held = rank_lock.lock().unwrap(); d.replace_scanner_probes_sync_with_epoch_recover(HashMap::new(), 2, Some(Box::new(|_| {}))) });
    if let Some(SystemCommand::ReplaceScannerProbes { recover_on_late_shutdown, .. }) = drx.recv().await { assert!(recover_on_late_shutdown); }
    assert!(f2.await.unwrap());
    let h_g1 = reg.wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock).await.unwrap();
    let rep_ep2 = next_sc_ep();
    let rank2 = eve_db::lock_rank::RankedMutex::<(), { eve_db::lock_rank::RANK_WORLD_INNER }>::new(());
    { let _held = rank2.lock().unwrap(); let sys_guard = reg.read_systems_slot_map(); write_non_live_cold_probes(&sys_guard, &reg.cold_scanner_probes, &reg.scanner_probe_replace_epoch, &reg.cold_scanner_probe_epoch, None, rep_ep2, &HashMap::from([(JITA_SYSTEM_ID, 1)]), HashMap::new(), HashMap::is_empty); }
    drop(h_g1); assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    let h_g2 = reg.wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock).await.unwrap();
    let reg_rec = Arc::clone(reg);
    let h_g2_sync = h_g2.clone();
    tokio::task::spawn_blocking(move || {
        make_scanner_probe_replace_recovery(JITA_SYSTEM_ID, Arc::downgrade(&reg_rec.systems), Arc::clone(&reg_rec.cold_scanner_probes), Arc::clone(&reg_rec.scanner_probe_replace_epoch), Arc::clone(&reg_rec.cold_scanner_probe_epoch), Some(reg_rec.scanner_probe_seq_refs()), 8)(make_scanner_probe_replace_cmd(HashMap::from([(998_710, make_probe_for_lifecycle_test(998_710, JITA_SYSTEM_ID))]), rep_ep2));
        let _ = h_g2_sync.try_mutate_scanner_probes_fn_sync(|_| {});
    }).await.unwrap();
    assert!(!h_g2.view().active_scanner_probes.is_empty() && h_g2.view().active_scanner_probes.contains_key(&998_710));
    reg.mutate_scanner_probes_for_system_sync(JITA_SYSTEM_ID, |m| { m.clear(); });
    let h_g2c = h_g2.clone();
    tokio::task::spawn_blocking(move || assert!(h_g2c.replace_scanner_probes_sync_with_epoch_recover(HashMap::from([(998_710, make_probe_for_lifecycle_test(998_710, JITA_SYSTEM_ID))]), rep_ep2, None))).await.unwrap();
    assert!(h_g2.view().active_scanner_probes.is_empty());
    reg.scanner_probe_writers_in_flight.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let (fb_seq, fb_q, _) = reg.snapshot_all_scanner_probes_with_seq();
    reg.scanner_probe_writers_in_flight.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    assert_eq!((fb_seq, fb_q), (0, false));
    drop(h_g2); assert!(reg.stop_system(JITA_SYSTEM_ID).await);
    drop(h_b); assert!(reg.stop_system(SYS_B).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dead_live_flush_shutdown_probes_exposes_cold_probes_while_cmd_rx_open() {
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let ctx = crate::router::ServerContext::with_repository(Arc::clone(&db));
    let reg = &ctx.systems;
    let h = reg.wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock).await.unwrap();
    reg.mutate_scanner_probes_for_system_sync(JITA_SYSTEM_ID, |m| {
        m.insert(998_801, make_probe_for_lifecycle_test(998_801, JITA_SYSTEM_ID));
    });
    reg.push_moon_probe_for_system_sync(make_moon_for_lifecycle_test(998_802, JITA_SYSTEM_ID));
    h.sim_elapsed_secs_bits.store(1.0_f64.to_bits(), std::sync::atomic::Ordering::SeqCst);
    let sim_gate = TestGate::new();
    struct GateRelease(Arc<TestGate>);
    impl Drop for GateRelease { fn drop(&mut self) { self.0.release(); } }
    let _sim_rel = GateRelease(Arc::clone(&sim_gate));
    let sim_hook = Arc::clone(&sim_gate);
    let sim_lock = Arc::clone(&reg.persisted_system_sim_times_s);
    let sim_thread = std::thread::spawn(move || { let _w = sim_lock.write().unwrap(); sim_hook.enter_and_wait(); });
    let sim_wait = Arc::clone(&sim_gate);
    tokio::task::spawn_blocking(move || sim_wait.wait_until_entered()).await.unwrap();
    let (g1a, g1b) = (TestGate::new(), TestGate::new());
    let (_g1a_rel, _g1b_rel) = (GateRelease(Arc::clone(&g1a)), GateRelease(Arc::clone(&g1b)));
    let (g1a_h, g1a_w, reg_s) = (Arc::clone(&g1a), Arc::clone(&g1a), Arc::clone(reg));
    reg.set_before_probe_view_borrow_hook_for_test(Some(Arc::new(move |_| g1a_h.enter_and_wait())));
    let r_scan = tokio::task::spawn_blocking(move || reg_s.get_scanner_probe(998_801));
    tokio::task::spawn_blocking(move || g1a_w.wait_until_entered()).await.unwrap();
    let (g1b_h, g1b_w, reg_m) = (Arc::clone(&g1b), Arc::clone(&g1b), Arc::clone(reg));
    reg.set_before_probe_view_borrow_hook_for_test(Some(Arc::new(move |_| g1b_h.enter_and_wait())));
    let r_moon = tokio::task::spawn_blocking(move || reg_m.snapshot_all_moon_probes());
    tokio::task::spawn_blocking(move || g1b_w.wait_until_entered()).await.unwrap();
    let g2_n = TestGate::new();
    let (_g2n_rel, g2n_h, g2n_w) = (GateRelease(Arc::clone(&g2_n)), Arc::clone(&g2_n), Arc::clone(&g2_n));
    reg.set_after_shutdown_view_clear_hook_for_test(Some(Arc::new(move |_| g2n_h.enter_and_wait())));
    let (s_tx, s_rx) = tokio::sync::oneshot::channel();
    h.cmd_tx.send(SystemCommand::ShutdownActor { reply: s_tx }).await.unwrap();
    tokio::task::spawn_blocking(move || g2n_w.wait_until_entered()).await.unwrap();
    assert!(h.view().active_scanner_probes.is_empty() && h.view().active_moon_probes.is_empty() && h.probes_flushed_gate.is_pending() && h.actor_shutting_down.load(std::sync::atomic::Ordering::Acquire));
    drop(_g1a_rel); drop(_g1b_rel);
    assert!(r_scan.await.unwrap().is_some());
    assert!(r_moon.await.unwrap().iter().any(|p| p.probe_id == 998_802));
    drop(_g2n_rel);
    for _ in 0..200 { if !h.probes_flushed_gate.is_pending() { break; } tokio::time::sleep(std::time::Duration::from_millis(5)).await; }
    assert!(!h.probes_flushed_gate.is_pending());
    assert!(reg.read_systems_slot_map().get(&JITA_SYSTEM_ID).is_some_and(|s| matches!(s, super::lifecycle_sm::SystemLifecycleSlot::Live { .. })));
    assert!(!h.cmd_tx.is_closed() && h.actor_shutting_down.load(std::sync::atomic::Ordering::Acquire) && h.view().active_scanner_probes.is_empty());
    assert!(reg.get_scanner_probe(998_801).is_some());
    assert!(reg.snapshot_all_moon_probes().iter().any(|p| p.probe_id == 998_802));
    let (_, q, snap) = reg.snapshot_all_scanner_probes_with_seq();
    assert!(q && snap.contains_key(&998_801));
    assert!(crate::services::space_probe_scanning::sync_scanner_probes_into_sp6_state(&ctx));
    assert!(ctx.db.with_snapshot(|s| s.sp6_lifecycle.active_scanner_probes.contains_key(&998_801)));
    // Phase B write, cross-system, replace (non-empty + wipe), and closed recovery while cmd_rx stays open.
    reg.mutate_scanner_probes_for_system_sync(JITA_SYSTEM_ID, |m| { m.insert(998_803, make_probe_for_lifecycle_test(998_803, JITA_SYSTEM_ID)); });
    reg.push_moon_probe_for_system_sync(make_moon_for_lifecycle_test(998_804, JITA_SYSTEM_ID));
    assert!(reg.get_scanner_probe(998_803).is_some() && reg.snapshot_all_moon_probes().iter().any(|p| p.probe_id == 998_804));
    reg.replace_all_scanner_probes_sync(HashMap::from([(998_805, make_probe_for_lifecycle_test(998_805, JITA_SYSTEM_ID))]));
    let taken = reg.take_all_scanner_probes_sync();
    assert!(taken.iter().any(|p| p.probe_id == 998_805) && reg.snapshot_all_scanner_probes().is_empty());
    reg.mutate_scanner_probes_for_system_sync(JITA_SYSTEM_ID, |m| { m.insert(998_806, make_probe_for_lifecycle_test(998_806, JITA_SYSTEM_ID)); });
    reg.replace_all_scanner_probes_sync(HashMap::new());
    assert!(reg.snapshot_all_scanner_probes().is_empty());
    let rep_b = reg.scanner_probe_replace_epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let reg_b = Arc::clone(reg);
    tokio::task::spawn_blocking(move || make_scanner_probe_replace_recovery(JITA_SYSTEM_ID, Arc::downgrade(&reg_b.systems), Arc::clone(&reg_b.cold_scanner_probes), Arc::clone(&reg_b.scanner_probe_replace_epoch), Arc::clone(&reg_b.cold_scanner_probe_epoch), Some(reg_b.scanner_probe_seq_refs()), 8)(make_scanner_probe_replace_cmd(HashMap::from([(998_807, make_probe_for_lifecycle_test(998_807, JITA_SYSTEM_ID))]), rep_b))).await.unwrap();
    assert!(reg.get_scanner_probe(998_807).is_some());
    drop(_sim_rel); sim_thread.join().unwrap();
    let _ = s_rx.await; drop(h);
    assert!(!reg.stop_system(JITA_SYSTEM_ID).await);
    assert!(reg.get_scanner_probe(998_807).is_some() && reg.snapshot_all_moon_probes().iter().any(|p| p.probe_id == 998_804));

    // Phase A: actor_shutting_down && probes_flushed_gate pending while cmd_rx open.
    let h_a = reg.wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock).await.unwrap();
    reg.mutate_scanner_probes_for_system_sync(JITA_SYSTEM_ID, |m| { m.insert(998_810, make_probe_for_lifecycle_test(998_810, JITA_SYSTEM_ID)); });
    let pa_gate = TestGate::new();
    let _pa_rel = GateRelease(Arc::clone(&pa_gate));
    let pa_hook = Arc::clone(&pa_gate);
    h_a.enqueue_post_unlock_action(Box::new(move || pa_hook.enter_and_wait()));
    let pa_wait = Arc::clone(&pa_gate);
    tokio::task::spawn_blocking(move || pa_wait.wait_until_entered()).await.unwrap();
    let (a_tx, a_rx) = tokio::sync::oneshot::channel();
    h_a.cmd_tx.send(SystemCommand::ShutdownActor { reply: a_tx }).await.unwrap();
    for _ in 0..200 { if h_a.actor_shutting_down.load(std::sync::atomic::Ordering::Acquire) { break; } tokio::time::sleep(std::time::Duration::from_millis(5)).await; }
    assert!(h_a.actor_shutting_down.load(std::sync::atomic::Ordering::Acquire) && h_a.probes_flushed_gate.is_pending());
    let rank_pa = eve_db::lock_rank::RankedMutex::<(), { eve_db::lock_rank::RANK_WORLD_INNER }>::new(());
    {
        let _g = rank_pa.lock().unwrap();
        assert!(reg.try_mutate_scanner_probes_for_system_sync(JITA_SYSTEM_ID, |_| {}).is_err());
        reg.replace_all_scanner_probes_sync(HashMap::from([(998_812, make_probe_for_lifecycle_test(998_812, JITA_SYSTEM_ID))]));
    }
    assert!(reg.get_scanner_probe(998_812).is_some() && reg.get_scanner_probe(998_810).is_none());
    let rep_a = reg.scanner_probe_replace_epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let reg_a = Arc::clone(reg);
    let rec_thread = std::thread::spawn(move || make_scanner_probe_replace_recovery(JITA_SYSTEM_ID, Arc::downgrade(&reg_a.systems), Arc::clone(&reg_a.cold_scanner_probes), Arc::clone(&reg_a.scanner_probe_replace_epoch), Arc::clone(&reg_a.cold_scanner_probe_epoch), Some(reg_a.scanner_probe_seq_refs()), 8)(make_scanner_probe_replace_cmd(HashMap::from([(998_813, make_probe_for_lifecycle_test(998_813, JITA_SYSTEM_ID))]), rep_a)));
    let reg_m = Arc::clone(reg);
    let mut_thread = std::thread::spawn(move || reg_m.mutate_scanner_probes_for_system_sync(JITA_SYSTEM_ID, |m| { m.insert(998_814, make_probe_for_lifecycle_test(998_814, JITA_SYSTEM_ID)); }));
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert!(reg.get_scanner_probe(998_813).is_none() && reg.get_scanner_probe(998_814).is_none());
    drop(_pa_rel);
    tokio::task::spawn_blocking(move || { rec_thread.join().unwrap(); mut_thread.join().unwrap(); }).await.unwrap();
    let _ = a_rx.await; drop(h_a);
    assert!(!reg.stop_system(JITA_SYSTEM_ID).await);
    assert!(reg.get_scanner_probe(998_810).is_none() && (reg.get_scanner_probe(998_813).is_some() || reg.get_scanner_probe(998_814).is_some()));

    // Unwind (Drop for ActorOwnedState) path: pause right after view clear and before probes_flushed_gate resolves.
    let (u_tx, u_rx) = tokio::sync::oneshot::channel();
    let reg_u = Arc::clone(reg);
    std::thread::spawn(move || { let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap(); let h = rt.block_on(reg_u.wake_for_session_arrival_async(JITA_SYSTEM_ID, SessionArrivalWakeReason::Undock)).unwrap(); let _ = u_tx.send((rt, h)); });
    let (rt_u, h_u) = u_rx.await.unwrap();
    reg.mutate_scanner_probes_for_system_sync(JITA_SYSTEM_ID, |m| { m.insert(998_820, make_probe_for_lifecycle_test(998_820, JITA_SYSTEM_ID)); });
    reg.push_moon_probe_for_system_sync(make_moon_for_lifecycle_test(998_821, JITA_SYSTEM_ID));
    assert!(!h_u.actor_shutting_down.load(std::sync::atomic::Ordering::Acquire) && h_u.probes_flushed_gate.is_pending());
    let g2 = TestGate::new();
    let (_g2_rel, g2_h, g2_w) = (GateRelease(Arc::clone(&g2)), Arc::clone(&g2), Arc::clone(&g2));
    reg.set_after_shutdown_view_clear_hook_for_test(Some(Arc::new(move |_| g2_h.enter_and_wait())));
    let drop_u = tokio::task::spawn_blocking(move || std::thread::spawn(move || drop(rt_u)).join().unwrap());
    tokio::task::spawn_blocking(move || g2_w.wait_until_entered()).await.unwrap();
    assert!(h_u.view().active_scanner_probes.is_empty() && h_u.view().active_moon_probes.is_empty());
    assert!(h_u.probes_flushed_gate.is_pending() && !h_u.cmd_tx.is_closed() && h_u.actor_shutting_down.load(std::sync::atomic::Ordering::Acquire));
    assert!(reg.get_scanner_probe(998_820).is_some() && reg.snapshot_all_moon_probes().iter().any(|p| p.probe_id == 998_821));
    drop(_g2_rel);
    drop_u.await.unwrap();
    assert!(!h_u.probes_flushed_gate.is_pending() && reg.get_scanner_probe(998_820).is_some() && reg.snapshot_all_moon_probes().iter().any(|p| p.probe_id == 998_821));
    drop(h_u);
    let _ = reg.stop_system(JITA_SYSTEM_ID).await;
    assert!(reg.get_scanner_probe(998_820).is_some() && reg.snapshot_all_moon_probes().iter().any(|p| p.probe_id == 998_821));
}

fn make_g3r_npc_entity(
    ball_id: i64,
    type_id: u32,
    faction_id: u32,
    spawn_group_id: u32,
    spawn_pos: DVec3,
) -> crate::system_actor::npc_tactical_state_types::NpcCombatEntity {
    crate::system_actor::npc_tactical_state_types::NpcCombatEntity {
        ball_id,
        type_id,
        faction_id,
        state: crate::system_actor::npc_tactical_state_types::NpcAiState::Idle,
        spawn_group_id,
        spawn_pos,
        target_id: None,
        bounty_isk: 25_000.0,
        optimal_range: 5_000.0,
        orbit_range: 2_500.0,
        base_dps: 50.0,
        damage_vector: eve_destiny::DamageVector::new(12.5, 12.5, 12.5, 12.5),
        last_attack_tick: 0,
        has_shield_rep: false,
        has_armor_rep: false,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3r_eviction_keeps_cooldowns_across_stop_and_rewake() {
    let mut sde = eve_sde::SdeRegistry::with_canonical_seed();
    let sys_id = JITA_SYSTEM_ID;
    if !sde.celestials_in_system(sys_id).iter().any(|c| c.group_id == 9) {
        Arc::make_mut(&mut sde.celestials_by_system)
            .entry(sys_id)
            .or_default()
            .push(eve_sde::CelestialInfo {
                celestial_id: 40_000_991,
                solar_system_id: sys_id,
                type_id: 15,
                group_id: 9,
                name: "Jita Test Asteroid Belt 1".to_string(),
                radius: 1_000.0,
                position: DVec3::new(120_000.0, 0.0, 0.0),
                orbit_id: None,
                orbit_index: None,
                celestial_index: Some(1),
            });
    }
    if sde.npc_spawn_groups.is_empty() {
        sde.npc_spawn_groups.insert(
            991_001,
            eve_sde::NpcSpawnGroupInfo {
                spawn_group_id: 991_001,
                faction_id: 500_010,
                ship_class: 1,
                group_id: 550,
                group_name: "Asteroid Guristas Frigate".to_string(),
                npc_type_ids: vec![597],
            },
        );
    }
    let db = Arc::new(eve_db::WorldRepository::with_demo_seed());
    let ctx = crate::router::ServerContext::with_sde_and_repository(Arc::new(sde), db);

    let t0 = 1_750_000_000_u64;
    let h1 = ctx
        .systems
        .wake_for_session_arrival_async(sys_id, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake gen 1");
    let (planned0, _) = h1
        .npc_spawns_plan_belt_rats(t0, false, false, None, false, false, false)
        .await
        .expect("initial belt rat plan");
    let (sg_id, sg_info, belt_pos) = planned0.first().cloned().expect("Belt 0 group planned");
    let npc_tid = sg_info.npc_type_ids.first().copied().unwrap_or(597);
    let npc_id = 88_900_101_i64;
    assert!(
        h1.npc_spawns_commit_entities(vec![(
            npc_id,
            make_g3r_npc_entity(npc_id, npc_tid, sg_info.faction_id, sg_id, belt_pos),
        )])
        .await
    );
    assert!(h1.view().npc_spawn_entity_ids.contains(&npc_id));

    let killed = h1.npc_spawns_remove_and_cooldown(npc_id, t0).await;
    assert!(killed.is_some(), "tracked belt rat kill must remove entity and record cooldown");
    assert!(!h1.view().npc_spawn_entity_ids.contains(&npc_id));

    // Evict system: cooldown state must be parked in SystemRegistry without dropping cooldowns.
    drop(h1);
    assert!(ctx.systems.stop_system(sys_id).await);
    assert_eq!(ctx.systems.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);

    // Re-wake before 1200s expires: killed Belt 0 group must stay on cooldown.
    let h2 = ctx
        .systems
        .wake_for_session_arrival_async(sys_id, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake gen 2 before cooldown expires");
    let (planned_early, _) = h2
        .npc_spawns_plan_belt_rats(t0 + 300, false, false, None, false, false, false)
        .await
        .expect("belt plan before 1200s");
    assert!(
        !planned_early
            .iter()
            .any(|(gid, _, pos)| *gid == sg_id && pos.distance(belt_pos) < 1.0),
        "eviction and re-wake before 1200s must keep Belt 0 group {sg_id} on cooldown"
    );

    // Evict again and re-wake once 1200s have elapsed: Belt 0 group must respawn cleanly.
    drop(h2);
    assert!(ctx.systems.stop_system(sys_id).await);
    let h3 = ctx
        .systems
        .wake_for_session_arrival_async(sys_id, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake gen 3 after cooldown expires");
    let (planned_ready, _) = h3
        .npc_spawns_plan_belt_rats(t0 + 1_200, false, false, None, false, false, false)
        .await
        .expect("belt plan after 1200s");
    assert!(
        planned_ready
            .iter()
            .any(|(gid, _, pos)| *gid == sg_id && pos.distance(belt_pos) < 1.0),
        "Belt 0 group {sg_id} must respawn once 1200s have elapsed after eviction"
    );
    drop(h3);
    assert!(ctx.systems.stop_system(sys_id).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3r_stopped_and_dead_actor_ops_return_none_or_false_promptly() {
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(db);
    let sys_id = JITA_SYSTEM_ID;
    let h = reg
        .wake_for_session_arrival_async(sys_id, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake system");
    let stale_handle = h.clone();
    drop(h);
    assert!(reg.stop_system(sys_id).await);
    assert_eq!(reg.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);

    for (label, dead_h) in [("stopped", stale_handle), ("dummy_dead", dummy_system_handle(0))] {
        assert!(
            dead_h
                .npc_spawns_plan_belt_rats(1_750_000_000, false, false, None, false, false, false)
                .await
                .is_none(),
            "{label}: npc_spawns_plan_belt_rats must return None"
        );
        assert!(
            !dead_h
                .npc_spawns_commit_entities(vec![(
                    991_101,
                    make_g3r_npc_entity(991_101, 597, 500_010, 1, DVec3::ZERO),
                )])
                .await,
            "{label}: npc_spawns_commit_entities must return false"
        );
        assert!(
            dead_h
                .npc_spawns_plan_ai_step_sync(HashSet::new(), HashMap::new(), Vec::new(), 1, 1.0)
                .is_none(),
            "{label}: npc_spawns_plan_ai_step_sync must return None"
        );
        assert!(
            dead_h
                .npc_spawns_apply_ai_cleanup_sync(Vec::new(), Vec::new(), 1_750_000_000)
                .is_none(),
            "{label}: npc_spawns_apply_ai_cleanup_sync must return None"
        );
        assert!(
            dead_h
                .npc_spawns_remove_and_cooldown(991_101, 1_750_000_000)
                .await
                .is_none(),
            "{label}: npc_spawns_remove_and_cooldown must return None"
        );
        assert!(
            dead_h
                .npc_spawns_remove_and_cooldown_sync(991_101, 1_750_000_000)
                .is_none(),
            "{label}: npc_spawns_remove_and_cooldown_sync must return None"
        );
        assert!(
            dead_h
                .npc_spawns_remove_with_group_respawn(991_101, 1_750_001_200)
                .await
                .is_none(),
            "{label}: npc_spawns_remove_with_group_respawn must return None"
        );
        assert!(
            !dead_h.npc_spawns_remove_entities(vec![991_101]).await,
            "{label}: npc_spawns_remove_entities must return false"
        );
    }
    assert_eq!(reg.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3r_stop_racing_npc_spawns_ops_deterministic() {
    struct GateRelease(Arc<TestGate>);
    impl Drop for GateRelease {
        fn drop(&mut self) {
            self.0.release();
        }
    }

    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let ctx = crate::router::ServerContext::with_repository(db);
    let reg = &ctx.systems;
    let sys_id = JITA_SYSTEM_ID;
    let npc_accepted = 991_201_i64;
    let npc_late_handle = 991_202_i64;
    let npc_late_raw = 991_203_i64;

    // Part A: Op queued into actor FIFO before ShutdownActor executes and is reflected in parked_npc_spawns.
    let h1 = reg
        .wake_for_session_arrival_async(sys_id, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake part A");
    let loop_gate = TestGate::new();
    let loop_rel = GateRelease(Arc::clone(&loop_gate));
    let loop_hook = Arc::clone(&loop_gate);
    let loop_wait = Arc::clone(&loop_gate);
    let h1_block = h1.clone();
    let block_fut = tokio::spawn(async move {
        h1_block
            .test_with_actor_state_mut_async(move |_| loop_hook.enter_and_wait())
            .await;
    });
    tokio::task::spawn_blocking(move || loop_wait.wait_until_entered())
        .await
        .unwrap();

    let (commit_tx, commit_rx) = tokio::sync::oneshot::channel();
    h1.cmd_tx
        .send(SystemCommand::NpcSpawnsCommitEntities {
            entities: vec![(
                npc_accepted,
                make_g3r_npc_entity(npc_accepted, 597, 500_010, 7, DVec3::ZERO),
            )],
            reply: commit_tx,
        })
        .await
        .unwrap();
    let (s1_tx, s1_rx) = tokio::sync::oneshot::channel();
    h1.cmd_tx
        .send(SystemCommand::ShutdownActor { reply: s1_tx })
        .await
        .unwrap();
    drop(loop_rel);
    block_fut.await.unwrap();
    assert!(
        commit_rx.await.is_ok(),
        "pre-ShutdownActor CommitEntities must execute before loop exit"
    );
    let _ = s1_rx.await;
    drop(h1);
    let _ = reg.stop_system(sys_id).await;
    assert_eq!(reg.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);
    assert!(reg.npc_spawn_entity_tracked(sys_id, npc_accepted));
    assert_eq!(
        crate::combat::npc_ai::npc_test_helpers::with_npc_spawn_manager(&ctx, sys_id, |m| {
            m.entities.contains_key(&npc_accepted)
        }),
        Some(true)
    );

    // Part B: Ops arriving after actor loop exits reject promptly and never touch already-dropped state.
    let h2 = reg
        .wake_for_session_arrival_async(sys_id, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake part B");
    assert!(h2.view().npc_spawn_entity_ids.contains(&npc_accepted));
    let flush_gate = TestGate::new();
    let flush_rel = GateRelease(Arc::clone(&flush_gate));
    let (flush_h, flush_w) = (Arc::clone(&flush_gate), Arc::clone(&flush_gate));
    reg.set_after_shutdown_view_clear_hook_for_test(Some(Arc::new(move |_| {
        flush_h.enter_and_wait()
    })));
    let (s2_tx, s2_rx) = tokio::sync::oneshot::channel();
    h2.cmd_tx
        .send(SystemCommand::ShutdownActor { reply: s2_tx })
        .await
        .unwrap();
    tokio::task::spawn_blocking(move || flush_w.wait_until_entered())
        .await
        .unwrap();
    assert!(h2
        .actor_shutting_down
        .load(std::sync::atomic::Ordering::Acquire));
    assert!(
        !h2.npc_spawns_commit_entities(vec![(
            npc_late_handle,
            make_g3r_npc_entity(npc_late_handle, 597, 500_010, 7, DVec3::ZERO),
        )])
        .await,
        "handle commit after loop exit must return false promptly"
    );
    assert!(
        h2.npc_spawns_remove_and_cooldown(npc_accepted, 1_750_000_000)
            .await
            .is_none(),
        "handle remove after loop exit must return None promptly"
    );
    let (late_tx, late_rx) = tokio::sync::oneshot::channel();
    h2.cmd_tx
        .send(SystemCommand::NpcSpawnsCommitEntities {
            entities: vec![(
                npc_late_raw,
                make_g3r_npc_entity(npc_late_raw, 597, 500_010, 7, DVec3::ZERO),
            )],
            reply: late_tx,
        })
        .await
        .unwrap();
    drop(flush_rel);
    let _ = s2_rx.await;
    assert!(
        late_rx.await.is_err(),
        "post-loop command queued before cmd_rx close must be rejected without running"
    );
    drop(h2);
    let _ = reg.stop_system(sys_id).await;
    assert_eq!(
        crate::combat::npc_ai::npc_test_helpers::with_npc_spawn_manager(&ctx, sys_id, |m| (
            m.entities.contains_key(&npc_accepted),
            !m.entities.contains_key(&npc_late_handle),
            !m.entities.contains_key(&npc_late_raw),
        )),
        Some((true, true, true))
    );

    // Part C: Unwind (Drop for ActorOwnedState) still parks accepted entity before clearing view.
    let (u_tx, u_rx) = tokio::sync::oneshot::channel();
    let reg_u = Arc::clone(reg);
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let h = rt
            .block_on(reg_u.wake_for_session_arrival_async(sys_id, SessionArrivalWakeReason::Undock))
            .unwrap();
        let _ = u_tx.send((rt, h));
    });
    let (rt_u, h_u) = u_rx.await.unwrap();
    assert!(h_u.view().npc_spawn_entity_ids.contains(&npc_accepted));
    let unwind_gate = TestGate::new();
    let unwind_rel = GateRelease(Arc::clone(&unwind_gate));
    let (unwind_h, unwind_w) = (Arc::clone(&unwind_gate), Arc::clone(&unwind_gate));
    reg.set_after_shutdown_view_clear_hook_for_test(Some(Arc::new(move |_| {
        unwind_h.enter_and_wait()
    })));
    let drop_u = tokio::task::spawn_blocking(move || {
        std::thread::spawn(move || drop(rt_u)).join().unwrap()
    });
    tokio::task::spawn_blocking(move || unwind_w.wait_until_entered())
        .await
        .unwrap();
    assert!(h_u.view().npc_spawn_entity_ids.is_empty());
    assert!(reg.npc_spawn_entity_tracked(sys_id, npc_accepted));
    drop(unwind_rel);
    drop_u.await.unwrap();
    assert!(!h_u.probes_flushed_gate.is_pending());
    drop(h_u);
    let _ = reg.stop_system(sys_id).await;
    assert!(reg.npc_spawn_entity_tracked(sys_id, npc_accepted));
}

#[test]
fn g3r_no_cold_wake_for_npc_paths() {
    let ctx = crate::router::ServerContext::with_repository(Arc::new(
        eve_db::WorldRepository::new_empty(),
    ));
    let cold_sys = 30_002_187_u32;
    let npc_ball_id = 991_301_i64;

    let before_summary = crate::ops_telemetry::compute_startup_presence_summary(&ctx, 1);

    let mut mgr = crate::system_actor::npc_tactical_state_types::NpcSpawnManager::new();
    mgr.entities.insert(
        npc_ball_id,
        make_g3r_npc_entity(npc_ball_id, 597, 500_010, 12, DVec3::ZERO),
    );
    crate::combat::npc_ai::npc_test_helpers::insert_npc_spawn_manager(&ctx, cold_sys, mgr);
    assert_eq!(ctx.systems.system_lifecycle_state(cold_sys), SystemLifecycleState::Cold);
    assert!(!ctx.systems.is_system_loaded(cold_sys));

    // 1. Synchronous AI step on Cold system.
    crate::combat::npc_ai::step_system_npc_spawns_ai_sync(&ctx, cold_sys, 10, 1.0);
    // 2. Tracked NPC destruction hook on Cold system.
    assert!(crate::combat::npc_ai::handle_tracked_npc_destroyed_sync(
        &ctx,
        cold_sys,
        npc_ball_id,
        90_000_001,
        1_750_000_000,
        crate::combat::npc_ai::NpcDestroyedOptions::default(),
    )
    .is_none());
    // 3. Telemetry summary includes parked entity without waking Cold system.
    let after_summary = crate::ops_telemetry::compute_startup_presence_summary(&ctx, 2);
    assert_eq!(
        after_summary.npc_entities_live,
        before_summary.npc_entities_live + 1
    );
    // 4. Entosis military-index kill check sees parked entity without waking Cold system.
    crate::services::sov_gameplay::sov_gameplay_entosis::record_rat_kill_military_index(
        &ctx,
        cold_sys,
        npc_ball_id,
        0,
        false,
    );
    assert!(ctx.db.with_snapshot(|snap| {
        snap.system_kill_events
            .iter()
            .any(|e| e.solar_system_id == cold_sys && e.npc_kills == 1)
    }));

    // Verify zero live slot created and parked entity intact.
    assert_eq!(ctx.systems.system_lifecycle_state(cold_sys), SystemLifecycleState::Cold);
    assert!(!ctx.systems.is_system_loaded(cold_sys));
    assert!(ctx.systems.read_systems_slot_map().get(&cold_sys).is_none());
    assert!(ctx.systems.npc_spawn_entity_tracked(cold_sys, npc_ball_id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3r_read_your_writes_npc_spawn_entity_ids_view() {
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let reg = new_test_registry_with_db(db);
    let sys_id = JITA_SYSTEM_ID;
    let h = reg
        .wake_for_session_arrival_async(sys_id, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake system");
    assert!(h.view().npc_spawn_entity_ids.is_empty());

    let (e1, e2, e3, e4) = (991_401_i64, 991_402_i64, 991_403_i64, 991_404_i64);
    assert!(
        h.npc_spawns_commit_entities(vec![
            (e1, make_g3r_npc_entity(e1, 597, 500_010, 1, DVec3::ZERO)),
            (e2, make_g3r_npc_entity(e2, 597, 500_010, 2, DVec3::ZERO)),
            (e3, make_g3r_npc_entity(e3, 597, 500_010, 3, DVec3::ZERO)),
            (e4, make_g3r_npc_entity(e4, 597, 500_010, 4, DVec3::ZERO)),
        ])
        .await
    );
    let v_after_commit = h.view().npc_spawn_entity_ids.clone();
    assert_eq!(v_after_commit.len(), 4);
    for id in [e1, e2, e3, e4] {
        assert!(v_after_commit.contains(&id), "view must reflect committed entity {id} immediately");
    }

    assert!(h.npc_spawns_remove_and_cooldown(e1, 1_750_000_000).await.is_some());
    assert!(!h.view().npc_spawn_entity_ids.contains(&e1));
    assert!(h.view().npc_spawn_entity_ids.contains(&e2));

    assert!(h.npc_spawns_remove_with_group_respawn(e2, 1_750_001_200).await.is_some());
    assert!(!h.view().npc_spawn_entity_ids.contains(&e2));

    assert!(h.npc_spawns_remove_entities(vec![e3]).await);
    assert!(!h.view().npc_spawn_entity_ids.contains(&e3));

    assert!(h
        .npc_spawns_apply_ai_cleanup_sync(vec![e4], Vec::new(), 1_750_000_000)
        .is_some());
    assert!(h.view().npc_spawn_entity_ids.is_empty());

    drop(h);
    assert!(reg.stop_system(sys_id).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3r_test_helpers_live_and_parked_parity_and_caller_thread() {
    use crate::combat::npc_ai::npc_test_helpers::{
        insert_npc_spawn_manager, with_mut_npc_spawn_manager, with_npc_spawn_manager,
        with_or_insert_npc_spawn_manager,
    };

    let ctx = crate::router::ServerContext::with_repository(Arc::new(
        eve_db::WorldRepository::with_demo_seed(),
    ));
    let cold_sys = 30_002_187_u32;
    let live_sys = JITA_SYSTEM_ID;
    let empty_sys = 30_002_659_u32;
    let caller_tid = std::thread::current().id();

    let h_live = ctx
        .systems
        .wake_for_session_arrival_async(live_sys, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake live_sys");

    for (is_live, sys_id, base_id) in [(false, cold_sys, 991_500_i64), (true, live_sys, 991_600_i64)] {
        assert!(with_npc_spawn_manager(&ctx, sys_id, |_| ()).is_none());
        assert!(with_mut_npc_spawn_manager(&ctx, sys_id, |_| ()).is_none());

        let (e1, e2, e3) = (base_id + 1, base_id + 2, base_id + 3);
        let init_ret = with_or_insert_npc_spawn_manager(&ctx, sys_id, |mgr| {
            assert_eq!(std::thread::current().id(), caller_tid, "R5: closure must run on caller thread");
            // Prove closures borrowing `&ctx` can access `ctx.db` cleanly while holding no actor/registry locks.
            let char_count = ctx.db.with_snapshot(|s| s.characters.len());
            mgr.entities
                .insert(e1, make_g3r_npc_entity(e1, 597, 500_010, 10, DVec3::ZERO));
            mgr.respawn_timers.insert((sys_id, 10), 12_345 + char_count as u64);
            char_count
        });
        assert!(init_ret > 0);
        if is_live {
            assert!(h_live.view().npc_spawn_entity_ids.contains(&e1));
        }

        let snap = with_npc_spawn_manager(&ctx, sys_id, |mgr| {
            assert_eq!(std::thread::current().id(), caller_tid);
            (mgr.entities.len(), mgr.respawn_timers.get(&(sys_id, 10)).copied())
        });
        assert_eq!(snap, Some((1, Some(12_345 + init_ret as u64))));

        let mut_ret = with_mut_npc_spawn_manager(&ctx, sys_id, |mgr| {
            assert_eq!(std::thread::current().id(), caller_tid);
            mgr.entities
                .insert(e2, make_g3r_npc_entity(e2, 597, 500_010, 11, DVec3::ZERO));
            mgr.entities.len()
        });
        assert_eq!(mut_ret, Some(2));
        if is_live {
            assert!(h_live.view().npc_spawn_entity_ids.contains(&e2));
        }

        let mut replacement = crate::system_actor::npc_tactical_state_types::NpcSpawnManager::new();
        replacement
            .entities
            .insert(e3, make_g3r_npc_entity(e3, 597, 500_010, 12, DVec3::ZERO));
        insert_npc_spawn_manager(&ctx, sys_id, replacement);
        let after_insert = with_npc_spawn_manager(&ctx, sys_id, |mgr| {
            assert_eq!(std::thread::current().id(), caller_tid);
            (mgr.entities.contains_key(&e3), !mgr.entities.contains_key(&e1))
        });
        assert_eq!(after_insert, Some((true, true)));
        if is_live {
            assert!(h_live.view().npc_spawn_entity_ids.contains(&e3));
            assert!(!h_live.view().npc_spawn_entity_ids.contains(&e1));
        } else {
            assert_eq!(ctx.systems.system_lifecycle_state(cold_sys), SystemLifecycleState::Cold);
        }
    }

    // Empty NpcSpawnManager must NOT be parked on eviction (R2).
    let h_empty = ctx
        .systems
        .wake_for_session_arrival_async(empty_sys, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake empty_sys");
    insert_npc_spawn_manager(&ctx, empty_sys, crate::system_actor::npc_tactical_state_types::NpcSpawnManager::new());
    assert!(with_npc_spawn_manager(&ctx, empty_sys, |m| m.is_empty()) == Some(true));
    drop(h_empty);
    assert!(ctx.systems.stop_system(empty_sys).await);
    assert!(
        !ctx.systems
            .parked_npc_spawns
            .read()
            .unwrap()
            .contains_key(&empty_sys),
        "R2: eviction must skip parking when all 5 NpcSpawnManager maps are empty"
    );

    drop(h_live);
    assert!(ctx.systems.stop_system(live_sys).await);
    assert!(ctx.systems.npc_spawn_entity_tracked(live_sys, 991_603));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3r_ai_cleanup_closed_actor_still_finalizes_destroyed_balls() {
    let ctx = crate::router::ServerContext::with_repository(Arc::new(
        eve_db::WorldRepository::with_demo_seed_in_memory(),
    ));
    let sys_id = JITA_SYSTEM_ID;
    let victim = 90_000_001_i64;
    let ship_id = 991_701_i64;
    let npc_attacker = 1_895_000_701_i64;
    let pos = DVec3::new(1_200.0, -300.0, 450.0);

    let kms_before = ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            eve_db::InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: victim,
                location_id: i64::from(sys_id),
                flag: eve_db::InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                dynamic_attributes: HashMap::new(),
                source_mutaplasmid_id: None,
                insured_payout_isk: 400_000.0,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
            },
        );
        snap.item_positions.insert(ship_id, [pos.x, pos.y, pos.z]);
        if let Some(ch) = snap.characters.get_mut(&victim) {
            ch.active_ship_id = ship_id;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
        }
        snap.killmails.len()
    });

    let ship_ball = eve_destiny::Ball {
        id: ship_id,
        type_id: 587,
        position: pos,
        velocity: DVec3::ZERO,
        max_velocity: 350.0,
        inertia: 2.0,
        mass: 1_100_000.0,
        radius: 40.0,
        speed_fraction: 1.0,
        mode: eve_destiny::MovementMode::Stop,
    };

    let h = ctx
        .systems
        .wake_for_session_arrival_async(sys_id, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake sys_id");
    h.try_spawn_ball_with_combat(
        ship_ball.clone(),
        ctx.build_ship_combat_state(victim, ship_id, 587),
    );
    let removed_ball = h
        .remove_ball_sync(ship_id)
        .expect("remove_ball_sync")
        .expect("spawned ship ball must be removed from ballpark");
    assert_eq!(removed_ball.id, ship_id);

    let closed_handle = h.clone();
    drop(h);
    assert!(ctx.systems.stop_system(sys_id).await);
    assert_eq!(ctx.systems.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);

    // P2 #1: non-waking registry read helpers must not panic when a RANK_LEAF lock is already held.
    {
        let _leaf_guard = ctx
            .systems
            .cold_scanner_probes
            .read()
            .unwrap_or_else(|e| e.into_inner());
        assert!(!ctx.systems.npc_spawn_entity_tracked(sys_id, 991_799));
        let _ = ctx.systems.all_npc_spawn_entity_ids();
    }

    // BF-01: even when the actor closes after apply_ai_step_world_effects, complete_ai_step_cleanup_sync
    // falls back and delivers already-removed balls to death_pipeline::on_ball_destroyed_sync.
    crate::combat::npc_ai::complete_ai_step_cleanup_sync(
        &ctx,
        sys_id,
        &closed_handle,
        Vec::new(),
        vec![(npc_attacker, ship_id, removed_ball)],
        ctx.now_unix(),
    );

    assert_eq!(ctx.systems.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);
    assert!(!ctx.systems.is_system_loaded(sys_id));
    ctx.db.with_snapshot(|snap| {
        assert!(
            !snap.items.contains_key(&ship_id),
            "destroyed ship must be removed from DB on closed-actor fallback"
        );
        assert_eq!(snap.killmails.len(), kms_before + 1);
        assert!(snap
            .killmails
            .values()
            .any(|km| km.victim_character_id == victim));
        let capsule_id = snap.characters[&victim].active_ship_id;
        assert_ne!(capsule_id, ship_id, "victim must be ejected into capsule");
        assert_eq!(snap.items.get(&capsule_id).map(|c| c.type_id), Some(670));
        assert!(
            snap.item_positions
                .iter()
                .any(|(&id, &p)| id != ship_id && p == [pos.x, pos.y, pos.z]),
            "wreck must be created at ship destruction position"
        );
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3r_ai_cleanup_live_partitions_tracked_npcs_and_preserves_order() {
    let ctx = crate::router::ServerContext::with_repository(Arc::new(
        eve_db::WorldRepository::with_demo_seed_in_memory(),
    ));
    let sys_id = JITA_SYSTEM_ID;
    let victim = 90_000_001_i64;
    let owner_two = 90_000_002_i64;
    let npc_stale = 991_801_i64;
    let npc_killed_1 = 991_802_i64;
    let npc_killed_2 = 991_803_i64;
    let ship_1 = 991_804_i64;
    let ship_2 = 991_805_i64;
    let pos_1 = DVec3::new(2_100.0, 100.0, -400.0);
    let pos_2 = DVec3::new(3_400.0, -250.0, 600.0);

    let make_ball = |id: i64, type_id: u32, pos: DVec3| eve_destiny::Ball {
        id,
        type_id,
        position: pos,
        velocity: DVec3::ZERO,
        max_velocity: 350.0,
        inertia: 2.0,
        mass: 1_100_000.0,
        radius: 40.0,
        speed_fraction: 1.0,
        mode: eve_destiny::MovementMode::Stop,
    };

    // Duplicate target_id edge case in partition_ai_cleanup_actions / apply_ai_step_cleanup_ids_with_sde:
    // first index removes tracked NPC; duplicate second index stays in remaining_destructions.
    let mut dup_mgr = crate::system_actor::npc_tactical_state_types::NpcSpawnManager::new();
    dup_mgr.entities.insert(
        npc_killed_1,
        make_g3r_npc_entity(npc_killed_1, 597, 500_010, 10, pos_1),
    );
    let dup_res = dup_mgr.apply_ai_step_cleanup_ids_with_sde(
        &ctx.sde,
        sys_id,
        Vec::new(),
        vec![npc_killed_1, npc_killed_1],
        ctx.now_unix(),
    );
    let dup_actions = crate::combat::npc_ai::partition_ai_cleanup_actions(
        dup_res,
        vec![
            (npc_stale, npc_killed_1, make_ball(npc_killed_1, 597, pos_1)),
            (owner_two, npc_killed_1, make_ball(npc_killed_1, 597, pos_2)),
        ],
    );
    assert_eq!(dup_actions.destroyed_tracked_npcs.len(), 1);
    assert_eq!(dup_actions.destroyed_tracked_npcs[0].0, npc_stale);
    assert_eq!(dup_actions.remaining_destructions.len(), 1);
    assert_eq!(dup_actions.remaining_destructions[0].0, owner_two);

    let kms_before = ctx.db.with_mut_snapshot(|snap| {
        for (sid, owner, pos) in [(ship_1, victim, pos_1), (ship_2, owner_two, pos_2)] {
            snap.items.insert(
                sid,
                eve_db::InventoryItemRecord {
                    item_id: sid,
                    type_id: 587,
                    owner_id: owner,
                    location_id: i64::from(sys_id),
                    flag: eve_db::InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    dynamic_attributes: HashMap::new(),
                    source_mutaplasmid_id: None,
                    insured_payout_isk: 300_000.0,
                    is_blueprint_copy: false,
                    blueprint_runs_remaining: None,
                },
            );
            snap.item_positions.insert(sid, [pos.x, pos.y, pos.z]);
        }
        if let Some(ch) = snap.characters.get_mut(&victim) {
            ch.active_ship_id = ship_1;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
        }
        snap.killmails.len()
    });

    let h = ctx
        .systems
        .wake_for_session_arrival_async(sys_id, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake sys_id");
    let mut live_mgr = crate::system_actor::npc_tactical_state_types::NpcSpawnManager::new();
    for (nid, pos) in [
        (npc_stale, pos_1),
        (npc_killed_1, pos_1),
        (npc_killed_2, pos_2),
    ] {
        live_mgr
            .entities
            .insert(nid, make_g3r_npc_entity(nid, 597, 500_010, 10, pos));
    }
    crate::combat::npc_ai::npc_test_helpers::insert_npc_spawn_manager(&ctx, sys_id, live_mgr);
    assert_eq!(h.view().npc_spawn_entity_ids.len(), 3);

    crate::combat::npc_ai::complete_ai_step_cleanup_sync(
        &ctx,
        sys_id,
        &h,
        vec![npc_stale],
        vec![
            (npc_stale, npc_killed_1, make_ball(npc_killed_1, 597, pos_1)),
            (npc_stale, ship_1, make_ball(ship_1, 587, pos_1)),
            (npc_stale, npc_killed_2, make_ball(npc_killed_2, 597, pos_2)),
            (npc_stale, ship_2, make_ball(ship_2, 587, pos_2)),
        ],
        ctx.now_unix(),
    );

    assert!(h.view().npc_spawn_entity_ids.is_empty());
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&ship_1));
        assert!(!snap.items.contains_key(&ship_2));
        assert!(snap.killmails.len() >= kms_before + 4);
        assert!(snap
            .killmails
            .values()
            .any(|km| km.victim_character_id == victim));
        assert!(snap
            .killmails
            .values()
            .any(|km| km.victim_character_id == npc_killed_1));
        assert!(snap
            .killmails
            .values()
            .any(|km| km.victim_character_id == npc_killed_2));
        let capsule_id = snap.characters[&victim].active_ship_id;
        assert_ne!(capsule_id, ship_1);
        assert_eq!(snap.items.get(&capsule_id).map(|c| c.type_id), Some(670));
    });

    drop(h);
    assert!(ctx.systems.stop_system(sys_id).await);
}

fn g3s2b_sample_soak(sys_id: SolarSystemId, char_id: i64, ship_id: i64) -> crate::system_actor::actor_state_types::GmLogiSoakState {
    crate::system_actor::actor_state_types::GmLogiSoakState {
        soak_id: 0,
        solar_system_id: sys_id,
        target_char_id: char_id,
        target_ship_id: ship_id,
        npc_type_id: 29_768,
        npc_ids: vec![901_001],
        seed: 7,
        cycle_count: 1,
        cycle_interval_ticks: 2,
        last_cycle_tick: 10,
        started_unix: 1_000,
        last_cycle_unix: 1_010,
        total_shield_repaired: 120.0,
        total_armor_repaired: 80.0,
    }
}

fn g3s2b_sample_deadwarp(sys_id: SolarSystemId, char_id: i64, ship_id: i64) -> crate::system_actor::actor_state_types::GmDeadwarpState {
    crate::system_actor::actor_state_types::GmDeadwarpState {
        deadwarp_id: 0,
        char_id,
        solar_system_id: sys_id,
        ship_id,
        origin_pos: [0.0, 0.0, 0.0],
        anchor_pos: [300_000_000.0, 0.0, 0.0],
        warp_speed_au_s: 3.0,
        phase: crate::system_actor::actor_state_types::DeadwarpPhase::Outbound,
        started_unix: 1_000,
        reached_anchor_unix: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3s2b_view_reflects_every_sentry_soak_and_deadwarp_write_before_return() {
    use crate::services::npc_runtime_test_helpers::{
        mutate_sentry_gun_aggression, seed_gm_deadwarp, seed_gm_logi_soak,
    };
    use crate::system_actor::actor_state_types::DeadwarpPhase;

    // 0. Per-actor ID allocators start at 1 and skip 0 on u64::MAX wrap.
    let mut alloc_st = SystemActorState::default();
    assert_eq!(alloc_st.allocate_gm_logi_soak_id(), 1);
    assert_eq!(alloc_st.allocate_gm_logi_soak_id(), 2);
    alloc_st.next_gm_logi_soak_id = u64::MAX;
    assert_eq!(alloc_st.allocate_gm_logi_soak_id(), u64::MAX);
    assert_eq!(alloc_st.allocate_gm_logi_soak_id(), 1);
    assert_eq!(alloc_st.allocate_gm_deadwarp_id(), 1);
    alloc_st.next_gm_deadwarp_id = u64::MAX;
    assert_eq!(alloc_st.allocate_gm_deadwarp_id(), u64::MAX);
    assert_eq!(alloc_st.allocate_gm_deadwarp_id(), 1);

    let ctx = crate::router::ServerContext::with_repository(Arc::new(
        eve_db::WorldRepository::with_demo_seed_in_memory(),
    ));
    let sys_id = JITA_SYSTEM_ID;
    let h = ctx
        .systems
        .wake_for_gm_command_async(sys_id, "test_g3s2b_view")
        .await
        .expect("wake sys_id");

    // 1. Sentry gun aggression ops + TestAccessOp mutate immediately reflect in h.view().
    let origin = glam::DVec3::new(10.0, 20.0, 30.0);
    h.spawn_ball_with_combat_sync(
        eve_destiny::Ball {
            id: 1001,
            type_id: 587,
            position: origin,
            velocity: glam::DVec3::ZERO,
            max_velocity: 350.0,
            inertia: 2.0,
            mass: 1_000_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        },
        eve_destiny::CombatState::new(),
    )
    .expect("spawn sentry offender ship ball");
    let (post_active, applied) = h
        .apply_sentry_gun_aggression_step(
            sys_id,
            90_000_001,
            1001,
            origin,
            500_000.0,
            true,
            eve_destiny::DamageVector::new(25.0, 25.0, 25.0, 25.0),
        )
        .await
        .expect("apply_sentry_gun_aggression_step on live actor");
    assert!(post_active);
    assert!(applied > 0.0);
    let view_s1 = h.view();
    let s1 = view_s1
        .sentry_gun_aggression
        .get(&1001)
        .expect("sentry entry in view immediately after apply_sentry_gun_aggression_step");
    assert!(s1.active_on_grid);
    assert!((s1.total_sentry_damage_dealt - applied).abs() < 1e-9);
    assert_eq!(s1.sentry_origin, origin);

    assert!(h.deactivate_sentry_gun_aggression_sync(Some(vec![1001])));
    assert!(!h.view().sentry_gun_aggression[&1001].active_on_grid);

    assert!(mutate_sentry_gun_aggression(&ctx, sys_id, 1001, |s| {
        s.active_on_grid = true;
    }));
    assert!(h.view().sentry_gun_aggression[&1001].active_on_grid);

    assert!(h.deactivate_sentry_gun_aggression_sync(None));
    assert!(!h.view().sentry_gun_aggression[&1001].active_on_grid);

    // 2. GM logi soak ops + atomic StepLogiSoakCycle + TestAccessOp seed immediately reflect in h.view().
    let soak1 = g3s2b_sample_soak(sys_id, 90_000_001, 1001);
    let soak_id = h
        .set_gm_logi_soak(soak1.clone())
        .await
        .expect("set_gm_logi_soak returns assigned soak_id");
    assert_eq!(soak_id, 1);
    assert_eq!(
        h.view().gm_logi_soak.as_ref().as_ref().map(|s| s.soak_id),
        Some(soak_id)
    );

    assert!(!h.update_gm_logi_soak_npc_ids_sync(soak_id + 99, vec![9999]));
    assert!(h.update_gm_logi_soak_npc_ids_sync(soak_id, vec![9001, 9002]));
    assert_eq!(
        h.view().gm_logi_soak.as_ref().as_ref().map(|s| &s.npc_ids),
        Some(&vec![9001, 9002])
    );

    // Mismatched expected_soak_id must return Ok(None) without mutating soak state.
    assert_eq!(
        h.step_logi_soak_cycle_sync(LogiSoakCycleActorInput {
            expected_soak_id: soak_id + 99,
            eligible_npcs: vec![9001],
            live_ids: vec![9001],
            target_ship_id: 1001,
            orbit_range_m: 12_000.0,
            shield_total: 100.0,
            armor_total: 100.0,
            mod_type_ids: [3_596, 11_357],
            fx_duration_ms: 2_000.0,
            fx_parity: 0,
            wire_dbuffs: vec![],
            cycle_tick: 12,
            cycle_unix: 1_020,
        })
        .expect("mismatched soak step reply"),
        None
    );
    assert_eq!(
        h.view().gm_logi_soak.as_ref().as_ref().map(|s| s.cycle_count),
        Some(1)
    );

    assert!(h
        .step_logi_soak_cycle_sync(LogiSoakCycleActorInput {
            expected_soak_id: soak_id,
            eligible_npcs: vec![9001],
            live_ids: vec![9001, 9002],
            target_ship_id: 1001,
            orbit_range_m: 12_000.0,
            shield_total: 100.0,
            armor_total: 100.0,
            mod_type_ids: [3_596, 11_357],
            fx_duration_ms: 2_000.0,
            fx_parity: 0,
            wire_dbuffs: vec![],
            cycle_tick: 12,
            cycle_unix: 1_020,
        })
        .expect("matching soak step reply")
        .is_some());
    assert_eq!(
        h.view().gm_logi_soak.as_ref().as_ref().map(|s| s.cycle_count),
        Some(2)
    );

    assert!(h.take_gm_logi_soak(Some(soak_id + 99)).await.is_none());
    assert!(h.view().gm_logi_soak.is_some());
    assert_eq!(
        h.take_gm_logi_soak(Some(soak_id)).await.map(|s| s.soak_id),
        Some(soak_id)
    );
    assert!(h.view().gm_logi_soak.is_none());

    seed_gm_logi_soak(&ctx, sys_id, soak1.clone());
    assert_eq!(
        h.view().gm_logi_soak.as_ref().as_ref().map(|s| s.soak_id),
        Some(2)
    );
    assert_eq!(h.take_gm_logi_soak_sync(None).map(|s| s.soak_id), Some(2));
    assert!(h.view().gm_logi_soak.is_none());

    // 3. GM deadwarp ops + atomic StepDeadwarps + TestAccessOp seed immediately reflect in h.view().
    let dw_ship_id = 2001_i64;
    let dw_ball = eve_destiny::Ball {
        id: dw_ship_id,
        type_id: 587,
        position: glam::DVec3::new(300_000_000.0, 0.0, 0.0),
        velocity: glam::DVec3::ZERO,
        max_velocity: 350.0,
        inertia: 2.0,
        mass: 1_000_000.0,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: eve_destiny::MovementMode::Stop,
    };
    h.spawn_ball_sync(dw_ball).expect("spawn deadwarp ship ball");

    let dw1 = g3s2b_sample_deadwarp(sys_id, 90_000_001, dw_ship_id);
    let dw_id = h
        .insert_gm_deadwarp(dw_ship_id, dw1.clone())
        .await
        .expect("insert_gm_deadwarp returns assigned deadwarp_id");
    assert_eq!(dw_id, 1);
    assert_eq!(
        h.view().gm_deadwarps.get(&dw_ship_id).map(|d| d.deadwarp_id),
        Some(dw_id)
    );

    // Mismatched deadwarp_id must not mutate entry.
    let stale_out = h
        .step_deadwarps_sync(StepDeadwarpsActorInput {
            to_delay: vec![(dw_ship_id, dw_id + 99, 1234)],
            launch_returns: Vec::new(),
            to_remove: Vec::new(),
        })
        .expect("stale step_deadwarps_sync");
    assert!(!stale_out.applied);
    assert_eq!(
        h.view().gm_deadwarps.get(&dw_ship_id).map(|d| d.phase),
        Some(DeadwarpPhase::Outbound)
    );

    let delay_out = h
        .step_deadwarps_sync(StepDeadwarpsActorInput {
            to_delay: vec![(dw_ship_id, dw_id, 1234)],
            launch_returns: Vec::new(),
            to_remove: Vec::new(),
        })
        .expect("delay step_deadwarps_sync");
    assert!(delay_out.applied);
    let dw_delay = h
        .view()
        .gm_deadwarps
        .get(&dw_ship_id)
        .cloned()
        .expect("deadwarp after delay");
    assert_eq!(dw_delay.phase, DeadwarpPhase::AtAnchorDelay);
    assert_eq!(dw_delay.reached_anchor_unix, Some(1234));

    let ret_out = h
        .step_deadwarps_sync(StepDeadwarpsActorInput {
            to_delay: Vec::new(),
            launch_returns: vec![(
                dw_ship_id,
                dw_id,
                90_000_001,
                glam::DVec3::new(300_000_000.0, 0.0, 0.0),
                glam::DVec3::ZERO,
                3.0,
            )],
            to_remove: Vec::new(),
        })
        .expect("launch_returns step_deadwarps_sync");
    assert_eq!(ret_out.returned_ok, vec![dw_ship_id]);
    assert_eq!(
        h.view().gm_deadwarps.get(&dw_ship_id).map(|d| d.phase),
        Some(DeadwarpPhase::Returning)
    );

    let rem_out = h
        .step_deadwarps_sync(StepDeadwarpsActorInput {
            to_delay: Vec::new(),
            launch_returns: Vec::new(),
            to_remove: vec![(dw_ship_id, dw_id, DeadwarpPhase::Returning, Some([0.0; 3]))],
        })
        .expect("remove step_deadwarps_sync");
    assert_eq!(rem_out.committed_arrivals.len(), 1);
    assert!(!h.view().gm_deadwarps.contains_key(&dw_ship_id));

    seed_gm_deadwarp(&ctx, dw_ship_id, dw1.clone());
    assert_eq!(
        h.view().gm_deadwarps.get(&dw_ship_id).map(|d| d.deadwarp_id),
        Some(2)
    );
    assert_eq!(
        h.remove_gm_deadwarp(dw_ship_id, None).await.map(|d| d.deadwarp_id),
        Some(2)
    );
    assert!(h.view().gm_deadwarps.is_empty());

    drop(h);
    assert!(ctx.systems.stop_system(sys_id).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3s2b_stopped_actor_and_cold_system_return_none_or_false_without_spawning() {
    use crate::services::npc_runtime_test_helpers::{
        get_gm_deadwarp, get_gm_logi_soak, get_sentry_gun_aggression, mutate_sentry_gun_aggression,
        sentry_gun_aggression_count,
    };

    let ctx = crate::router::ServerContext::with_repository(Arc::new(
        eve_db::WorldRepository::with_demo_seed_in_memory(),
    ));
    let stopped_sys = JITA_SYSTEM_ID;
    let cold_sys: SolarSystemId = 30_000_144;
    let h = ctx
        .systems
        .wake_for_gm_command_async(stopped_sys, "test_g3s2b_stopped")
        .await
        .expect("wake stopped_sys");
    let stopped_handle = h.clone();
    drop(h);
    assert!(ctx.systems.stop_system(stopped_sys).await);
    assert_eq!(ctx.systems.system_lifecycle_state(stopped_sys), SystemLifecycleState::Cold);
    assert_eq!(ctx.systems.system_lifecycle_state(cold_sys), SystemLifecycleState::Cold);

    let soak = g3s2b_sample_soak(stopped_sys, 90_000_001, 1001);
    let dw = g3s2b_sample_deadwarp(stopped_sys, 90_000_001, 2001);

    // Every mutating / taking actor op on a stopped SystemHandle returns None / false / Err promptly.
    assert!(stopped_handle
        .apply_sentry_gun_aggression_step(
            stopped_sys,
            90_000_001,
            1001,
            glam::DVec3::ZERO,
            500_000.0,
            true,
            eve_destiny::DamageVector::new(10.0, 0.0, 0.0, 0.0),
        )
        .await
        .is_none());
    assert!(!stopped_handle.deactivate_sentry_gun_aggression_sync(None));
    assert!(stopped_handle.set_gm_logi_soak(soak).await.is_none());
    assert!(stopped_handle.take_gm_logi_soak(None).await.is_none());
    assert!(stopped_handle.take_gm_logi_soak_sync(None).is_none());
    assert!(!stopped_handle.update_gm_logi_soak_npc_ids_sync(1, vec![9001]));
    assert!(stopped_handle
        .step_logi_soak_cycle_sync(LogiSoakCycleActorInput {
            expected_soak_id: 1,
            eligible_npcs: vec![9001],
            live_ids: vec![9001],
            target_ship_id: 1001,
            orbit_range_m: 12_000.0,
            shield_total: 100.0,
            armor_total: 100.0,
            mod_type_ids: [3_596, 11_357],
            fx_duration_ms: 2_000.0,
            fx_parity: 0,
            wire_dbuffs: vec![],
            cycle_tick: 1,
            cycle_unix: 1,
        })
        .is_err());
    assert!(stopped_handle.insert_gm_deadwarp(2001, dw).await.is_none());
    assert!(stopped_handle.remove_gm_deadwarp(2001, Some(90_000_001)).await.is_none());
    assert!(stopped_handle
        .step_deadwarps_sync(StepDeadwarpsActorInput {
            to_delay: vec![(2001, 1, 10)],
            launch_returns: Vec::new(),
            to_remove: Vec::new(),
        })
        .is_err());

    // Every service / registry / test-helper path on cold systems returns promptly without spawning.
    for &sys in &[stopped_sys, cold_sys] {
        assert_eq!(
            crate::services::combat_crimewatch::crimewatch_timers::step_sentry_gun_grid_aggression(
                &ctx,
                sys,
                90_000_001,
                1001,
                glam::DVec3::ZERO,
                true,
            )
            .await,
            (false, 0.0)
        );
        crate::services::gm_soak_commands::step_gm_soak_and_deadwarp_for_system(&ctx, sys);
        crate::services::security_mgr::sync_corruption_security_status_change(&ctx, sys, 4, 5);
        assert!(get_sentry_gun_aggression(&ctx, sys, 1001).is_none());
        assert!(!mutate_sentry_gun_aggression(&ctx, sys, 1001, |_| {}));
        assert!(get_gm_logi_soak(&ctx, sys).is_none());
        assert_eq!(ctx.systems.system_lifecycle_state(sys), SystemLifecycleState::Cold);
        assert!(ctx.systems.get_handle(sys).is_none());
        assert!(!ctx.systems.is_system_loaded(sys));
    }
    assert!(ctx.systems.find_live_gm_deadwarp_for_ship_or_char(2001, 90_000_001).is_none());
    assert!(get_gm_deadwarp(&ctx, 2001).is_none());
    assert_eq!(sentry_gun_aggression_count(&ctx), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3s2b_eviction_drops_all_three_and_rewake_starts_empty() {
    use crate::system_actor::npc_tactical_state_types::SentryAggressionState;
    use crate::services::npc_runtime_test_helpers::{
        get_gm_deadwarp, get_gm_logi_soak, get_sentry_gun_aggression, seed_gm_deadwarp,
        seed_gm_logi_soak, seed_sentry_gun_aggression, sentry_gun_aggression_count,
    };

    let ctx = crate::router::ServerContext::with_repository(Arc::new(
        eve_db::WorldRepository::with_demo_seed_in_memory(),
    ));
    let sys_id = JITA_SYSTEM_ID;
    let char_id = 90_000_001_i64;
    let ship_id = 1001_i64;
    let dw_ship_id = 2001_i64;

    let h1 = ctx
        .systems
        .wake_for_gm_command_async(sys_id, "test_g3s2b_evict")
        .await
        .expect("wake gen 1");
    seed_sentry_gun_aggression(
        &ctx,
        sys_id,
        ship_id,
        SentryAggressionState {
            solar_system_id: sys_id,
            offender_char_id: char_id,
            offender_ship_id: ship_id,
            sentry_origin: glam::DVec3::ZERO,
            active_on_grid: true,
            total_sentry_damage_dealt: 99.0,
        },
    );
    seed_gm_logi_soak(&ctx, sys_id, g3s2b_sample_soak(sys_id, char_id, ship_id));
    seed_gm_deadwarp(&ctx, dw_ship_id, g3s2b_sample_deadwarp(sys_id, char_id, dw_ship_id));

    let v1 = h1.view();
    assert_eq!(v1.sentry_gun_aggression.len(), 1);
    assert!(v1.gm_logi_soak.is_some());
    assert_eq!(v1.gm_deadwarps.len(), 1);
    assert_eq!(sentry_gun_aggression_count(&ctx), 1);

    drop(h1);
    let evicted = ctx.systems.evict_idle_systems(0).await;
    assert_eq!(evicted, vec![sys_id]);
    assert_eq!(ctx.systems.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);
    assert!(ctx.systems.get_handle(sys_id).is_none());
    assert!(get_sentry_gun_aggression(&ctx, sys_id, ship_id).is_none());
    assert!(get_gm_logi_soak(&ctx, sys_id).is_none());
    assert!(get_gm_deadwarp(&ctx, dw_ship_id).is_none());
    assert_eq!(sentry_gun_aggression_count(&ctx), 0);

    let h2 = ctx
        .systems
        .wake_for_gm_command_async(sys_id, "test_g3s2b_rewake")
        .await
        .expect("wake gen 2");
    let v2 = h2.view();
    assert!(v2.sentry_gun_aggression.is_empty());
    assert!(v2.gm_logi_soak.is_none());
    assert!(v2.gm_deadwarps.is_empty());
    assert!(get_sentry_gun_aggression(&ctx, sys_id, ship_id).is_none());
    assert!(get_gm_logi_soak(&ctx, sys_id).is_none());
    assert!(get_gm_deadwarp(&ctx, dw_ship_id).is_none());
    assert_eq!(sentry_gun_aggression_count(&ctx), 0);

    drop(h2);
    assert!(ctx.systems.stop_system(sys_id).await);
}
