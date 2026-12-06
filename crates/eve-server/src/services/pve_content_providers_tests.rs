use super::*;
use crate::router::ServerContext;
use crate::services::pve_special_sites::{
    complete_special_dungeon_instance, handle_abyssal_entrance_deployment, handle_pve_special_sites,
    load_triglavian_destroyed_escorts, read_pve_special_reg,
};
use crate::services::space_mining_harvest::{WORMHOLE_GUARD_TYPE_IDS, WORMHOLE_ORE_SITES};
use crate::system_actor::{
    SessionArrivalWakeReason, SystemActivationError, SystemContentProviderMetadata,
    SystemLifecycleState, SystemRegistry,
};
use eve_db::clock::VirtualServerClock;
use eve_db::{
    AsteroidRecord, CosmicAnomalyRecord, InventoryFlag, InventoryItemRecord,
    SeasonalEventSiteRecord, WorldRepository,
};
use eve_machonet::{service_roles, SessionState};
use eve_proto::PyRep;
use eve_sde::{SdeRegistry, SolarSystemId};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn first_pochven_system(sde: &SdeRegistry) -> SolarSystemId {
    sde.solar_systems
        .values()
        .find(|s| s.region_id == 10_000_070)
        .map(|s| s.solar_system_id)
        .expect("Pochven solar system in SDE")
}

fn new_ctx(base_unix: u64) -> ServerContext {
    let ctx = ServerContext::with_sde_and_repository(shared_sde(), Arc::new(WorldRepository::new_empty()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(base_unix)));
    ctx
}

fn db_ep(ctx: &ServerContext) -> (u64, u64) {
    (ctx.db.state_epoch(), ctx.db.tx_commit_count())
}

fn test_ship_ball(id: i64, pos: glam::DVec3, mode: eve_destiny::MovementMode) -> eve_destiny::Ball {
    eve_destiny::Ball {
        id,
        type_id: 587,
        position: pos,
        velocity: glam::DVec3::ZERO,
        max_velocity: 350.0,
        inertia: 0.5,
        mass: 1_000_000.0,
        radius: 50.0,
        speed_fraction: 0.0,
        mode,
    }
}

async fn wait_ball(h: &crate::system_actor::SystemHandle, id: i64) {
    for _ in 0..50 {
        if h.view().balls.contains_key(&id) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("ball {id} missing from ballpark");
}

async fn spawn_ship_and_subscribe(
    ctx: &ServerContext,
    acct: &str,
    char_id: i64,
    sys_id: SolarSystemId,
) -> (SessionState, i64, crate::system_actor::SystemHandle) {
    let sess = provision_space_gm_session(ctx, acct, char_id, sys_id);
    let ship_id = sess.ship_id.expect("ship_id");
    let h = ctx.systems.get_or_spawn(sys_id);
    h.spawn_ball_with_combat(
        test_ship_ball(ship_id, glam::DVec3::ZERO, eve_destiny::MovementMode::Stop),
        ctx.build_ship_combat_state(char_id, ship_id, 587),
    )
    .await
    .expect("spawn test ship ball");
    (sess, ship_id, h)
}

struct TestSeedFailProvider {
    target_sys: SolarSystemId,
    should_fail: Arc<AtomicBool>,
}

impl SystemContentProvider for TestSeedFailProvider {
    fn name(&self) -> &'static str {
        "test_seed_fail_provider"
    }

    fn seed(&self, seed_ctx: &mut SystemContentSeedContext<'_>) -> Result<(), String> {
        if seed_ctx.solar_system_id == self.target_sys && self.should_fail.load(Ordering::Acquire) {
            return Err(format!("injected wake failure for {}", self.target_sys));
        }
        Ok(())
    }
}

fn provision_space_gm_session(
    ctx: &ServerContext,
    account_name: &str,
    char_id: i64,
    sys_id: SolarSystemId,
) -> SessionState {
    ctx.db.provision_gm_account(account_name, "pw", char_id, account_name);
    let (user_id, ship_id) = ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).expect("provisioned char");
        ch.solar_system_id = sys_id;
        ch.station_id = None;
        ch.structure_id = None;
        let uid = ch.user_id;
        let ship_id = ch.active_ship_id;
        if let Some(ship) = snap.items.get_mut(&ship_id) {
            ship.location_id = i64::from(sys_id);
        }
        (uid, ship_id)
    });
    let mut sess = SessionState::new(711);
    sess.user_id = Some(user_id);
    sess.character_id = Some(char_id);
    sess.solar_system_id = Some(sys_id);
    sess.ship_id = Some(ship_id);
    sess.role = service_roles::ROLE_GM_MASK;
    sess
}

#[test]
fn bare_registry_starts_empty_and_server_context_registers_t2a_providers_in_order() {
    let bare = SystemRegistry::new();
    assert_eq!(bare.registered_content_providers(), Ok(Vec::new()));

    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::new_empty()),
    );
    let expected = vec![
        SystemContentProviderMetadata {
            name: PROVIDER_SPECIAL_SITES,
            has_tick: true,
            has_expire: true,
        },
        SystemContentProviderMetadata {
            name: PROVIDER_RESOURCE_SITES,
            has_tick: true,
            has_expire: false,
        },
        SystemContentProviderMetadata {
            name: PROVIDER_HOMEFRONT_SITES,
            has_tick: true,
            has_expire: false,
        },
        SystemContentProviderMetadata {
            name: PROVIDER_EXPLORATION_SITES,
            has_tick: true,
            has_expire: false,
        },
        SystemContentProviderMetadata {
            name: PROVIDER_WORMHOLE_SITES,
            has_tick: true,
            has_expire: false,
        },
    ];
    assert_eq!(
        ctx.systems.registered_content_providers(),
        Ok(expected.clone())
    );

    // Repeated registration is idempotent and preserves deterministic ordering.
    register_default_pve_content_providers(
        &ctx.systems,
        Arc::clone(&ctx.sde),
        Arc::clone(&ctx.db),
        Arc::clone(&ctx.mechanic_rng),
    )
    .expect("idempotent default provider registration");
    assert_eq!(ctx.systems.registered_content_providers(), Ok(expected));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cold_read_rpcs_do_not_wake_systems_seed_content_or_write_db() {
    let (jita, trig_sys, drifter_sys): (SolarSystemId, SolarSystemId, SolarSystemId) =
        (30_000_142, 30_000_012, 31_000_001);
    let ctx = new_ctx(1_776_000_000);
    let mut sess = provision_space_gm_session(&ctx, "t2a_cold_probe", 90_542_001, jita);
    let kw = HashMap::new();

    for sys in [jita, trig_sys, drifter_sys] {
        assert_eq!(ctx.systems.system_lifecycle_state(sys), SystemLifecycleState::Cold);
        assert!(ctx.systems.get_handle(sys).is_none());
        assert_eq!(ctx.systems.current_system_generation(sys), None);
    }

    let epoch0 = ctx.db.state_epoch();
    let commits0 = ctx.db.tx_commit_count();
    for (service, method, args) in [
        ("dungeonInstanceCacheMgr", "GetTriglavianSiteInstances", vec![PyRep::Integer(i64::from(trig_sys))]),
        ("dungeonInstanceCacheMgr", "GetSignatureInstances", vec![PyRep::Integer(i64::from(drifter_sys))]),
        ("map", "GetAllRoamingWeatherSystems", Vec::new()),
    ] {
        let rep = handle_pve_special_sites(&ctx, &mut sess, service, method, &args, &kw)
            .await
            .expect("special_sites handled")
            .expect("special_sites read ok");
        assert!(!matches!(rep, PyRep::None), "{service}.{method} cold response");
    }

    assert_eq!(ctx.db.state_epoch(), epoch0, "cold reads must not bump state_epoch");
    assert_eq!(ctx.db.tx_commit_count(), commits0, "cold reads must not write DB");
    for sys in [jita, trig_sys, drifter_sys] {
        assert_eq!(ctx.systems.system_lifecycle_state(sys), SystemLifecycleState::Cold, "cold read must not wake {sys}");
        assert!(ctx.systems.get_handle(sys).is_none());
        assert_eq!(ctx.systems.current_system_generation(sys), None);
    }
    ctx.db.with_snapshot(|snap| {
        assert!(snap.cosmic_anomalies.is_empty());
        assert!(snap.cosmic_signatures.is_empty());
        assert!(snap.pve_special_sites.triglavian_sites.is_empty());
        assert!(snap.pve_special_sites.drifter_hives.is_empty());
        assert!(snap.pve_special_sites.roaming_storms.is_empty());
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn activation_seeds_t2a_providers_deterministically_and_idle_maintenance_skips_db_writes() {
    let (jita, trig_sys, drifter_sys): (SolarSystemId, SolarSystemId, SolarSystemId) =
        (30_000_142, 30_000_012, 31_000_001);
    let t0: u64 = 1_776_000_000;
    let ctx = new_ctx(t0);
    let mut sess = provision_space_gm_session(&ctx, "t2a_seed_verify", 90_542_002, jita);
    let kw = HashMap::new();

    // Option (A2) (`#7246157293`) + Option B (`#7241308456`): unseeded Jita activation performs
    // 0 DB writes and spawns 0 Homefront/Resource balls; explicit live mining materialization
    // persists mining sites once, and stop -> reactivate stays read-pure (0 DB writes).
    let (epoch_pre_jita, commits_pre_jita) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());
    let jita_handle = ctx.systems.get_or_spawn(jita);
    assert_eq!(ctx.db.state_epoch(), epoch_pre_jita);
    assert_eq!(ctx.db.tx_commit_count(), commits_pre_jita);
    assert_eq!(jita_handle.dynamic_ball_count.load(Ordering::Relaxed), 0);
    assert_eq!(ctx.systems.system_lifecycle_state(jita), SystemLifecycleState::Hibernating);
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.pve_special_sites.homefront_sites.contains_key(&jita));
        assert!(
            !snap
                .cosmic_signatures
                .get(&jita)
                .is_some_and(|v| v.iter().any(|s| s.sig_group == "Ore")),
            "cold get_or_spawn must not eagerly seed hidden Ore cosmic signatures on Jita"
        );
        assert!(
            !snap
                .asteroids
                .values()
                .any(|a| a.solar_system_id == jita && a.belt_id == 0),
            "cold get_or_spawn must not eagerly seed non-belt asteroids on Jita"
        );
    });
    crate::services::mining_sites::materialize_mining_sites_on_live_warp(&ctx, jita).await;
    assert!(ctx.db.tx_commit_count() > commits_pre_jita);

    let persisted_ast_id: i64 = ctx.db.with_snapshot(|snap| {
        assert!(
            snap.cosmic_signatures
                .get(&jita)
                .is_some_and(|v| v.iter().any(|s| s.sig_group == "Ore"))
        );
        snap.asteroids
            .values()
            .find(|a| a.solar_system_id == jita && a.belt_id == 0 && a.quantity > 0)
            .map(|a| a.asteroid_id)
            .expect("persisted non-belt asteroid in Jita")
    });
    assert!(ctx.systems.stop_system(jita).await);
    let (epoch_rehydrate, commits_rehydrate) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());
    let jita_rehydrated = ctx.systems.get_or_spawn(jita);
    assert_eq!(ctx.db.state_epoch(), epoch_rehydrate);
    assert_eq!(ctx.db.tx_commit_count(), commits_rehydrate);
    assert!(jita_rehydrated.view().balls.contains_key(&persisted_ast_id));

    for sys_id in [trig_sys, drifter_sys] {
        let handle = ctx.systems.get_or_spawn(sys_id);
        assert!(ctx.systems.get_handle(sys_id).is_some());
        let expected_state = if handle.dynamic_ball_count.load(Ordering::Relaxed) == 0 {
            SystemLifecycleState::Hibernating
        } else {
            SystemLifecycleState::Live
        };
        assert_eq!(ctx.systems.system_lifecycle_state(sys_id), expected_state);
        let transitions = ctx.systems.recent_lifecycle_transitions();
        let cold_to_loading = transitions.iter().position(|r| {
            r.solar_system_id == sys_id && r.from == SystemLifecycleState::Cold && r.to == SystemLifecycleState::Loading
        });
        let loading_to_live = transitions.iter().position(|r| {
            r.solar_system_id == sys_id && r.from == SystemLifecycleState::Loading && r.to == SystemLifecycleState::Live
        });
        assert!(matches!((cold_to_loading, loading_to_live), (Some(a), Some(b)) if a < b));
    }

    // F-03: activating 31_000_001 seeds ONLY 31_000_001 and leaves sibling Drifter Hives cold.
    assert!(read_pve_special_reg(&ctx, |reg| {
        !reg.triglavian_minor_victory_systems.is_empty()
            && reg.triglavian_sites.get(&trig_sys).is_some_and(|v| !v.is_empty())
            && reg.drifter_hives.contains_key(&drifter_sys)
            && !(31_000_002..=31_000_005).any(|sid| reg.drifter_hives.contains_key(&sid))
    }));
    for sibling in 31_000_002..=31_000_005 {
        assert_eq!(ctx.systems.system_lifecycle_state(sibling), SystemLifecycleState::Cold);
    }

    let (epoch_seeded, commits_seeded) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());
    let trig_rep = handle_pve_special_sites(
        &ctx, &mut sess, "dungeonInstanceCacheMgr", "GetTriglavianSiteInstances", &[PyRep::Integer(i64::from(trig_sys))], &kw,
    )
    .await
    .expect("handled")
    .expect("seeded triglavian dict");
    let PyRep::Dict(trig_outer) = trig_rep else { panic!("expected dict") };
    let (_, PyRep::List(trig_entries)) = &trig_outer[0] else { panic!("expected list") };
    assert_eq!(trig_entries.len(), 2);
    assert_eq!(ctx.db.state_epoch(), epoch_seeded);
    assert_eq!(ctx.db.tx_commit_count(), commits_seeded);
    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(t0 + 60), Ok(3));
    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(t0 + 120), Ok(3));
    assert_eq!(ctx.db.state_epoch(), epoch_seeded);
    assert_eq!(ctx.db.tx_commit_count(), commits_seeded);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn maintenance_expire_and_stop_reactivation_preserve_pruned_state() {
    let trig_sys: SolarSystemId = 30_000_012;
    let ctx = new_ctx(1_776_100_000);
    let _h1 = ctx.systems.get_or_spawn(trig_sys);

    let expired_inst_id: i64 = 99_542_001;
    ctx.db.with_mut_snapshot(|snap| {
        snap.pve_special_sites.seasonal_event_sites.entry(trig_sys).or_default().push(SeasonalEventSiteRecord {
            instance_id: expired_inst_id,
            season_id: 77_001,
            dungeon_id: 999_542,
            dungeon_name: "Expired Seasonal Probe".into(),
            solar_system_id: trig_sys,
            window_start_ft: 1,
            window_end_ft: 100,
            completed: false,
            ..Default::default()
        });
    });

    ctx.advance_secs(30);
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.pve_special_sites.seasonal_event_sites.get(&trig_sys).is_some_and(|l| l.iter().any(|s| s.instance_id == expired_inst_id)));
    });

    assert!(ctx.systems.stop_system(trig_sys).await);
    assert_eq!(ctx.systems.system_lifecycle_state(trig_sys), SystemLifecycleState::Cold);
    let h2 = ctx.systems.get_or_spawn(trig_sys);
    let expected_state = if h2.dynamic_ball_count.load(Ordering::Relaxed) == 0 {
        SystemLifecycleState::Hibernating
    } else {
        SystemLifecycleState::Live
    };
    assert_eq!(ctx.systems.system_lifecycle_state(trig_sys), expected_state);
    ctx.db.with_snapshot(|snap| {
        assert!(snap.pve_special_sites.seasonal_event_sites.get(&trig_sys).is_none_or(|l| !l.iter().any(|s| s.instance_id == expired_inst_id)));
        assert!(snap.pve_special_sites.triglavian_sites.get(&trig_sys).is_some_and(|l| !l.is_empty()));
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_tick_seasonal_rehydration_publishes_view_and_registers_ai_f01() {
    let jita: SolarSystemId = 30_000_142;
    let t0: u64 = 1_776_200_000;
    let ctx = new_ctx(t0);
    let now_ft = ctx.now_blueos_filetime_ticks();
    ctx.db.with_mut_snapshot(|snap| {
        let mut cfg = crate::services::season_fsd::load_season_config(snap);
        cfg.start_time_ft = now_ft - 3_600 * 10_000_000;
        cfg.end_time_ft = now_ft + 3_600 * 10_000_000;
        snap.seasons_and_campaigns.season_configuration = Some(cfg);
    });

    let sites = crate::services::pve_special_sites::ensure_seasonal_event_sites_for_system(&ctx, jita).await;
    assert_eq!(sites.len(), 1);
    let (boss_bid, escort_bids) = (sites[0].boss_npc_ball_id, sites[0].escort_ball_ids.clone());
    let handle = ctx.systems.get_handle(jita).expect("live jita handle");
    handle.try_remove_ball(boss_bid);
    for &ebid in &escort_bids { handle.try_remove_ball(ebid); }
    crate::services::combat_crimewatch::remove_extended_npc(&ctx, jita, boss_bid);
    crate::services::combat_crimewatch::remove_extended_npcs(&ctx, jita, &escort_bids);
    assert!(!handle.view().balls.contains_key(&boss_bid));

    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(t0 + 60), Ok(1));
    let view = handle.view();
    assert!(view.balls.contains_key(&boss_bid));
    for &ebid in &escort_bids { assert!(view.balls.contains_key(&ebid)); }
    assert!(crate::services::combat_crimewatch::has_extended_npc(&ctx, jita, boss_bid));
    for &ebid in &escort_bids {
        assert!(crate::services::combat_crimewatch::has_extended_npc(&ctx, jita, ebid));
    }
    ctx.db.with_snapshot(|snap| {
        assert!(snap.pve_special_sites.sim_clock_sec >= t0 + 60);
        assert!(snap
            .pve_special_sites
            .seasonal_event_sites
            .get(&jita)
            .is_some_and(|l| l.iter().any(|s| s.boss_npc_ball_id == boss_bid)));
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abyssal_cold_fail_closed_f04_and_seasonal_cold_fail_closed_f05() {
    let jita: SolarSystemId = 30_000_142;
    let (char_id, filament_id): (i64, i64) = (90_542_010, 99_542_010);
    let ctx = new_ctx(1_776_300_000);
    let mut sess = provision_space_gm_session(&ctx, "t2a_f04_f05", char_id, jita);
    let ship_id = sess.ship_id.expect("active ship");
    let now_ft = ctx.now_blueos_filetime_ticks();
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(filament_id, InventoryItemRecord {
            item_id: filament_id, type_id: 56131, owner_id: char_id, location_id: ship_id,
            flag: InventoryFlag::Cargo, quantity: 1, singleton: false, version: 1, ..Default::default()
        });
        let mut cfg = crate::services::season_fsd::load_season_config(snap);
        cfg.start_time_ft = now_ft - 3_600 * 10_000_000;
        cfg.end_time_ft = now_ft + 3_600 * 10_000_000;
        snap.seasons_and_campaigns.season_configuration = Some(cfg);
    });
    assert!(ctx.systems.get_handle(jita).is_none());

    let err = handle_abyssal_entrance_deployment(&ctx, &mut sess, &[PyRep::Integer(filament_id)])
        .await
        .expect_err("cold abyssal filament deployment must fail");
    assert_eq!(err.code, "ShipNotInSpace");
    ctx.db.with_snapshot(|snap| assert_eq!(snap.items.get(&filament_id).map(|i| i.quantity), Some(1)));
    assert!(crate::services::pve_special_sites_abyssal::read_abyssal_state(&ctx, |st| st.traces.is_empty()));

    let (ep0, cm0) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());
    assert!(crate::services::pve_special_sites::ensure_seasonal_event_sites_if_live_for_system(&ctx, jita).await.is_empty());
    crate::services::pve_special_sites::ensure_special_sites_spawned_if_live_for_system(&ctx, jita).await;
    assert_eq!((ctx.db.state_epoch(), ctx.db.tx_commit_count()), (ep0, cm0));
    assert!(ctx.systems.get_handle(jita).is_none());

    let missing_sys: SolarSystemId = 99_999_999;
    ctx.systems
        .register_content_provider(Arc::new(TestSeedFailProvider { target_sys: missing_sys, should_fail: Arc::new(AtomicBool::new(true)) }))
        .expect("register wake failure provider");
    assert!(crate::services::pve_special_sites::ensure_seasonal_event_sites_for_system(&ctx, missing_sys).await.is_empty());
    assert_eq!(ctx.db.tx_commit_count(), cm0);
    assert!(ctx.systems.get_handle(missing_sys).is_none());
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.pve_special_sites.seasonal_event_sites.contains_key(&missing_sys));
        assert!(!snap.cosmic_anomalies.contains_key(&missing_sys));
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pochven_reactivation_prunes_stale_hypnosian_ai_f06_and_dead_live_stop_clears_markers_f02() {
    let ctx = new_ctx(1_776_400_000);
    let pochven_sys = first_pochven_system(&ctx.sde);
    let t0 = ctx.now_unix_secs();

    ctx.db.with_mut_snapshot(|snap| {
        snap.cosmic_anomalies.entry(pochven_sys).or_default().push(CosmicAnomalyRecord {
            anomaly_id: "DNG-12345-900001".into(), solar_system_id: pochven_sys,
            name: "Pochven Test Ore Site".into(), anomaly_type: "OreAnomaly".into(),
            ore_types: Vec::new(), signal_strength: 1.0, position: [15_000.0, 0.0, 0.0],
            cleared: false, remaining_volume: 1_000.0, created_unix: t0, lifetime_seconds: 86_400,
        });
        snap.asteroids.insert(99_542_100, AsteroidRecord {
            asteroid_id: 99_542_100, solar_system_id: pochven_sys, belt_id: 0, type_id: 1228,
            quantity: 100, initial_quantity: 100, position: (15_000.0, 0.0, 0.0), radius: 200.0,
        });
    });

    let _h1 = ctx.systems.get_or_spawn(pochven_sys);
    assert!(crate::services::combat_crimewatch::extended_npcs_in_system(&ctx, pochven_sys)
        .iter()
        .any(|n| n.archetype == "PochvenHypnosianSleeper"));
    assert!(ctx.systems.stop_system(pochven_sys).await);
    let stale_bid: i64 = 1_899_542_999;
    if let Some(mut stale) =
        crate::services::combat_crimewatch::extended_npcs_in_system(&ctx, pochven_sys)
            .into_iter()
            .find(|n| n.archetype == "PochvenHypnosianSleeper")
    {
        stale.ball_id = stale_bid;
        stale.solar_system_id = pochven_sys;
        stale.spawn_position = glam::DVec3::new(999_999.0, 0.0, 0.0);
        crate::services::combat_crimewatch::insert_extended_npc(&ctx, pochven_sys, stale);
    }

    let h2 = ctx.systems.get_or_spawn(pochven_sys);
    {
        assert!(
            !crate::services::combat_crimewatch::has_extended_npc(&ctx, pochven_sys, stale_bid),
            "F-06: reactivation must prune stale Hypnosian AI"
        );
        let live_ids: Vec<i64> =
            crate::services::combat_crimewatch::extended_npcs_in_system(&ctx, pochven_sys)
                .into_iter()
                .filter(|n| n.archetype == "PochvenHypnosianSleeper")
                .map(|n| n.ball_id)
                .collect();
        assert!(!live_ids.is_empty());
        for bid in live_ids { assert!(h2.view().balls.contains_key(&bid)); }
    }

    let any_trig_bid = read_pve_special_reg(&ctx, |reg| reg.triglavian_sites.get(&pochven_sys).and_then(|v| v.first()).map(|s| s.boss_npc_ball_id)).expect("triglavian site boss ball");
    assert!(h2.view().balls.contains_key(&any_trig_bid));
    let (tx, rx) = tokio::sync::oneshot::channel();
    h2.cmd_tx.send(crate::system_actor::SystemCommand::ShutdownActor { reply: tx }).await.expect("shutdown actor");
    let _ = rx.await;
    h2.cmd_tx.closed().await;
    assert!(!ctx.systems.stop_system(pochven_sys).await);
    assert!(!ctx.systems.is_special_site_ball_spawned(pochven_sys, any_trig_bid));
    let h3 = ctx.systems.get_or_spawn(pochven_sys);
    assert!(h3.view().balls.contains_key(&any_trig_bid));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bf01_failed_late_seed_does_not_leak_markers_and_subsequent_wake_spawns() {
    let t0: u64 = 1_776_410_000;
    let ctx = new_ctx(t0);
    let pochven_sys = first_pochven_system(&ctx.sde);
    let wh_anom_id = "WH-BF01-ORE-1".to_string();
    ctx.db.with_mut_snapshot(|snap| {
        snap.cosmic_anomalies.entry(pochven_sys).or_default().push(CosmicAnomalyRecord {
            anomaly_id: wh_anom_id.clone(), solar_system_id: pochven_sys,
            name: WORMHOLE_ORE_SITES[0].dungeon_name.into(), anomaly_type: "OreAnomaly".into(),
            ore_types: Vec::new(), signal_strength: 1.0, position: [25_000.0, 0.0, 0.0],
            cleared: false, remaining_volume: 500.0, created_unix: t0, lifetime_seconds: 86_400,
        });
    });
    let should_fail = Arc::new(AtomicBool::new(true));
    ctx.systems.register_content_provider(Arc::new(TestSeedFailProvider { target_sys: pochven_sys, should_fail: Arc::clone(&should_fail) })).expect("register fail provider");

    let err = ctx.systems.wake_for_session_arrival_async(pochven_sys, SessionArrivalWakeReason::Jump).await.err().expect("must abort");
    assert!(matches!(err, SystemActivationError::ContentProviderFailed { ref provider, .. } if provider == "test_seed_fail_provider"));
    assert!(ctx.systems.get_handle(pochven_sys).is_none());
    let trig_bid = read_pve_special_reg(&ctx, |reg| reg.triglavian_sites.get(&pochven_sys).and_then(|v| v.first()).map(|s| s.boss_npc_ball_id)).expect("triglavian site");
    assert!(!ctx.systems.is_special_site_ball_spawned(pochven_sys, trig_bid));
    assert!(!ctx.systems.is_wh_ore_anomaly_hydrated(pochven_sys, &wh_anom_id));

    should_fail.store(false, Ordering::Release);
    let h = ctx.systems.get_or_spawn(pochven_sys);
    assert!(h.view().balls.contains_key(&trig_bid));
    assert!(ctx.systems.is_special_site_ball_spawned(pochven_sys, trig_bid));
    assert!(ctx.systems.is_wh_ore_anomaly_hydrated(pochven_sys, &wh_anom_id));
    assert!(h.view().balls.values().any(|b| WORMHOLE_GUARD_TYPE_IDS.contains(&b.type_id)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bf02_partial_triglavian_escort_kill_survives_stop_reactivation_and_completes() {
    let ctx = new_ctx(1_776_420_000);
    let pochven_sys = first_pochven_system(&ctx.sde);
    let mut sess = provision_space_gm_session(&ctx, "bf02_pilot", 90_542_091, pochven_sys);
    let ship_id = sess.ship_id.expect("ship_id");

    let h1 = ctx.systems.get_or_spawn(pochven_sys);
    let trig = read_pve_special_reg(&ctx, |reg| reg.triglavian_sites.get(&pochven_sys).and_then(|v| v.first()).cloned()).expect("triglavian site");
    let boss_pos = h1
        .view()
        .balls
        .get(&trig.boss_npc_ball_id)
        .expect("triglavian boss ball")
        .position;
    ctx.db.with_mut_snapshot(|snap| {
        snap.item_positions.insert(ship_id, [boss_pos.x, boss_pos.y, boss_pos.z]);
    });
    let killed_escort = trig.escort_ball_ids[0];
    let _ = h1.remove_ball(killed_escort).await;
    let _ = crate::services::pve_special_sites_combat::on_special_site_npc_destroyed_core(&ctx.systems, &ctx.db, &ctx.sde, pochven_sys, killed_escort, Some(90_542_091)).await;
    assert!(ctx.db.with_snapshot(load_triglavian_destroyed_escorts).contains(&killed_escort));

    assert!(ctx.systems.stop_system(pochven_sys).await);
    let h2 = ctx.systems.get_or_spawn(pochven_sys);
    assert!(!h2.view().balls.contains_key(&killed_escort));
    assert!(h2.view().balls.contains_key(&trig.boss_npc_ball_id));

    let _ = h2.remove_ball(trig.boss_npc_ball_id).await;
    for &ebid in &trig.escort_ball_ids[1..] { let _ = h2.remove_ball(ebid).await; }
    let res = complete_special_dungeon_instance(&ctx, &mut sess, trig.instance_id, 1).await.expect("completion succeeds");
    assert_eq!(res.dict_get("completed").and_then(|v| v.as_bool()), Some(true));
    ctx.db.with_snapshot(|snap| {
        let destroyed = load_triglavian_destroyed_escorts(snap);
        for ebid in &trig.escort_ball_ids { assert!(!destroyed.contains(ebid)); }
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bf03_cold_pochven_mining_seed_stays_cold_and_spawns_single_hypnosian_wave() {
    let ctx = new_ctx(1_776_430_000);
    let pochven_sys = first_pochven_system(&ctx.sde);
    assert_eq!(ctx.systems.system_lifecycle_state(pochven_sys), SystemLifecycleState::Cold);
    crate::services::mining_sites::seed_system_mining_sites_from_sde(&ctx, pochven_sys).await;
    assert!(ctx.systems.get_handle(pochven_sys).is_none());
    let ore_site_count = ctx.db.with_snapshot(|snap| snap.cosmic_anomalies.get(&pochven_sys).map(|l| l.iter().filter(|a| a.anomaly_type == "OreAnomaly").count()).unwrap_or(0));
    assert!(ore_site_count > 0);
    let h = ctx.systems.get_or_spawn(pochven_sys);
    let mut initial_npc_pairs: Vec<(i64, u32)> =
        crate::services::combat_crimewatch::extended_npcs_in_system(&ctx, pochven_sys)
            .iter()
            .map(|n| (n.ball_id, n.spawn_group_id))
            .collect();
    initial_npc_pairs.sort_unstable();
    let poch_npcs = crate::services::combat_crimewatch::extended_npcs_in_system(&ctx, pochven_sys);
    let ore_hyp: Vec<i64> = poch_npcs
        .iter()
        .filter(|n| {
            n.archetype == "PochvenHypnosianSleeper"
                && n.spawn_group_id != 9006
                && n.spawn_group_id != 0
        })
        .map(|n| n.ball_id)
        .collect();
    assert_eq!(ore_hyp.len(), ore_site_count * 3);
    for bid in poch_npcs
        .iter()
        .filter(|n| n.archetype == "PochvenHypnosianSleeper")
        .map(|n| n.ball_id)
    {
        assert!(h.view().balls.contains_key(&bid));
    }

    // T7: Consecutive activations of the same Pochven mining system leave NPC entity IDs and groups unchanged.
    for _ in 0..2 {
        assert!(ctx.systems.stop_system(pochven_sys).await);
        let h_re = ctx.systems.get_or_spawn(pochven_sys);
        let after_npcs = crate::services::combat_crimewatch::extended_npcs_in_system(&ctx, pochven_sys);
        let mut after_npc_pairs: Vec<(i64, u32)> = after_npcs
            .iter()
            .map(|n| (n.ball_id, n.spawn_group_id))
            .collect();
        after_npc_pairs.sort_unstable();
        assert_eq!(
            after_npc_pairs,
            initial_npc_pairs,
            "consecutive Pochven mining activation must preserve exact NPC IDs and spawn groups"
        );
        let after_ore_hyp: Vec<i64> = after_npcs
            .iter()
            .filter(|n| {
                n.archetype == "PochvenHypnosianSleeper"
                    && n.spawn_group_id != 9006
                    && n.spawn_group_id != 0
            })
            .map(|n| n.ball_id)
            .collect();
        assert_eq!(after_ore_hyp.len(), ore_hyp.len());
        for bid in &ore_hyp {
            assert!(after_ore_hyp.contains(bid), "ore Hypnosian {bid} must remain tracked");
            assert!(h_re.view().balls.contains_key(bid), "ore Hypnosian ball {bid} must re-spawn");
        }
    }
}

async fn setup_abyssal_cruiser(ctx: &ServerContext, acct: &str, char_id: i64, item_id: i64, item_tid: u32, qty: i32) -> (SessionState, SolarSystemId) {
    let jita: SolarSystemId = 30_000_142;
    let sess = provision_space_gm_session(ctx, acct, char_id, jita);
    let ship_id = sess.ship_id.expect("ship_id");
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ship) = snap.items.get_mut(&ship_id) { ship.type_id = 621; }
        snap.items.insert(item_id, InventoryItemRecord {
            item_id, type_id: item_tid, owner_id: char_id, location_id: ship_id,
            flag: InventoryFlag::Cargo, quantity: qty, singleton: false, version: 1, ..Default::default()
        });
    });
    let h = ctx.systems.get_or_spawn(jita);
    h.spawn_ball(crate::services::pve_incursion_sites::make_site_npc_ball(ship_id, 621, glam::DVec3::new(500_000_000.0, 0.0, 0.0))).await.expect("ship ball");
    (sess, jita)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p0_01_abyssal_wake_failure_preserves_filament_trace_and_char_system() {
    let abyss_sys = crate::services::abyssal_void_mgr::ABYSSAL_SPACE_SYSTEM_ID;
    let (char_id, fil_id): (i64, i64) = (90_542_095, 99_542_095);
    let ctx = new_ctx(1_776_440_000);
    let (mut sess, jita) = setup_abyssal_cruiser(&ctx, "p0_01_abyss", char_id, fil_id, 56131, 2).await;

    let should_fail = Arc::new(AtomicBool::new(true));
    ctx.systems.register_content_provider(Arc::new(TestSeedFailProvider { target_sys: abyss_sys, should_fail: Arc::clone(&should_fail) })).expect("register fail provider");
    let kw = HashMap::new();
    let fil_err = crate::services::abyssal_void_mgr::handle(&ctx, &mut sess, "abyssalMgr", "AbyssalEntranceGateActivation", &[PyRep::Integer(fil_id)], &kw)
        .await.expect("handled").expect_err("must fail when 32_000_001 wake fails");
    assert_eq!(fil_err.code, "ShipNotInSpace");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items.get(&fil_id).map(|i| i.quantity), Some(2));
        assert_eq!(snap.characters[&char_id].solar_system_id, jita);
    });
    assert!(crate::services::pve_special_sites_abyssal::read_abyssal_state(&ctx, |st| st.traces.is_empty()));
    assert!(ctx.systems.get_handle(abyss_sys).is_none());

    let deployed = handle_abyssal_entrance_deployment(&ctx, &mut sess, &[PyRep::Integer(fil_id)]).await.expect("deploy trace");
    let trace_id = deployed.dict_get("traceBallID").and_then(|v| v.as_i64()).expect("traceBallID");
    let tr_err = crate::services::abyssal_void_mgr::handle(&ctx, &mut sess, "abyssalMgr", "AbyssalEntranceGateActivation", &[PyRep::Integer(trace_id)], &kw)
        .await.expect("handled").expect_err("trace activate must fail when 32_000_001 wake fails");
    assert_eq!(tr_err.code, "ShipNotInSpace");
    ctx.db.with_snapshot(|snap| assert_eq!(snap.characters[&char_id].solar_system_id, jita));
    assert!(crate::services::pve_special_sites_abyssal::read_abyssal_state(&ctx, |st| st.traces[&trace_id].entered_char_ids.is_empty()));
    assert!(ctx.systems.get_handle(abyss_sys).is_none());

    should_fail.store(false, Ordering::Release);
    let ok = crate::services::abyssal_void_mgr::handle(&ctx, &mut sess, "abyssalMgr", "AbyssalEntranceGateActivation", &[PyRep::Integer(trace_id)], &kw)
        .await.expect("handled").expect("succeeds after abyssal wake recovers");
    assert!(ok.dict_get("pocketID").and_then(|v| v.as_i64()).is_some_and(|p| p > 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r4_p1_01_rejected_filament_keeps_abyssal_space_cold() {
    let (char_id, bad_item_id): (i64, i64) = (90_542_096, 99_542_096);
    let ctx = new_ctx(1_776_460_000);
    let (mut sess, _) = setup_abyssal_cruiser(&ctx, "r4_p1_01", char_id, bad_item_id, 34, 1).await;
    let kw = HashMap::new();
    for arg in [888_888_888_i64, bad_item_id] {
        let err = crate::services::abyssal_void_mgr::handle(&ctx, &mut sess, "abyssalMgr", "AbyssalEntranceGateActivation", &[PyRep::Integer(arg)], &kw)
            .await.expect("handled").expect_err("invalid filament must fail");
        assert!(matches!(err.code.as_str(), "ItemNotFound" | "InvalidAbyssalFilament"));
        assert!(ctx.systems.get_handle(crate::services::abyssal_void_mgr::ABYSSAL_SPACE_SYSTEM_ID).is_none());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r4_p1_02_homefront_get_instances_then_warp_materializes_outer_entry() {
    let ctx = new_ctx(1_776_470_000);
    let hs_sys = crate::services::pve_homefront_sites::HOMEFRONT_SYSTEMS
        .iter().copied().find(|s| ctx.sde.solar_systems.contains_key(s)).expect("homefront system");
    let mut sess = provision_space_gm_session(&ctx, "r4_p1_02", 90_542_097, hs_sys);
    let res = handle_pve_special_sites(&ctx, &mut sess, "dungeonInstanceCacheMgr", "GetHomefrontSiteInstances", &[], &HashMap::new())
        .await.expect("handled").expect("homefront dict");
    let PyRep::Dict(outer) = res else { panic!("expected dict"); };
    let PyRep::List(entries) = &outer[0].1 else { panic!("expected list"); };
    let inst_id = entries[0].dict_get("instanceID").and_then(|v| v.as_i64()).expect("instanceID");
    read_pve_special_reg(&ctx, |reg| assert!(!reg.homefront_sites.contains_key(&hs_sys)));
    assert!(ctx.systems.get_handle(hs_sys).is_none(), "GetHomefrontSiteInstances must leave cold system unwoken");

    let (ep0, cm0) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());
    let _ = ctx.systems.wake_for_session_arrival_async(hs_sys, SessionArrivalWakeReason::LoginInSpace).await.expect("wake unseeded homefront system");
    assert_eq!(ctx.db.state_epoch(), ep0, "Option A2: unseeded wake must perform 0 DB writes");
    assert_eq!(ctx.db.tx_commit_count(), cm0, "Option A2: unseeded wake must perform 0 DB writes");
    read_pve_special_reg(&ctx, |reg| assert!(!reg.homefront_sites.contains_key(&hs_sys)));

    ctx.db.with_mut_snapshot(|snap| {
        crate::services::pve_homefront_lifecycle::seed_homefront_records_for_system_in_reg(
            &ctx.sde,
            &mut snap.pve_special_sites,
            hs_sys,
        );
    });
    crate::services::pve_homefront_sites::ensure_homefront_outer_entries_sync(&ctx, Some(hs_sys), None);
    let hf_rt = crate::services::pve_homefront_sites::get_homefront_runtime_record(&ctx, inst_id).expect("homefront runtime");
    let h = ctx.systems.get_handle(hs_sys).expect("live homefront system");
    assert!(h.get_ball_snapshot(hf_rt.outer_gate_ball_id).await.ok().flatten().is_some());
    assert!(ctx.systems.stop_system(hs_sys).await);
    let (ep_re, cm_re) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());
    let h_re = ctx.systems.wake_for_session_arrival_async(hs_sys, SessionArrivalWakeReason::LoginInSpace).await.expect("re-wake persisted homefront system");
    assert_eq!(ctx.db.state_epoch(), ep_re, "persisted Homefront re-wake must perform 0 DB writes");
    assert_eq!(ctx.db.tx_commit_count(), cm_re, "persisted Homefront re-wake must perform 0 DB writes");
    assert!(h_re.get_ball_snapshot(hf_rt.outer_gate_ball_id).await.ok().flatten().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r4_p1_03_abyssal_client_is_ready_wakes_cold_pocket_and_spawns_room_balls() {
    let abyss_sys = crate::services::abyssal_void_mgr::ABYSSAL_SPACE_SYSTEM_ID;
    let (char_id, fil_id): (i64, i64) = (90_542_098, 99_542_098);
    let ctx = new_ctx(1_776_480_000);
    let (mut sess, _) = setup_abyssal_cruiser(&ctx, "r4_p1_03", char_id, fil_id, 56131, 1).await;
    let kw = HashMap::new();
    let entered = crate::services::abyssal_void_mgr::handle(&ctx, &mut sess, "abyssalMgr", "AbyssalEntranceGateActivation", &[PyRep::Integer(fil_id)], &kw)
        .await.expect("handled").expect("entered abyss");
    let pocket_id = entered.dict_get("pocketID").and_then(|v| v.as_i64()).expect("pocketID");
    assert!(ctx.systems.stop_system(abyss_sys).await);
    assert!(ctx.systems.get_handle(abyss_sys).is_none());

    let should_fail = Arc::new(AtomicBool::new(true));
    ctx.systems.register_content_provider(Arc::new(TestSeedFailProvider { target_sys: abyss_sys, should_fail: Arc::clone(&should_fail) })).expect("register fail provider");
    let wake_err = crate::services::abyssal_void_mgr::handle(&ctx, &mut sess, "abyssalMgr", "ClientIsReady", &[], &kw)
        .await.expect("handled").expect_err("must fail closed if wake fails");
    assert_eq!(wake_err.code, "ShipNotInSpace");

    should_fail.store(false, Ordering::Release);
    let ready = crate::services::abyssal_void_mgr::handle(&ctx, &mut sess, "abyssalMgr", "ClientIsReady", &[], &kw)
        .await.expect("handled").expect("ready after wake");
    assert_eq!(ready.dict_get("ready").and_then(|v| v.as_bool()), Some(true));
    let h = ctx.systems.get_handle(abyss_sys).expect("woken abyssal handle");
    let marker_id = 1_895_000_000 + pocket_id * 10 + 1;
    assert!(h.get_ball_snapshot(marker_id).await.ok().flatten().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p1_02_seasonal_maintenance_clock_override_respects_season_boundary() {
    let jita: SolarSystemId = 30_000_142;
    let t0: u64 = 1_776_450_000;
    let ctx = new_ctx(t0);
    let t0_ft = ctx.now_blueos_filetime_ticks();
    ctx.db.with_mut_snapshot(|snap| {
        let mut cfg = crate::services::season_fsd::load_season_config(snap);
        cfg.start_time_ft = t0_ft - 3_600 * 10_000_000;
        cfg.end_time_ft = t0_ft + 600 * 10_000_000;
        snap.seasons_and_campaigns.season_configuration = Some(cfg);
    });
    let sites = crate::services::pve_special_sites::ensure_seasonal_event_sites_for_system(&ctx, jita).await;
    let (boss_bid, escort_bids) = (sites[0].boss_npc_ball_id, sites[0].escort_ball_ids.clone());
    let handle = ctx.systems.get_handle(jita).expect("live jita");
    handle.try_remove_ball(boss_bid);
    for &ebid in &escort_bids { handle.try_remove_ball(ebid); }
    crate::services::combat_crimewatch::remove_extended_npc(&ctx, jita, boss_bid);
    crate::services::combat_crimewatch::remove_extended_npcs(&ctx, jita, &escort_bids);
    // Advance db.clock() past season end_time_ft, while passing active maintenance timestamp (t0 + 60).
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(t0 + 1_200)));
    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(t0 + 60), Ok(1));
    assert!(handle.view().balls.contains_key(&boss_bid), "P1-02: post-spawn reconcile must use maintenance timestamp");
    assert!(crate::services::combat_crimewatch::has_extended_npc(&ctx, jita, boss_bid));

    // Advance maintenance override past season end -> expires active site cleanly even when db.clock() stays inside window;
    // then test cooldown-block and respawn boundaries under maintenance override when db.clock() disagrees.
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(t0 + 60)));
    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(t0 + 1_200), Ok(1));
    assert!(ctx.db.with_snapshot(|snap| snap.pve_special_sites.seasonal_event_sites.get(&jita).is_none_or(|l| l.is_empty())));
    assert!(!handle.view().balls.contains_key(&boss_bid));

    ctx.db.with_mut_snapshot(|snap| {
        let mut cfg = crate::services::season_fsd::load_season_config(snap);
        cfg.start_time_ft = crate::sp6_lifecycle::unix_to_filetime(t0 + 1_500);
        cfg.end_time_ft = crate::sp6_lifecycle::unix_to_filetime(t0 + 3_600);
        snap.seasons_and_campaigns.season_configuration = Some(cfg);
        let mut cooldowns = crate::services::pve_special_sites_combat::load_seasonal_cooldown_store(snap);
        cooldowns.until_by_system.insert(jita, t0 + 2_500);
        crate::services::pve_special_sites_combat::save_seasonal_cooldown_store(snap, &cooldowns);
    });
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(t0 + 3_000)));
    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(t0 + 2_000), Ok(1));
    assert!(
        ctx.db.with_snapshot(|snap| snap.pve_special_sites.seasonal_event_sites.get(&jita).is_none_or(|l| l.is_empty())),
        "BF-06: maintenance override before cooldown expiry must stay blocked even if db.clock() elapsed"
    );

    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(t0 + 60)));
    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(t0 + 3_000), Ok(1));
    let spawned_under_override = ctx.db.with_snapshot(|snap| {
        snap.pve_special_sites.seasonal_event_sites.get(&jita).cloned().unwrap_or_default()
    });
    assert_eq!(spawned_under_override.len(), 1, "BF-06: reserve_seasonal_site_in_snap must honor maintenance timestamp override");
    assert!(handle.view().balls.contains_key(&spawned_under_override[0].boss_npc_ball_id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acceptance_t2b1_kspace_homefront_pochven_and_resource_wake_and_rehydrate_cleanly() {
    let ctx = new_ctx(1_776_500_000);

    // 1a. Cold unseeded K-space Homefront wake performs 0 DB writes and spawns 0 Homefront/Resource
    //     balls (`#7246157293` Option A2 + `#7241308456` Option B), staying Hibernating (`dynamic == 0`).
    let hf_sys = crate::services::pve_homefront_sites::HOMEFRONT_SYSTEMS
        .iter()
        .copied()
        .find(|s| ctx.sde.solar_systems.contains_key(s))
        .expect("homefront system in SDE");
    assert_eq!(ctx.systems.system_lifecycle_state(hf_sys), SystemLifecycleState::Cold);
    assert!(read_pve_special_reg(&ctx, |reg| !reg.homefront_sites.contains_key(&hf_sys)));

    // Cold `materialize_mining_sites_on_live_warp` fails closed without waking or writing DB.
    let (ep_cold, cm_cold) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());
    crate::services::mining_sites::materialize_mining_sites_on_live_warp(&ctx, hf_sys).await;
    assert_eq!(ctx.systems.system_lifecycle_state(hf_sys), SystemLifecycleState::Cold);
    assert_eq!((ctx.db.state_epoch(), ctx.db.tx_commit_count()), (ep_cold, cm_cold));

    ctx.systems
        .wake_for_session_arrival_async(hf_sys, SessionArrivalWakeReason::LoginInSpace)
        .await
        .expect("wake unseeded K-space Homefront system");
    assert_eq!((ctx.db.state_epoch(), ctx.db.tx_commit_count()), (ep_cold, cm_cold), "unseeded wake must perform 0 DB writes");
    assert_eq!(ctx.systems.system_lifecycle_state(hf_sys), SystemLifecycleState::Hibernating);
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.pve_special_sites.homefront_sites.contains_key(&hf_sys));
        assert!(!snap.dungeon_runtime.homefront_runtimes.values().any(|rt| rt.solar_system_id == hf_sys));
        assert!(!snap.asteroids.values().any(|a| a.solar_system_id == hf_sys && a.belt_id == 0));
    });
    {
        let h_unseeded = ctx.systems.get_handle(hf_sys).expect("unseeded live homefront handle");
        assert_eq!(h_unseeded.dynamic_ball_count.load(Ordering::Relaxed), 0);
        assert!(
            h_unseeded
                .view()
                .balls
                .keys()
                .all(|&bid| !(1_897_000_000..1_898_000_000).contains(&bid)),
            "unseeded wake must spawn 0 Homefront beacon/gate balls"
        );
    }

    // 1b. Pre-seed persisted `homefront_sites`, stop & wake: `HomefrontSitesContentProvider`
    //     resolves runtimes & materializes Rigid outer gates (`0` dynamic balls), then stop+re-wake
    //     after mining materialization rehydrates every ball with `0` DB writes.
    assert!(ctx.systems.stop_system(hf_sys).await);
    ctx.db.with_mut_snapshot(|snap| {
        crate::services::pve_homefront_lifecycle::seed_homefront_records_for_system_in_reg(
            &ctx.sde,
            &mut snap.pve_special_sites,
            hf_sys,
        );
    });
    ctx.systems
        .wake_for_session_arrival_async(hf_sys, SessionArrivalWakeReason::LoginInSpace)
        .await
        .expect("wake persisted K-space Homefront system");
    assert!(matches!(
        ctx.systems.system_lifecycle_state(hf_sys),
        SystemLifecycleState::Live | SystemLifecycleState::Hibernating
    ));
    assert!(read_pve_special_reg(&ctx, |reg| {
        reg.homefront_sites.get(&hf_sys).is_some_and(|v| !v.is_empty())
    }));

    let hf_gates: Vec<i64> = {
        let h = ctx.systems.get_handle(hf_sys).expect("live homefront handle");
        let balls = &h.view().balls;
        let hf_gates: Vec<i64> = ctx.db.with_snapshot(|snap| {
            assert!(
                !snap.asteroids.values().any(|a| a.solar_system_id == hf_sys && a.belt_id == 0),
                "Option B: K-space arrival wake must not eagerly pollute DB with hidden-signature asteroids"
            );
            snap.dungeon_runtime
                .homefront_runtimes
                .values()
                .filter(|rt| rt.solar_system_id == hf_sys && !rt.completed && !rt.failed)
                .map(|rt| rt.outer_gate_ball_id)
                .collect()
        });
        assert!(!hf_gates.is_empty(), "HomefrontSitesContentProvider must materialize outer gate");
        for &gid in &hf_gates {
            let b = balls.get(&gid).expect("Homefront outer gate ball present");
            assert_eq!(
                b.mode,
                eve_destiny::MovementMode::Rigid,
                "Homefront outer gate ball {gid} must be static Rigid"
            );
        }
        assert_eq!(
            h.dynamic_ball_count.load(Ordering::Relaxed),
            0,
            "Empty K-space Homefront system must keep 0 dynamic balls for hibernation"
        );
        hf_gates
    };

    // Trigger live warp-to-content (when an unseeded cosmic ore anomaly exists) or live warp materialization.
    crate::services::mining_sites::materialize_mining_sites_on_live_warp(&ctx, hf_sys).await;
    let persisted_hf_ast = ctx.db.with_snapshot(|snap| {
        snap.asteroids
            .values()
            .find(|a| a.solar_system_id == hf_sys && a.belt_id == 0 && a.quantity > 0)
            .map(|a| a.asteroid_id)
            .expect("persisted non-belt asteroid in Homefront system after live materialization")
    });
    assert!(
        ctx.systems.get_handle(hf_sys).expect("live handle").view().balls.contains_key(&persisted_hf_ast),
        "Resource asteroid ball {persisted_hf_ast} missing"
    );

    assert!(ctx.systems.stop_system(hf_sys).await);
    let (ep_hf, cm_hf) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());
    ctx.systems
        .wake_for_session_arrival_async(hf_sys, SessionArrivalWakeReason::LoginInSpace)
        .await
        .expect("re-wake K-space Homefront system");
    assert_eq!(ctx.db.state_epoch(), ep_hf, "K-space re-wake must perform 0 DB writes");
    assert_eq!(ctx.db.tx_commit_count(), cm_hf, "K-space re-wake must perform 0 DB writes");
    {
        let h = ctx.systems.get_handle(hf_sys).expect("rehydrated homefront handle");
        let balls = &h.view().balls;
        for &gid in &hf_gates {
            assert!(balls.contains_key(&gid), "Homefront ball {gid} must rehydrate on re-wake");
        }
        assert!(balls.contains_key(&persisted_hf_ast), "Resource asteroid must rehydrate on re-wake");
    }

    // 2. Pochven: Triglavian sites + live-materialized resource asteroids rehydrate with 0 DB writes on re-wake.
    let pochven_sys = first_pochven_system(&ctx.sde);
    assert_eq!(ctx.systems.system_lifecycle_state(pochven_sys), SystemLifecycleState::Cold);
    ctx.systems
        .wake_for_session_arrival_async(pochven_sys, SessionArrivalWakeReason::LoginInSpace)
        .await
        .expect("wake Pochven system");
    let trig_boss = read_pve_special_reg(&ctx, |reg| {
        reg.triglavian_sites
            .get(&pochven_sys)
            .and_then(|l| l.first())
            .map(|s| s.boss_npc_ball_id)
            .expect("Triglavian site boss")
    });
    assert!(
        ctx.db.with_snapshot(|snap| !snap.asteroids.values().any(|a| a.solar_system_id == pochven_sys && a.belt_id == 0)),
        "Option B: Pochven wake must not eagerly pollute asteroids before warp"
    );
    crate::services::mining_sites::materialize_mining_sites_on_live_warp(&ctx, pochven_sys).await;
    let persisted_poch_ast = ctx.db.with_snapshot(|snap| {
        snap.asteroids
            .values()
            .find(|a| a.solar_system_id == pochven_sys && a.belt_id == 0 && a.quantity > 0)
            .map(|a| a.asteroid_id)
            .expect("persisted non-belt asteroid in Pochven")
    });
    assert!(ctx.systems.stop_system(pochven_sys).await);
    let (ep_poch, cm_poch) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());
    ctx.systems
        .wake_for_session_arrival_async(pochven_sys, SessionArrivalWakeReason::LoginInSpace)
        .await
        .expect("re-wake Pochven system");
    assert_eq!(ctx.db.state_epoch(), ep_poch, "Pochven re-wake must perform 0 DB writes");
    assert_eq!(ctx.db.tx_commit_count(), cm_poch, "Pochven re-wake must perform 0 DB writes");
    {
        let h = ctx.systems.get_handle(pochven_sys).expect("rehydrated Pochven handle");
        let balls = &h.view().balls;
        assert!(balls.contains_key(&trig_boss), "Triglavian boss ball must rehydrate");
        assert!(
            balls.contains_key(&persisted_poch_ast),
            "Pochven resource asteroid ball must rehydrate"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cold_read_purity_all_query_rpcs_and_editor_reads_perform_zero_db_writes() {
    let ctx = new_ctx(1_776_510_000);
    let hs_sys = crate::services::pve_homefront_sites::HOMEFRONT_SYSTEMS
        .iter()
        .copied()
        .find(|s| ctx.sde.solar_systems.contains_key(s))
        .expect("homefront system");
    let mut sess = provision_space_gm_session(&ctx, "t2b_read_purity", 90_542_201, hs_sys);
    let kw = HashMap::new();

    let (&sample_did, sample_tmpl) = ctx
        .sde
        .dungeons
        .iter()
        .find(|(_, d)| {
            crate::services::pve_dungeon_editor::resolve_dungeon_rooms_readonly(&ctx, d)
                .iter()
                .any(|r| !r.objects.is_empty())
        })
        .expect("SDE dungeon with rooms and objects");
    let sample_rooms = crate::services::pve_dungeon_editor::resolve_dungeon_rooms_readonly(&ctx, sample_tmpl);
    let sample_room = sample_rooms.iter().find(|r| !r.objects.is_empty()).expect("room with objects");
    let sample_rid = sample_room.room_id;
    let sample_oid = sample_room.objects[0].object_id;

    let (e0, c0) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());

    for (service, method, args) in [
        ("map", "GetIncursionGlobalReport", Vec::new()),
        ("map", "GetEdencomFortressSystems", Vec::new()),
        ("dungeonInstanceCacheMgr", "GetCombatAnomalyInstances", Vec::new()),
        ("dungeonInstanceCacheMgr", "GetCombatAnomaliesCount", Vec::new()),
        ("dungeonInstanceCacheMgr", "GetOreAnomalyInstances", Vec::new()),
        ("dungeonInstanceCacheMgr", "GetOreAnomaliesCount", Vec::new()),
        ("dungeonInstanceCacheMgr", "GetIceBeltInstances", Vec::new()),
        ("dungeonInstanceCacheMgr", "GetIceBeltsCount", Vec::new()),
        ("dungeonInstanceCacheMgr", "GetHomefrontSiteInstances", Vec::new()),
        ("dungeonInstanceCacheMgr", "GetSignatureInstances", Vec::new()),
        ("custom_agency_provider", "get_content_data", Vec::new()),
        ("dungeon", "DEGetRooms", vec![PyRep::Integer(i64::from(sample_did))]),
        ("keeper", "GetDunObjects", vec![PyRep::Integer(sample_rid)]),
        ("dungeon", "GetObjectPosition", vec![PyRep::Integer(sample_oid)]),
        ("dungeon", "GetObjectRotation", vec![PyRep::Integer(sample_oid)]),
        ("dungeon", "GetObjectRadius", vec![PyRep::Integer(sample_oid)]),
        ("dungeon", "GetObjectQuantity", vec![PyRep::Integer(sample_oid)]),
    ] {
        let rep = ctx
            .dispatch_rpc(&mut sess, service, None, method, &args, &kw, None)
            .await;
        assert!(rep.is_ok(), "{service}.{method} cold read failed: {:?}", rep.err());
    }
    let gate_err = ctx
        .dispatch_rpc(
            &mut sess,
            "keeper",
            None,
            "ActivateAccelerationGate",
            &[PyRep::String("DED-999999-3".into())],
            &kw,
            None,
        )
        .await
        .expect_err("cold bogus gate must fail closed");
    assert_eq!(gate_err.code, "DungeonNotFound");

    assert_eq!(ctx.db.state_epoch(), e0, "cold reads must not bump state_epoch");
    assert_eq!(ctx.db.tx_commit_count(), c0, "cold reads must not write DB");
    assert_eq!(ctx.systems.system_lifecycle_state(hs_sys), SystemLifecycleState::Cold);
    assert!(ctx.systems.get_handle(hs_sys).is_none());
    ctx.db.with_snapshot(|snap| {
        assert!(snap.cosmic_anomalies.is_empty());
        assert!(snap.cosmic_signatures.is_empty());
        assert!(snap.dungeon_editor.rooms_by_dungeon.is_empty());
    });
}

fn strip_rust_comments_and_tests(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut in_block_comment = 0usize;
    let mut skip_depth: Option<usize> = None;
    let mut brace_depth = 0usize;
    let mut pending_cfg_test_attr = false;

    for raw_line in src.lines() {
        let mut line = String::new();
        let bytes = raw_line.as_bytes();
        let mut i = 0;
        let mut in_string = false;
        while i < bytes.len() {
            if in_block_comment > 0 {
                if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    in_block_comment += 1;
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    in_block_comment -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if in_string {
                line.push(bytes[i] as char);
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 1;
                    line.push(bytes[i] as char);
                } else if bytes[i] == b'"' {
                    in_string = false;
                }
                i += 1;
                continue;
            }
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
                break;
            }
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                in_block_comment += 1;
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                in_string = true;
            }
            line.push(bytes[i] as char);
            i += 1;
        }

        let trimmed = line.trim();
        if trimmed.contains("#[cfg(test)]")
            || trimmed.contains("#[cfg(any(test,")
        {
            pending_cfg_test_attr = true;
        }
        let open_b = line.bytes().filter(|&b| b == b'{').count();
        let close_b = line.bytes().filter(|&b| b == b'}').count();
        if skip_depth.is_none() && pending_cfg_test_attr {
            if open_b > 0 {
                skip_depth = Some(brace_depth);
                pending_cfg_test_attr = false;
            } else if trimmed.ends_with(';') && !trimmed.starts_with("#[") {
                pending_cfg_test_attr = false;
                brace_depth = brace_depth.saturating_add(open_b).saturating_sub(close_b);
                continue;
            }
        }
        brace_depth = brace_depth.saturating_add(open_b).saturating_sub(close_b);
        if let Some(d) = skip_depth {
            if brace_depth <= d && close_b > 0 {
                skip_depth = None;
            }
            continue;
        }
        out.push_str(&line);
        out.push('\n');
    }
    out
}

fn collect_non_test_rs_files(dir: &std::path::Path, acc: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if p.file_name().and_then(|n| n.to_str()) == Some("tests") {
                continue;
            }
            collect_non_test_rs_files(&p, acc);
        } else if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
            if name.ends_with(".rs")
                && !name.ends_with("_tests.rs")
                && !name.ends_with("_test.rs")
                && name != "tests.rs"
            {
                acc.push(p);
            }
        }
    }
}

#[test]
fn no_hidden_lazy_seed_calls_in_production_router_or_services() {
    let workspace_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root from CARGO_MANIFEST_DIR");
    let roots = eve_testkit::workspace_layout::server_source_roots(workspace_root)
        .unwrap_or_else(|e| panic!("discover server source roots: {e}"));
    assert!(!roots.is_empty(), "expected server-family crate source roots");

    // Deferred to Track 2c (`ensure_zarzakh_patrols_and_gate_guns` and remaining content families).
    const LEGACY_HELPERS: &[&str] = &[
        "ensure_special_sites_initialized",
        "ensure_system_pve_sites_seeded",
        "ensure_dungeon_rooms_seeded",
        "ensure_all_mentioned_dungeon_seeded",
        "ensure_homefront_sites_for_system_locked",
        "ensure_homefront_sites_for_system_locked_with_seed",
        "ensure_store_catalog_seeded",
        "ensure_social_extras_mailing_lists_seeded",
        "ensure_corp_rec_ads_populated_in_snap",
        "seed_component_listings_if_empty",
        "ensure_rookie_overview_seeded",
        "ensure_sde_initialized",
        "ensure_client_flatbuffer_storage_seeded",
        "seed_system_ice_belt_from_sde",
    ];

    let mut scanned_files = 0usize;
    for root in &roots {
        let mut files = Vec::new();
        if root.is_primary_server() {
            collect_non_test_rs_files(&root.src_dir.join("router"), &mut files);
            collect_non_test_rs_files(&root.src_dir.join("services"), &mut files);
        } else {
            collect_non_test_rs_files(&root.src_dir, &mut files);
        }
        files.sort();

        for path in &files {
            let rel = path
                .strip_prefix(&root.src_dir)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if matches!(rel.as_str(), "router/startup_seeds.rs" | "router/context.rs") {
                continue;
            }
            scanned_files += 1;
            let display_rel = root.ratchet_key_for_src_rel(&rel);
            let raw = std::fs::read_to_string(path).expect("read source file");
            let code = strip_rust_comments_and_tests(&raw);
            for (line_idx, line) in code.lines().enumerate() {
                let trimmed = line.trim();
                let is_fn_def = trimmed.starts_with("fn ")
                    || trimmed.starts_with("pub fn ")
                    || trimmed.starts_with("pub(crate) fn ")
                    || trimmed.starts_with("async fn ")
                    || trimmed.starts_with("pub async fn ")
                    || trimmed.starts_with("pub(crate) async fn ");
                if is_fn_def {
                    continue;
                }
                for &helper in LEGACY_HELPERS {
                    let needle = format!("{helper}(");
                    if trimmed.contains(&needle) {
                        panic!(
                            "forbidden production lazy-seed call `{helper}` in {display_rel}:{}",
                            line_idx + 1
                        );
                    }
                }
                if !matches!(
                    rel.as_str(),
                    "services/mining_sites.rs"
                        | "services/pve_content_providers.rs"
                        | "mining_sites.rs"
                        | "pve_content_providers.rs"
                ) && trimmed.contains("seed_system_mining_sites_from_sde(")
                {
                    panic!(
                        "forbidden `seed_system_mining_sites_from_sde(` call in {display_rel}:{}",
                        line_idx + 1
                    );
                }
            }
        }
    }
    assert!(
        scanned_files > 0,
        "expected production files across server-family crates"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn world_writer_contention_defers_seed_without_deadlock_and_drains_on_tick() {
    let ctx = Arc::new(new_ctx(1_776_520_000));
    let hf_sys = crate::services::pve_homefront_sites::HOMEFRONT_SYSTEMS
        .iter()
        .copied()
        .find(|s| ctx.sde.solar_systems.contains_key(s))
        .expect("homefront system in SDE");
    let phased_sys = ctx
        .sde
        .solar_systems
        .keys()
        .copied()
        .find(|&s| s != hf_sys && crate::services::mining_phased_autotarget::is_low_or_null_kspace(&ctx, s))
        .expect("low/null kspace system in SDE");

    let deferred_ast_id: i64 = 200_542_001;
    ctx.db.with_mut_snapshot(|snap| {
        crate::services::pve_homefront_lifecycle::seed_homefront_records_for_system_in_reg(
            &ctx.sde,
            &mut snap.pve_special_sites,
            hf_sys,
        );
        snap.mining_and_ess_state.phased_asteroid_fields.insert(
            phased_sys,
            crate::services::space_mining_harvest::PhasedAsteroidFieldState::new(
                "PHS-T2B1-901".into(),
                phased_sys,
            ),
        );
        snap.asteroids.insert(
            deferred_ast_id,
            AsteroidRecord {
                asteroid_id: deferred_ast_id,
                solar_system_id: phased_sys,
                belt_id: 0,
                type_id: 1230,
                quantity: 5_000,
                initial_quantity: 5_000,
                position: (1.0e8, 0.0, 0.0),
                radius: 150.0,
            },
        );
    });
    assert!(
        ctx.db.with_snapshot(|snap| {
            snap.pve_special_sites.homefront_sites.get(&hf_sys).is_some_and(|v| !v.is_empty())
                && !snap.dungeon_runtime.homefront_runtimes.values().any(|rt| rt.solar_system_id == hf_sys)
        }),
        "pre-seeded Homefront sites must remain unresolved before activation"
    );

    let (e0, c0) = db_ep(&ctx);
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let release = Arc::new(AtomicBool::new(false));
    let holder_db = Arc::clone(&ctx.db);
    let holder_release = Arc::clone(&release);
    let holder = std::thread::spawn(move || {
        holder_db.with_mut_snapshot(|_| {
            held_tx.send(()).unwrap();
            while !holder_release.load(Ordering::Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });
    });
    held_rx.recv().unwrap();

    for target_sys in [hf_sys, phased_sys] {
        let spawn_ctx = Arc::clone(&ctx);
        let _handle = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::task::spawn_blocking(move || spawn_ctx.systems.get_or_spawn(target_sys)),
        )
        .await.expect("get_or_spawn must not deadlock").expect("spawn_blocking join");
        assert!(ctx.systems.get_handle(target_sys).is_some());
    }
    assert_eq!(db_ep(&ctx), (e0, c0), "contended seed must skip DB writes/commits");

    let hf_obs_id: i64 = 900_888_001;
    let hf_handle = ctx.systems.get_handle(hf_sys).expect("live hf handle");
    hf_handle
        .test_with_ballpark_mut_async(move |bp| {
            bp.add_ball(test_ship_ball(hf_obs_id, glam::DVec3::new(5.0e11, 0.0, 0.0), eve_destiny::MovementMode::Rigid));
            bp.register_observer(hf_obs_id);
            let _ = bp.drain_observer_events(hf_obs_id);
        })
        .await;

    release.store(true, Ordering::Release);
    holder.join().unwrap();
    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(1_776_520_060), Ok(2));

    let hf_gates: Vec<i64> = ctx.db.with_snapshot(|snap| {
        snap.dungeon_runtime.homefront_runtimes.values()
            .filter(|rt| rt.solar_system_id == hf_sys && !rt.completed && !rt.failed)
            .map(|rt| rt.outer_gate_ball_id)
            .collect()
    });
    assert!(!hf_gates.is_empty(), "deferred Homefront sites missing");
    let phased_h = ctx.systems.get_handle(phased_sys).expect("live phased handle");
    wait_ball(&phased_h, deferred_ast_id).await;
    assert!(ctx.db.with_snapshot(|snap| {
        snap.mining_and_ess_state.phased_asteroid_fields.get(&phased_sys).is_some_and(|f| f.signature_id == "PHS-T2B1-901")
    }));
    let h = ctx.systems.get_handle(hf_sys).expect("live system handle");
    for &gid in &hf_gates {
        wait_ball(&h, gid).await;
        assert_eq!(h.view().balls[&gid].mode, eve_destiny::MovementMode::Rigid);
    }
    let (all_static, all_slim, obs_evs) = h
        .test_with_ballpark_mut_async({
            let gates = hf_gates.clone();
            move |bp| (
                gates.iter().all(|gid| bp.static_ball_ids.contains(gid)),
                gates.iter().all(|gid| bp.ball_slim_meta.contains_key(gid)),
                bp.drain_observer_events(hf_obs_id),
            )
        })
        .await;
    assert!(all_static && all_slim, "deferred Homefront balls must register static & slim meta");
    for gid in &hf_gates {
        assert!(obs_evs.iter().any(|ev| matches!(ev, eve_destiny::DestinyEvent::AddBalls2 { balls } if balls.iter().any(|b| b.id == *gid))));
    }
    assert_eq!(h.dynamic_ball_count.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn homefront_provider_skips_non_homefront_systems_such_as_perimeter() {
    let ctx = new_ctx(1_776_525_000);
    for sys_id in [30_000_144_u32, 30_000_142_u32] {
        let (ep0, cm0) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());
        let handle = ctx.systems.get_or_spawn(sys_id);
        assert_eq!(ctx.db.state_epoch(), ep0, "unseeded activation of {sys_id} must perform 0 DB writes");
        assert_eq!(ctx.db.tx_commit_count(), cm0, "unseeded activation of {sys_id} must perform 0 DB writes");
        let view = handle.view();
        assert!(
            view.balls.keys().all(|&bid| !(1_897_000_000..1_898_000_000).contains(&bid)),
            "unseeded activation of {sys_id} must spawn 0 Homefront beacon/gate balls"
        );
        ctx.db.with_snapshot(|snap| {
            assert!(!snap.pve_special_sites.homefront_sites.contains_key(&sys_id));
            assert!(
                !snap
                    .dungeon_runtime
                    .homefront_runtimes
                    .values()
                    .any(|rt| rt.solar_system_id == sys_id)
            );
        });
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expired_seasonal_site_under_passive_catalog_cleans_up_without_respawning() {
    let t0: u64 = 1_776_530_000;
    let ctx = new_ctx(t0);
    let t0_ft = ctx.now_blueos_filetime_ticks();
    let jita: SolarSystemId = 30_000_142;

    ctx.db.with_mut_snapshot(|snap| {
        let mut cfg = crate::services::season_fsd::load_season_config(snap);
        cfg.season_id = 77_542;
        cfg.start_time_ft = t0_ft - 3_600 * 10_000_000;
        cfg.end_time_ft = t0_ft + 3_600 * 10_000_000;
        snap.seasons_and_campaigns.seasons_catalog.insert(cfg.season_id, cfg);
        snap.seasons_and_campaigns.season_configuration = None;
        snap.pve_special_sites
            .seasonal_event_sites
            .entry(jita)
            .or_default()
            .push(SeasonalEventSiteRecord {
                instance_id: 1_895_000_777,
                season_id: 77_542,
                dungeon_id: 999_542,
                dungeon_name: "Expired Passive Seasonal Site".into(),
                solar_system_id: jita,
                window_start_ft: 1,
                window_end_ft: t0_ft - 10_000_000,
                completed: false,
                ..Default::default()
            });
    });

    let _ = ctx.systems.get_or_spawn(jita);
    ctx.db.with_snapshot(|snap| {
        assert!(
            snap.pve_special_sites
                .seasonal_event_sites
                .get(&jita)
                .is_none_or(|l| l.is_empty()),
            "expired seasonal site under passive seasons_catalog must clean up without spawning replacement"
        );
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shattered_c1_c6_debris_field_c13_exclusion_and_cold_read_purity() {
    use crate::services::wormhole_lifecycle_ops::system_wormhole_profile_sde;

    let ctx = new_ctx(1_776_535_000);
    let c13_sys = ctx
        .sde
        .solar_systems
        .keys()
        .copied()
        .filter(|&sid| system_wormhole_profile_sde(&ctx.sde, sid).0 == 13)
        .min()
        .expect("SDE contains C13 WH");
    let shattered_sys = ctx
        .sde
        .solar_systems
        .keys()
        .copied()
        .filter(|&sid| {
            let (c, _, shat, _) = system_wormhole_profile_sde(&ctx.sde, sid);
            (1..=6).contains(&c) && shat
        })
        .min()
        .expect("SDE contains shattered C1-C6 WH");
    let kw = HashMap::new();

    // 1. Cold read purity + C13 exclusion across dungeonInstanceCacheMgr & agency RPCs.
    let mut sess = provision_space_gm_session(&ctx, "t2b_shat_c13", 90_542_301, c13_sys);
    let mut shat_cold_sess =
        provision_space_gm_session(&ctx, "t2b_shat_cold", 90_542_303, shattered_sys);
    let (e0, c0) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());

    let c13_ore = ctx
        .dispatch_rpc(&mut sess, "dungeonInstanceCacheMgr", None, "GetOreAnomalyInstances", &[], &kw, None)
        .await
        .expect("C13 GetOreAnomalyInstances");
    let PyRep::Dict(c13_outer) = c13_ore else { panic!("expected Dict") };
    if let Some((_, PyRep::List(c13_dungs))) = c13_outer.first() {
        assert!(
            !c13_dungs
                .iter()
                .any(|item| item.dict_get("dungeonID").and_then(PyRep::as_i64) == Some(3790)),
            "C13 must not advertise an unwarpable Shattered Debris Field (3790)"
        );
    }

    for (svc, method, args) in [
        ("dungeonInstanceCacheMgr", "GetCombatAnomalyInstances", Vec::new()),
        ("dungeonInstanceCacheMgr", "GetOreAnomalyInstances", Vec::new()),
        ("dungeonInstanceCacheMgr", "GetSignatureInstances", Vec::new()),
        ("custom_agency_provider", "get_content_data", Vec::new()),
    ] {
        let rep = ctx.dispatch_rpc(&mut shat_cold_sess, svc, None, method, &args, &kw, None).await;
        assert!(rep.is_ok(), "cold {svc}.{method} failed: {:?}", rep.err());
    }
    let cold_warp_err = ctx
        .dispatch_rpc(
            &mut shat_cold_sess,
            "custom_agency_provider",
            None,
            "warp_to_content",
            &[PyRep::keyval([("dungeonID", PyRep::Integer(3790))])],
            &kw,
            None,
        )
        .await
        .expect_err("cold warp_to_content must fail closed without waking");
    assert_eq!(cold_warp_err.code, "ShipNotInSpace");
    assert_eq!((ctx.db.state_epoch(), ctx.db.tx_commit_count()), (e0, c0));
    assert_eq!(ctx.systems.system_lifecycle_state(c13_sys), SystemLifecycleState::Cold);
    assert_eq!(ctx.systems.system_lifecycle_state(shattered_sys), SystemLifecycleState::Cold);

    // 2. Live shattered C1-C6 advertises and warps cleanly to Shattered Debris Field (3790).
    let (mut shat_sess, shat_ship, shat_h) = spawn_ship_and_subscribe(&ctx, "t2b_shat_live", 90_542_302, shattered_sys).await;
    let _shat_sub = shat_h.event_tx.subscribe();
    ctx.systems.run_content_maintenance_for_active_systems(ctx.now_unix_secs()).expect("seed shattered_sys");

    let live_combat = ctx
        .dispatch_rpc(&mut shat_sess, "dungeonInstanceCacheMgr", None, "GetCombatAnomalyInstances", &[], &kw, None)
        .await
        .expect("live GetCombatAnomalyInstances");
    let live_ore = ctx
        .dispatch_rpc(&mut shat_sess, "dungeonInstanceCacheMgr", None, "GetOreAnomalyInstances", &[], &kw, None)
        .await
        .expect("live GetOreAnomalyInstances");
    let has_shd_entries = |rep: &PyRep| -> (usize, Option<i64>, Vec<u32>) {
        let PyRep::Dict(outer) = rep else { return (0, None, Vec::new()) };
        let Some((_, PyRep::List(items))) = outer.first() else { return (0, None, Vec::new()) };
        let keys: Vec<u32> = items
            .iter()
            .filter_map(|item| {
                item.dict_get("dungeonID")
                    .and_then(PyRep::as_i64)
                    .and_then(|v| u32::try_from(v).ok())
            })
            .collect();
        let iid_3790 = items.iter().find_map(|item| {
            if item.dict_get("dungeonID").and_then(PyRep::as_i64) == Some(3790) {
                item.dict_get("instanceID").and_then(PyRep::as_i64)
            } else {
                None
            }
        });
        (items.len(), iid_3790, keys)
    };
    let (combat_len, combat_3790_iid, _) = has_shd_entries(&live_combat);
    assert!(combat_len >= 1 && combat_3790_iid.is_some(), "live shattered C1-C6 must advertise 3790 in combat instances");
    let (ore_len, ore_3790_iid, ore_keys) = has_shd_entries(&live_ore);
    assert_eq!(ore_len, 1, "live shattered C1-C6 must advertise exactly 1 Shattered Debris Field entry, got {ore_keys:?}");
    let ore_3790_iid = ore_3790_iid.expect("live shattered C1-C6 must advertise 3790 in ore instances");
    let sde_shd_did = crate::services::mining_sites::find_dungeon_id(&ctx.sde, "Shattered Debris Field")
        .expect("SDE Shattered Debris Field dungeon");
    assert!(!ore_keys.contains(&sde_shd_did), "must not duplicate 3790 and SDE {sde_shd_did} in live GetOreAnomalyInstances");

    // Warping via SDE 5605 (with deterministic synthetic instanceID) must resolve SHD-<sys> cleanly without double-seeding DNG-5605-*.
    let synth_sde_shd_iid = crate::services::pve_dungeon_cache::registry_instance_id(&format!(
        "DNG-{sde_shd_did}-{shattered_sys}"
    ));
    let warp_5605 = ctx
        .dispatch_rpc(
            &mut shat_sess,
            "custom_agency_provider",
            None,
            "warp_to_content",
            &[PyRep::keyval([
                ("dungeonID", PyRep::Integer(i64::from(sde_shd_did))),
                ("instanceID", PyRep::Integer(synth_sde_shd_iid)),
            ])],
            &kw,
            None,
        )
        .await
        .expect("live warp_to_content to Shattered Debris Field via SDE 5605 must resolve SHD-<sys>");
    assert_eq!(warp_5605, PyRep::None);
    ctx.db.with_snapshot(|snap| {
        assert!(
            !snap
                .cosmic_anomalies
                .get(&shattered_sys)
                .is_some_and(|l| l.iter().any(|a| a.anomaly_type == "OreAnomaly")),
            "warping via SDE 5605 must resolve active SHD-<sys> without triggering duplicate DNG-5605-* seeding"
        );
    });

    // Reposition ship back to origin (stopped) so second warp via 3790 also runs end-to-end.
    shat_h
        .test_with_ballpark_mut_async(move |bp| {
            if let Some(b) = bp.balls.get_mut(&shat_ship) {
                b.position = glam::DVec3::ZERO;
                b.velocity = glam::DVec3::ZERO;
                b.mode = eve_destiny::MovementMode::Stop;
            }
        })
        .await;
    let warp_res = ctx
        .dispatch_rpc(
            &mut shat_sess,
            "custom_agency_provider",
            None,
            "warp_to_content",
            &[PyRep::keyval([
                ("dungeonID", PyRep::Integer(3790)),
                ("instanceID", PyRep::Integer(ore_3790_iid)),
            ])],
            &kw,
            None,
        )
        .await
        .expect("live warp_to_content to Shattered Debris Field (3790) must succeed");
    assert_eq!(warp_res, PyRep::None);

    // 3. Clearing SHD-<sys> suppresses both 3790 and SDE 5605 re-advertisement and rejects warp with SiteNotFound.
    shat_h
        .test_with_ballpark_mut_async(move |bp| {
            if let Some(b) = bp.balls.get_mut(&shat_ship) {
                b.position = glam::DVec3::ZERO;
                b.velocity = glam::DVec3::ZERO;
                b.mode = eve_destiny::MovementMode::Stop;
            }
        })
        .await;
    let shd_site_id = format!("SHD-{shattered_sys}");
    crate::services::pve_exploration::with_pve_exploration_reg(&ctx, |reg| {
        if let Some(list) = reg.sites_by_system.get_mut(&shattered_sys) {
            for s in list.iter_mut() {
                if s.site_category == "ShatteredDebris" || s.site_id == shd_site_id {
                    s.cleared = true;
                }
            }
        }
    });
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(list) = snap.cosmic_anomalies.get_mut(&shattered_sys) {
            for a in list.iter_mut() {
                if a.anomaly_id == shd_site_id {
                    a.cleared = true;
                }
            }
        }
    });
    let cleared_ore = ctx
        .dispatch_rpc(&mut shat_sess, "dungeonInstanceCacheMgr", None, "GetOreAnomalyInstances", &[], &kw, None)
        .await
        .expect("cleared GetOreAnomalyInstances");
    assert_eq!(has_shd_entries(&cleared_ore).0, 0, "cleared SHD-<sys> must suppress 3790 and SDE {sde_shd_did}");
    for cleared_did in [3790_u32, sde_shd_did] {
        let err = ctx
            .dispatch_rpc(
                &mut shat_sess,
                "custom_agency_provider",
                None,
                "warp_to_content",
                &[PyRep::keyval([("dungeonID", PyRep::Integer(i64::from(cleared_did)))])],
                &kw,
                None,
            )
            .await
            .expect_err("cleared SHD-<sys> warp must reject with SiteNotFound");
        assert_eq!(err.code, "SiteNotFound");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exploration_cold_unseeded_kspace_wake_zero_subscribers_performs_zero_db_writes() {
    let ctx = new_ctx(1_776_600_000);
    let jita: SolarSystemId = 30_000_142;
    assert_eq!(ctx.systems.system_lifecycle_state(jita), SystemLifecycleState::Cold);

    let ep0 = db_ep(&ctx);
    let handle = ctx.systems.wake_for_session_arrival_async(jita, SessionArrivalWakeReason::LoginInSpace).await.expect("wake Jita");
    assert_eq!(handle.event_tx.receiver_count(), 0);
    assert_eq!(db_ep(&ctx), ep0, "unseeded K-space wake must perform 0 DB writes");
    assert_eq!(handle.dynamic_ball_count.load(Ordering::Relaxed), 0);

    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(1_776_600_010), Ok(1));
    assert_eq!(db_ep(&ctx), ep0, "unsubscribed maintenance tick must perform 0 DB writes");
    assert!(crate::services::pve_exploration::read_pve_exploration_reg(&ctx, |reg| {
        !reg.seeded_systems.get(&jita).copied().unwrap_or(false)
            && reg.sites_by_system.get(&jita).is_none_or(|v| v.is_empty())
    }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exploration_stop_and_reactivate_rehydrates_persisted_sites_with_zero_db_writes() {
    let (t0, k_sys) = (1_776_610_000_u64, 30_000_144_u32);
    let ctx = new_ctx(t0);

    let h1 = ctx.systems.wake_for_session_arrival_async(k_sys, SessionArrivalWakeReason::LoginInSpace).await.expect("wake");
    let sub1 = h1.event_tx.subscribe();
    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(t0 + 1), Ok(1));

    let expected_ball_ids = crate::services::pve_exploration::read_pve_exploration_reg(&ctx, |reg| {
        assert_eq!(reg.seeded_systems.get(&k_sys), Some(&true));
        let sites = reg.sites_by_system.get(&k_sys).expect("seeded exploration sites");
        assert!(!sites.is_empty());
        let mut balls: Vec<i64> = Vec::new();
        for s in sites {
            if let Some(gid) = s.gate_ball_id {
                balls.push(gid);
            }
            balls.extend(s.active_npc_ball_ids.iter().copied());
        }
        balls
    });
    assert!(!expected_ball_ids.is_empty());
    for &bid in &expected_ball_ids {
        wait_ball(&h1, bid).await;
    }
    drop(sub1);
    assert!(ctx.systems.stop_system(k_sys).await);
    assert_eq!(ctx.systems.system_lifecycle_state(k_sys), SystemLifecycleState::Cold);

    let ep_re = db_ep(&ctx);
    let h2 = ctx.systems.wake_for_session_arrival_async(k_sys, SessionArrivalWakeReason::Jump).await.expect("reactivate");
    assert_eq!(db_ep(&ctx), ep_re, "reactivation rehydrate must perform 0 DB writes");
    let view2 = h2.view();
    for bid in &expected_ball_ids {
        assert!(view2.balls.contains_key(bid), "persisted exploration ball {bid} must rehydrate");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exploration_active_subscriber_tick_seeds_once_and_subsequent_ticks_write_zero_db() {
    let (t0, k_sys) = (1_776_620_000_u64, 30_000_142_u32);
    let ctx = new_ctx(t0);

    let h = ctx.systems.wake_for_session_arrival_async(k_sys, SessionArrivalWakeReason::LoginInSpace).await.expect("wake Jita");
    let _sub = h.event_tx.subscribe();
    assert!(crate::services::pve_exploration::read_pve_exploration_reg(&ctx, |reg| {
        !reg.seeded_systems.get(&k_sys).copied().unwrap_or(false)
    }));

    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(t0 + 1), Ok(1));
    let first_ball = crate::services::pve_exploration::read_pve_exploration_reg(&ctx, |reg| {
        assert_eq!(reg.seeded_systems.get(&k_sys), Some(&true));
        reg.sites_by_system.get(&k_sys).expect("seeded Jita sites").iter().flat_map(|s| {
            s.gate_ball_id.into_iter().chain(s.hackable_can_ids.iter().copied()).chain(s.active_npc_ball_ids.iter().copied())
        }).next().expect("at least one seeded exploration ball id")
    });
    wait_ball(&h, first_ball).await;

    let ep_post = db_ep(&ctx);
    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(t0 + 2), Ok(1));
    assert_eq!(db_ep(&ctx), ep_post, "subsequent subscribed maintenance ticks must perform 0 DB writes");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exploration_pochven_activation_seeds_hypnosian_sleepers_and_hive_without_dispatch_hook() {
    let t0: u64 = 1_776_630_000;
    let ctx = new_ctx(t0);
    let pochven_sys = first_pochven_system(&ctx.sde);
    assert_eq!(ctx.systems.system_lifecycle_state(pochven_sys), SystemLifecycleState::Cold);

    let h = ctx.systems.wake_for_session_arrival_async(pochven_sys, SessionArrivalWakeReason::Jump).await.expect("wake Pochven");
    let expected_hive_site_id = format!("PVE-POCHVEN-HIVE-{pochven_sys}");
    let hive_npcs = crate::services::pve_exploration::read_pve_exploration_reg(&ctx, |reg| {
        assert_eq!(reg.seeded_systems.get(&pochven_sys), Some(&true));
        let hive = reg.sites_by_system.get(&pochven_sys)
            .and_then(|v| v.iter().find(|s| s.site_id == expected_hive_site_id))
            .expect("Torpid Sleeper Hive persisted");
        assert!(!hive.active_npc_ball_ids.is_empty());
        hive.active_npc_ball_ids.clone()
    });
    let (celestial_ids, hive_ids, expected_pos_by_id): (
        Vec<i64>,
        Vec<i64>,
        std::collections::HashMap<i64, glam::DVec3>,
    ) = {
        let mut poch_npcs =
            crate::services::combat_crimewatch::extended_npcs_in_system(&ctx, pochven_sys);
        poch_npcs.sort_by_key(|n| n.ball_id);
        let match_ids = |gid: u32| -> Vec<i64> {
            poch_npcs
                .iter()
                .filter(|n| n.archetype == "PochvenHypnosianSleeper" && n.spawn_group_id == gid)
                .map(|n| n.ball_id)
                .collect()
        };
        let pos_map = poch_npcs
            .iter()
            .map(|n| (n.ball_id, n.spawn_position))
            .collect();
        (match_ids(0), match_ids(9006), pos_map)
    };
    let mut expected_hive_site_ids = hive_npcs.clone();
    expected_hive_site_ids.sort_unstable();
    assert!(!celestial_ids.is_empty());
    assert_eq!(hive_ids, expected_hive_site_ids);
    let balls = &h.view().balls;
    for bid in celestial_ids.iter().chain(hive_ids.iter()) {
        assert!(balls.contains_key(bid), "Pochven Hypnosian ball {bid} missing");
    }

    for cycle in 0..2 {
        assert!(ctx.systems.stop_system(pochven_sys).await);
        let ep_re = db_ep(&ctx);
        let h2 = ctx.systems.wake_for_session_arrival_async(pochven_sys, SessionArrivalWakeReason::LoginInSpace).await.expect("re-wake Pochven");
        assert_eq!(db_ep(&ctx), ep_re, "Pochven re-wake must perform 0 DB writes");
        let mut after_npcs = crate::services::combat_crimewatch::extended_npcs_in_system(&ctx, pochven_sys);
        after_npcs.sort_by_key(|n| n.ball_id);
        let after_cel: Vec<i64> = after_npcs
            .iter()
            .filter(|n| n.archetype == "PochvenHypnosianSleeper" && n.spawn_group_id == 0)
            .map(|n| n.ball_id)
            .collect();
        let after_hive: Vec<i64> = after_npcs
            .iter()
            .filter(|n| n.archetype == "PochvenHypnosianSleeper" && n.spawn_group_id == 9006)
            .map(|n| n.ball_id)
            .collect();
        assert_eq!(
            after_cel, celestial_ids,
            "T7 cycle {cycle}: celestial group-0 Hypnosian IDs must remain identical"
        );
        assert_eq!(
            after_hive, hive_ids,
            "T7 cycle {cycle}: Torpid Sleeper Hive group-9006 Hypnosian IDs must remain identical"
        );
        assert_eq!(
            after_npcs.len(),
            celestial_ids.len() + hive_ids.len(),
            "T7: consecutive Pochven exploration activations must keep NPC entity count unchanged"
        );
        for ent in &after_npcs {
            let expected_pos = expected_pos_by_id[&ent.ball_id];
            assert!(
                ent.spawn_position.distance(expected_pos) <= 1.0,
                "T7 cycle {cycle}: Hypnosian {} position must stay within 1.0m",
                ent.ball_id
            );
        }
        for bid in celestial_ids.iter().chain(hive_ids.iter()) {
            assert!(h2.view().balls.contains_key(bid), "Pochven Hypnosian {bid} must rehydrate");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn aborted_pochven_wake_performs_zero_db_ephemeral_or_anomaly_side_effects() {
    let ctx = new_ctx(1_776_631_000);
    let (pochven_sys, char_id) = (first_pochven_system(&ctx.sde), 90_631_001_i64);
    ctx.db.with_mut_snapshot(|snap| {
        snap.fleet_and_social_ops.signal_tracker_subs.insert(pochven_sys, vec![char_id]);
    });
    let (eid0, anoms0) = ctx.db.with_snapshot(|snap| {
        (snap.next_entity_id, snap.cosmic_anomalies.get(&pochven_sys).cloned().unwrap_or_default())
    });

    ctx.systems.arm_force_publish_wouldblock_for_test();
    let err = ctx.systems.wake_for_session_arrival_async(pochven_sys, SessionArrivalWakeReason::Jump).await.err().expect("abort fails closed");
    assert!(matches!(err, SystemActivationError::ConcurrentActivationAborted { solar_system_id } if solar_system_id == pochven_sys));
    assert!(ctx.systems.get_handle(pochven_sys).is_none());
    assert!(crate::services::pve_exploration::read_pve_exploration_reg(&ctx, |reg| {
        !reg.seeded_systems.get(&pochven_sys).copied().unwrap_or(false) && reg.sites_by_system.get(&pochven_sys).is_none_or(Vec::is_empty)
    }));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.next_entity_id, eid0);
        assert_eq!(snap.cosmic_anomalies.get(&pochven_sys).cloned().unwrap_or_default(), anoms0);
    });
    assert!(ctx.drain_notifications_for_char(char_id).is_empty());
    assert_eq!(
        crate::services::combat_crimewatch::extended_npcs_in_system(&ctx, pochven_sys).len(),
        0
    );

    let h = ctx.systems.wake_for_session_arrival_async(pochven_sys, SessionArrivalWakeReason::Jump).await.expect("recovery wake");
    assert!(crate::services::pve_exploration::read_pve_exploration_reg(&ctx, |reg| reg.seeded_systems.get(&pochven_sys).copied().unwrap_or(false)));
    let live_poch_npcs: Vec<i64> =
        crate::services::combat_crimewatch::extended_npcs_in_system(&ctx, pochven_sys)
            .into_iter()
            .map(|n| n.ball_id)
            .collect();
    assert!(!live_poch_npcs.is_empty());
    let balls = &h.view().balls;
    for bid in live_poch_npcs {
        assert!(balls.contains_key(&bid));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wormhole_provider_cold_kspace_wake_hydrates_k162_pochven_wormhole_and_guards() {
    let (t0, k_sys) = (1_776_640_000_u64, 30_000_144_u32);
    let ctx = new_ctx(t0);
    let poch_sys = first_pochven_system(&ctx.sde);

    ctx.db.with_mut_snapshot(|snap| {
        snap.cosmic_signatures.entry(k_sys).or_default().push(eve_db::CosmicSignatureRecord {
            signature_id: "K162-PCH-901".into(), solar_system_id: k_sys, sig_group: "Wormhole".into(),
            type_name: "Unstable Wormhole (K162)".into(), position: [20_000_000.0, 0.0, 0.0],
            signal_strength: 0.0, wormhole_type_id: Some(26_272), destination_system_id: Some(poch_sys),
            created_unix: t0, lifetime_seconds: 86_400, max_mass_kg: 1e9, remaining_mass_kg: 1e9,
            max_jump_mass_kg: 410_000_000.0, collapsed: false,
        });
    });

    let ep0 = db_ep(&ctx);
    let h = ctx.systems.wake_for_session_arrival_async(k_sys, SessionArrivalWakeReason::LoginInSpace).await.expect("wake K-space");
    assert_eq!(db_ep(&ctx), ep0, "K162 hydration performs 0 DB writes");

    let anchor_id = crate::services::wormhole_lifecycle_ops::wormhole_exit_item_id_for_signature(k_sys, "PCH-901");
    let (g0, g1) = (anchor_id.saturating_add(10), anchor_id.saturating_add(11));
    let balls = &h.view().balls;
    assert_eq!(balls.get(&anchor_id).map(|b| b.type_id), Some(26_272));
    assert_eq!(balls.get(&g0).map(|b| b.type_id), Some(48_087));
    assert_eq!(balls.get(&g1).map(|b| b.type_id), Some(48_092));
    assert!(
        crate::services::combat_crimewatch::has_extended_npc(&ctx, k_sys, g0)
            && crate::services::combat_crimewatch::has_extended_npc(&ctx, k_sys, g1)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resource_sites_unoccupied_tick_performs_zero_db_writes_and_live_occupied_seeds_mining_and_phased_once() {
    let t0: u64 = 1_776_650_000;
    let ctx = new_ctx(t0);
    let null_sys: SolarSystemId = if ctx.sde.solar_systems.contains_key(&30_004_759) {
        30_004_759
    } else {
        ctx.sde.solar_systems.keys().copied()
            .find(|&s| crate::services::mining_phased_autotarget::is_low_or_null_kspace(&ctx, s))
            .expect("low/null kspace system in SDE")
    };

    let ep0 = db_ep(&ctx);
    let _ = ctx.systems.wake_for_session_arrival_async(null_sys, SessionArrivalWakeReason::LoginInSpace).await.expect("wake unoccupied");
    assert_eq!(db_ep(&ctx), ep0);
    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(t0 + 1), Ok(1));
    assert_eq!(db_ep(&ctx), ep0, "unoccupied ResourceSitesContentProvider::tick performs 0 DB writes");
    ctx.db.with_snapshot(|snap| {
        assert!(snap.cosmic_anomalies.get(&null_sys).is_none_or(|l| l.is_empty()));
        assert!(!snap.mining_and_ess_state.phased_asteroid_fields.contains_key(&null_sys));
    });

    let (_sess, _ship_id, h) = spawn_ship_and_subscribe(&ctx, "t2b2_live_miner", 90_542_401, null_sys).await;
    ctx.set_mechanic_rng_seed(Some(2));
    let ep_pre = db_ep(&ctx);
    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(t0 + 2), Ok(1));
    assert!(ctx.db.state_epoch() > ep_pre.0 && ctx.db.tx_commit_count() > ep_pre.1);

    let (ast_ids, has_ore_anom, has_phased_field, has_prismaticite) = ctx.db.with_snapshot(|snap| (
        snap.asteroids.values().filter(|a| a.solar_system_id == null_sys && a.belt_id == 0 && a.quantity > 0).map(|a| a.asteroid_id).collect::<Vec<_>>(),
        snap.cosmic_anomalies.get(&null_sys).is_some_and(|l| l.iter().any(|a| a.anomaly_type == "OreAnomaly")),
        snap.mining_and_ess_state.phased_asteroid_fields.contains_key(&null_sys),
        snap.asteroids.values().any(|a| a.solar_system_id == null_sys && a.type_id == 90_041 && a.quantity > 0),
    ));
    assert!(has_ore_anom && has_phased_field && has_prismaticite && !ast_ids.is_empty());
    for &id in &ast_ids {
        wait_ball(&h, id).await;
    }

    let ep_post = db_ep(&ctx);
    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(t0 + 3), Ok(1));
    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(t0 + 4), Ok(1));
    assert_eq!(db_ep(&ctx), ep_post, "subsequent ticks after seeding must perform 0 DB writes");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn production_from_config_seeds_special_site_globals_and_supports_homefront_incursion_and_storm_progression()
{
    let _env_guard = crate::lock_test_env_read();
    let mut prod_cfg = crate::config::ServerConfig::default();
    prod_cfg.storage.backend = "memory".into();
    prod_cfg.feature_flags.seed_demo = false;

    let ctx = ServerContext::from_config(&prod_cfg).expect("from_config prod");
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_000_000)));
    let hf_sys = crate::services::pve_homefront_sites::HOMEFRONT_SYSTEMS[0];
    assert!(ctx.systems.get_handle(hf_sys).is_none());

    let assert_globals_and_beacons = |context: &ServerContext| -> u32 {
        context.db.with_snapshot(|snap| {
            let reg = &snap.pve_special_sites;
            assert!(reg.initialized && !reg.edencom_fortress_systems.is_empty() && !reg.edencom_minor_victory_systems.is_empty() && !reg.triglavian_minor_victory_systems.is_empty());
            assert_eq!((reg.incursions.len(), reg.roaming_storms.len()), (3, 8));
            assert!(reg.homefront_sites.contains_key(&hf_sys) && reg.drifter_hives.is_empty() && reg.triglavian_sites.is_empty());
            let inc_staging = reg.incursions.values().next().expect("seeded incursion").staging_solar_system_id;
            assert!(snap.items.values().any(|it| it.location_id == i64::from(inc_staging) && matches!(it.type_id, 3069 | 3493 | 3494)));
            let storm_core = reg.roaming_storms[0].strong_core_systems[0];
            assert!(snap.items.values().any(|it| it.location_id == i64::from(storm_core) && matches!(it.type_id, 47378..=47392)));
            let core_anoms = snap.cosmic_anomalies.get(&storm_core).expect("core anomalies");
            assert!(core_anoms.iter().any(|a| a.anomaly_id.starts_with("DNG-9042-")) && core_anoms.iter().any(|a| a.anomaly_id.starts_with("DNG-9043-")));
            storm_core
        })
    };
    let storm_core = assert_globals_and_beacons(&ctx);
    assert!(ctx.systems.get_handle(storm_core).is_none());
    let ep_boot = db_ep(&ctx);
    crate::router::startup_seeds::seed_special_site_globals_if_needed(&ctx);
    assert_eq!(db_ep(&ctx), ep_boot, "re-running seed_special_site_globals_if_needed performs 0 writes");
    assert!(ctx.systems.get_handle(hf_sys).is_none() && ctx.systems.get_handle(storm_core).is_none());

    // Partial/upgraded DB recovery: static list present, initialized=false & globals cleared.
    ctx.db.with_mut_snapshot(|snap| {
        snap.pve_special_sites.initialized = false;
        snap.pve_special_sites.incursions.clear();
        snap.pve_special_sites.roaming_storms.clear();
        snap.pve_special_sites.homefront_sites.clear();
        snap.items.retain(|_, it| !matches!(it.type_id, 3069 | 3493 | 3494 | 47378..=47392));
        for anoms in snap.cosmic_anomalies.values_mut() {
            anoms.retain(|a| !a.anomaly_id.starts_with("DNG-9042-") && !a.anomaly_id.starts_with("DNG-9043-"));
        }
    });
    crate::router::startup_seeds::seed_special_site_globals_if_needed(&ctx);
    let recovered_core = assert_globals_and_beacons(&ctx);
    assert!(ctx.systems.get_handle(hf_sys).is_none() && ctx.systems.get_handle(recovered_core).is_none());
    let ep_rec = db_ep(&ctx);
    crate::router::startup_seeds::seed_special_site_globals_if_needed(&ctx);
    assert_eq!(db_ep(&ctx), ep_rec);

    // (b) Homefront warp + outer beacon/gate + activate_homefront_acceleration_gate
    let (hf_char_id, hf_sess, hf_ship_id, hf_handle) = {
        let s = provision_space_gm_session(&ctx, "hf_prod_pilot", 90_990_001, hf_sys);
        let sid = s.ship_id.expect("hf ship_id");
        ctx.db.with_mut_snapshot(|snap| { snap.items.get_mut(&sid).expect("hf ship item").type_id = 587; });
        (90_990_001_i64, s, sid, ctx.systems.get_or_spawn(hf_sys))
    };
    let hf_inst_id = ctx.db.with_snapshot(|snap| {
        snap.pve_special_sites.homefront_sites.get(&hf_sys).and_then(|s| s.first()).expect("hf site").instance_id
    });
    crate::services::pve_special_sites::on_warp_to_homefront_site(&ctx, hf_sys, hf_inst_id).await;
    let (beacon_id, gate_id) = ctx.db.with_snapshot(|snap| {
        let rt = snap.dungeon_runtime.homefront_runtimes.get(&hf_inst_id).expect("homefront runtime");
        (rt.outer_beacon_ball_id, rt.outer_gate_ball_id)
    });
    assert!(hf_handle.get_ball_snapshot(beacon_id).await.ok().flatten().is_some());
    let (_, gate_ball) = hf_handle.get_ball_snapshot(gate_id).await.ok().flatten().expect("hf outer gate");
    let _ = hf_handle.spawn_ball_with_combat(
        test_ship_ball(hf_ship_id, gate_ball.position + glam::DVec3::new(100.0, 0.0, 0.0), eve_destiny::MovementMode::Stop),
        ctx.build_ship_combat_state(hf_char_id, hf_ship_id, 587),
    ).await;
    let hf_elig = crate::services::pve_homefront_sites::activate_homefront_acceleration_gate(&ctx, &hf_sess, hf_inst_id)
        .await.expect("Homefront gate admits T1 Frigate");
    assert_eq!(hf_elig.ship_type_id, 587);
    let (_, moved_ship) = hf_handle.get_ball_snapshot(hf_ship_id).await.ok().flatten().expect("ship in ballpark");
    assert!(moved_ship.position.distance(gate_ball.position) > 10_000.0);

    // (c) Incursion ActivateAccelerationGate + clock progression
    let (inc_cid, inc_sys, inc_site_id, first_inc_npc_ball) = read_pve_special_reg(&ctx, |reg| {
        let (&cid, inc) = reg.incursions.iter().next().expect("seeded incursion");
        let site = inc.sites.iter().find(|s| !s.locked_until_low_influence && s.solar_system_id != hf_sys).expect("unlocked site");
        let first_ball = site.escort_spawns.first().map(|e| e.npc_ball_id).unwrap_or(site.boss_npc_ball_id);
        (cid, site.solar_system_id, site.site_id.clone(), first_ball)
    });
    assert!(ctx.systems.get_handle(inc_sys).is_none());
    let inc_char_id: i64 = 90_990_002;
    let (mut inc_sess, _inc_ship_id, inc_handle) = spawn_ship_and_subscribe(&ctx, "inc_prod_pilot", inc_char_id, inc_sys).await;
    let kw = HashMap::new();
    let inc_gate_err = crate::services::pve_exploration::handle_pve_exploration(
        &ctx, &mut inc_sess, "keeper", "ActivateAccelerationGate", &[PyRep::String(inc_site_id.clone())], &kw,
    ).await.expect("handled").expect_err("active INC-* gate rejects while NPCs live");
    assert_eq!(inc_gate_err.code, "IncursionSiteNpcsRemaining");
    assert!(inc_handle.get_ball_snapshot(first_inc_npc_ball).await.ok().flatten().is_some());

    for _ in 0..64 {
        let Some(esc_bid) = read_pve_special_reg(&ctx, |reg| {
            reg.incursions[&inc_cid].sites.iter().find(|s| s.site_id == inc_site_id)
                .and_then(|s| s.escort_spawns.iter().find(|e| !e.destroyed)).map(|e| e.npc_ball_id)
        }) else { break };
        let _ = inc_handle.remove_ball(esc_bid).await;
        let _ = crate::services::pve_incursion_sites::on_incursion_boss_destroyed(&ctx, inc_sys, esc_bid, Some(inc_char_id)).await;
    }
    let boss_bid = read_pve_special_reg(&ctx, |reg| {
        reg.incursions[&inc_cid].sites.iter().find(|s| s.site_id == inc_site_id).expect("incursion site").boss_npc_ball_id
    });
    let _ = inc_handle.remove_ball(boss_bid).await;
    let inc_comp = crate::services::pve_incursion_sites::on_incursion_boss_destroyed(&ctx, inc_sys, boss_bid, Some(inc_char_id))
        .await.expect("site completion").expect("site completion succeeds");
    assert!(inc_comp.influence < 1.0);

    let read_storms = || -> Vec<(u32, SolarSystemId, u32)> {
        read_pve_special_reg(&ctx, |reg| reg.roaming_storms.iter().map(|s| (s.storm_id, s.center_solar_system_id, s.step_count)).collect())
    };
    let storms_before = read_storms();
    assert_eq!(storms_before.len(), 8);

    crate::services::pve_special_sites::advance_pve_special_clock(&ctx, 3_600);
    assert!(read_pve_special_reg(&ctx, |reg| reg.incursions[&inc_cid].influence) > inc_comp.influence);

    // (d) Metaliminal Storm movement across null-sec stargate graph
    crate::services::pve_special_sites::advance_pve_special_clock(&ctx, crate::services::pve_metaliminal_storms::STORM_MOVE_MAX_SECS);
    let moved_count = read_storms().iter().zip(&storms_before).filter(|(a, b)| a.2 > b.2 && a.1 != b.1).count();
    assert!(moved_count >= 4, "expected >=4 moved storms, got {moved_count}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rehydrated_pirate_guards_stay_navigable_stop_and_probe_sites_stay_grid_local() {
    let (t0, null_sys) = (1_776_700_000_u64, 30_002_904_u32);
    let ctx = new_ctx(t0);
    let h1 = ctx.systems.wake_for_session_arrival_async(null_sys, SessionArrivalWakeReason::LoginInSpace).await.expect("wake");
    let sub1 = h1.event_tx.subscribe();
    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(t0 + 1), Ok(1));

    let (ded_gate_id, dsg_inst_id, can_ids, npc_ids) = crate::services::pve_exploration::read_pve_exploration_reg(&ctx, |reg| {
        let sites = &reg.sites_by_system[&null_sys];
        let ded_g = sites.iter().find(|s| s.site_category == "DED").and_then(|s| s.gate_ball_id).expect("DED gate");
        let dsg_i = sites.iter().find(|s| s.site_category == "Deadspace").and_then(|s| s.expedition_instance_id).expect("DSG inst");
        let cans: Vec<i64> = sites.iter().flat_map(|s| s.hackable_can_ids.iter().copied()).collect();
        let npcs: Vec<i64> = sites.iter().filter(|s| s.wormhole_class.is_none()).flat_map(|s| s.active_npc_ball_ids.iter().copied()).collect();
        (ded_g, dsg_i, cans, npcs)
    });
    assert!(!can_ids.is_empty() && !npc_ids.is_empty());
    let (dsg_gate_ids, dsg_obj_ids): (Vec<i64>, Vec<i64>) = ctx.db.with_snapshot(|snap| {
        let inst = &snap.dungeon_runtime.instances[&dsg_inst_id];
        let mut gids: Vec<i64> = inst.entry_gate_ball_id.into_iter().collect();
        let mut oids = Vec::new();
        for r in &inst.rooms {
            if r.spawned {
                gids.extend(r.gate_links.iter().filter_map(|g| g.spawned.then_some(g.gate_ball_id).flatten()));
                gids.extend(r.gate_ball_id);
                oids.extend(
                    r.objects
                        .iter()
                        .filter(|o| {
                            o.spawned
                                && !o.destroyed
                                && o.ball_id > 0
                                && !crate::services::pve_dungeon_runtime_hooks::is_dungeon_asteroid_obj(o)
                        })
                        .map(|o| o.ball_id),
                );
            }
        }
        (gids, oids)
    });
    let rehydrated_can_id = can_ids[0];
    ctx.db.with_mut_snapshot(|snap| {
        snap.item_positions.insert(rehydrated_can_id, [1_000_000.0, 0.0, 0.0]);
    });
    wait_ball(&h1, ded_gate_id).await;
    drop(sub1);
    assert!(ctx.systems.stop_system(null_sys).await);

    let h2 = ctx.systems.wake_for_session_arrival_async(null_sys, SessionArrivalWakeReason::Jump).await.expect("rewake");
    assert_eq!(h2.dynamic_ball_count.load(Ordering::Relaxed), 0, "idle Stop site entities keep empty system hibernatable");

    let pirate_npc = npc_ids[0];
    let prop_ids: Vec<i64> = [ded_gate_id, rehydrated_can_id].into_iter().chain(dsg_gate_ids).chain(dsg_obj_ids).collect();
    let remote_obs = 900_777_001_i64;
    let target_id = 900_777_002_i64;
    let (all_stop, pirate_nav_ok, remote_sees_hidden) = h2.test_with_ballpark_mut_async(move |bp| {
        bp.add_ball(test_ship_ball(remote_obs, glam::DVec3::new(5.0e11, 0.0, 0.0), eve_destiny::MovementMode::Stop));
        let all_ok = prop_ids.iter().chain([pirate_npc].iter()).all(|id| {
            bp.balls.get(id).is_some_and(|b| b.mode == eve_destiny::MovementMode::Stop) && !bp.is_static_ball(*id)
        });
        let npc_ball = &bp.balls[&pirate_npc];
        assert!(npc_ball.max_velocity > 0.0, "pirate NPC max_velocity must stay > 0");
        let npc_pos = npc_ball.position;
        bp.add_ball(test_ship_ball(target_id, npc_pos + glam::DVec3::new(5_000.0, 0.0, 0.0), eve_destiny::MovementMode::Stop));
        let nav_ok = bp.goto_point(pirate_npc, npc_pos + glam::DVec3::new(10_000.0, 0.0, 0.0)).is_ok()
            && bp.set_mode(pirate_npc, eve_destiny::MovementMode::Orbit { target_id, range: 5_000.0 }).is_ok();
        let vis: Vec<i64> = bp.visible_balls_for_observer(remote_obs).into_iter().map(|b| b.id).collect();
        let leaked = prop_ids.iter().chain([pirate_npc].iter()).any(|id| vis.contains(id));
        (all_ok, nav_ok, leaked)
    }).await;
    assert!(all_stop, "all probe gates, DSG props, hackable cans, and pirate NPCs must use non-static MovementMode::Stop");
    assert!(pirate_nav_ok, "rehydrated pirate NPC must navigate via goto_point and Orbit without StructureCannotNavigate");
    assert!(!remote_sees_hidden, "unscanned exploration gates, cans, DSG objects, and NPCs must stay grid-local");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startup_metaliminal_storm_core_anomaly_does_not_suppress_live_mining_seeding() {
    let t0 = 1_775_100_000_u64;
    let ctx = new_ctx(t0);
    crate::router::startup_seeds::seed_special_site_globals_if_needed(&ctx);

    let storm_core = ctx.db.with_snapshot(|snap| snap.pve_special_sites.roaming_storms[0].strong_core_systems[0]);
    ctx.db.with_snapshot(|snap| {
        assert!(snap.cosmic_anomalies.get(&storm_core).is_some_and(|l| l.iter().any(|a| a.anomaly_id.starts_with("DNG-9042-") && a.anomaly_type == "OreAnomaly")));
        assert!(!snap.asteroids.values().any(|a| a.solar_system_id == storm_core && a.belt_id == 0));
        assert!(!snap.mining_and_ess_state.phased_asteroid_fields.contains_key(&storm_core));
    });

    let (_sess, _ship_id, h) = spawn_ship_and_subscribe(&ctx, "storm_miner", 90_777_101, storm_core).await;
    ctx.set_mechanic_rng_seed(Some(2));
    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(t0 + 1), Ok(1));

    let (has_normal_ore_anom, has_ore_or_gas_sig, has_phased, first_ast) = ctx.db.with_snapshot(|snap| (
        snap.cosmic_anomalies.get(&storm_core).is_some_and(|l| l.iter().any(|a| a.anomaly_type == "OreAnomaly" && !a.anomaly_id.starts_with("DNG-9042-"))),
        snap.cosmic_signatures.get(&storm_core).is_some_and(|l| l.iter().any(|s| matches!(s.sig_group.as_str(), "OreAnomaly" | "Ore" | "Gas"))),
        snap.mining_and_ess_state.phased_asteroid_fields.contains_key(&storm_core),
        snap.asteroids.values().find(|a| a.solar_system_id == storm_core && a.belt_id == 0 && a.quantity > 0).map(|a| a.asteroid_id),
    ));
    assert!(has_normal_ore_anom, "storm core system {storm_core} must still seed regular OreAnomaly");
    assert!(has_ore_or_gas_sig, "storm core system {storm_core} must still seed Ore/Gas signatures");
    assert!(has_phased, "storm core system {storm_core} must still seed Phased Asteroid Field");
    let ast_id = first_ast.expect("storm core system must seed mining asteroids");
    wait_ball(&h, ast_id).await;
}

#[tokio::test]
async fn phs_phased_signature_does_not_suppress_scan_mgr_or_wormhole_seeding() {
    let ctx = new_ctx(1_775_100_100);
    let mut cands: Vec<SolarSystemId> = ctx
        .sde
        .solar_systems
        .iter()
        .filter(|(&sid, s)| sid < 31_000_000 && s.security_status < 0.45 && s.region_id != 10_000_070)
        .map(|(&sid, _)| sid)
        .collect();
    cands.sort_unstable();
    let sys_id = cands[0];
    assert!(crate::services::space_destiny::space_docking_cloaking::is_non_scan_mgr_signature("PHS-42", sys_id));
    assert!(crate::services::mining_phased_autotarget::spawn_phased_asteroid_field(
        &ctx, sys_id, "PHS-42", 90_777_201, 50_000, (10_000.0, 0.0, 0.0),
    ).is_some());
    let (sigs, _) = crate::services::space_destiny::ensure_system_signatures_and_anomalies(&ctx, sys_id).await;
    assert!(sigs.iter().any(|s| s.signature_id == "PHS-42"));
    assert!(sigs.iter().any(|s| s.signature_id != "PHS-42"
        && !crate::services::space_destiny::space_docking_cloaking::is_non_scan_mgr_signature(&s.signature_id, sys_id)));
}

struct PausedPublishingProvider {
    name: &'static str,
    target_sys: SolarSystemId,
    ball_id: i64,
    sde: Arc<SdeRegistry>,
    entered_tx: std::sync::Mutex<Option<std::sync::mpsc::SyncSender<()>>>,
    release_rx: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    seeded: Arc<AtomicBool>,
}

impl crate::system_actor::SystemContentProvider for PausedPublishingProvider {
    fn name(&self) -> &'static str { self.name }
    fn seed(&self, ctx: &mut crate::system_actor::SystemContentSeedContext<'_>) -> Result<(), String> {
        if ctx.solar_system_id != self.target_sys { return Ok(()); }
        let (ball_id, sde, seeded) = (self.ball_id, Arc::clone(&self.sde), Arc::clone(&self.seeded));
        let (etx, rrx) = (self.entered_tx.lock().unwrap().take(), self.release_rx.lock().unwrap().take());
        ctx.stage_post_commit_with_handle(move |handle, _reg| {
            let ball = test_ship_ball(ball_id, glam::DVec3::new(12_345.0, 0.0, 0.0), eve_destiny::MovementMode::Stop);
            handle.try_spawn_ball_with_meta(ball, eve_destiny::CombatState::default(), build_default_slim_meta_from_sde(&sde, 587));
            seeded.store(true, Ordering::Release);
            if let Some(tx) = etx { let _ = tx.send(()); }
            if let Some(rx) = rrx { let _ = rx.recv_timeout(std::time::Duration::from_secs(5)); }
        });
        Ok(())
    }
}

fn spawn_paused_wake(
    reg: &Arc<SystemRegistry>,
    name: &'static str,
    sys_id: SolarSystemId,
    ball_id: i64,
    sde: &Arc<SdeRegistry>,
    paused: bool,
) -> (Option<std::sync::mpsc::Receiver<()>>, Option<std::sync::mpsc::SyncSender<()>>, Arc<AtomicBool>) {
    let seeded = Arc::new(AtomicBool::new(false));
    let (etx, erx, rtx, rrx) = if paused {
        let ((et, er), (rt, rr)) = (std::sync::mpsc::sync_channel(1), std::sync::mpsc::sync_channel(1));
        (Some(et), Some(er), Some(rt), Some(rr))
    } else {
        (None, None, None, None)
    };
    reg.register_content_provider(Arc::new(PausedPublishingProvider {
        name, target_sys: sys_id, ball_id, sde: Arc::clone(sde),
        entered_tx: std::sync::Mutex::new(etx), release_rx: std::sync::Mutex::new(rrx), seeded: Arc::clone(&seeded),
    })).expect("register provider");
    (erx, rtx, seeded)
}

async fn enter_paused_publishing(
    reg: &Arc<SystemRegistry>,
    name: &'static str,
    sys_id: SolarSystemId,
    ball_id: i64,
    sde: &Arc<SdeRegistry>,
) -> (tokio::task::JoinHandle<Result<crate::system_actor::SystemHandle, SystemActivationError>>, std::sync::mpsc::SyncSender<()>) {
    let (erx, rtx, _) = spawn_paused_wake(reg, name, sys_id, ball_id, sde, true);
    let r = Arc::clone(reg);
    let owner = tokio::task::spawn_blocking(move || r.wake_for_session_arrival(sys_id, SessionArrivalWakeReason::LoginInSpace));
    tokio::task::spawn_blocking(move || erx.unwrap().recv_timeout(std::time::Duration::from_secs(5)).unwrap()).await.unwrap();
    (owner, rtx.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn publishing_slot_gates_readers_waiters_and_stop_until_post_commit_flushes() {
    let ctx = new_ctx(1_775_100_200);
    let (sys_a, ball_a) = (30_000_142_u32, 90_777_301_i64);
    let (owner_a, rel_a) = enter_paused_publishing(&ctx.systems, "pub_gate_a", sys_a, ball_a, &ctx.sde).await;
    assert!(ctx.systems.get_handle(sys_a).is_none());
    assert_eq!(ctx.systems.system_lifecycle_state(sys_a), SystemLifecycleState::Loading);
    assert!(!ctx.systems.active_system_handles().iter().any(|(id, _)| *id == sys_a));

    let async_w = tokio::spawn({ let r = Arc::clone(&ctx.systems); async move { r.wake_for_session_arrival_async(sys_a, SessionArrivalWakeReason::Jump).await } });
    let off_w = std::thread::spawn({ let r = Arc::clone(&ctx.systems); move || r.wake_for_session_arrival(sys_a, SessionArrivalWakeReason::Undock) });
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert!(!async_w.is_finished() && !off_w.is_finished());

    rel_a.send(()).unwrap();
    for h in [owner_a.await.unwrap().unwrap(), async_w.await.unwrap().unwrap(), off_w.join().unwrap().unwrap()] {
        assert!(h.view().balls.contains_key(&ball_a));
    }

    let (sys_b, ball_b) = (30_002_187_u32, 90_777_302_i64);
    let (owner_b, rel_b) = enter_paused_publishing(&ctx.systems, "pub_gate_b", sys_b, ball_b, &ctx.sde).await;
    let stop_t = tokio::spawn({ let r = Arc::clone(&ctx.systems); async move { r.stop_system(sys_b).await } });
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert!(!stop_t.is_finished());

    rel_b.send(()).unwrap();
    assert!(owner_b.await.unwrap().is_ok() && stop_t.await.unwrap());
    assert_eq!(ctx.systems.system_lifecycle_state(sys_b), SystemLifecycleState::Cold);
    assert!(ctx.systems.get_handle(sys_b).is_none());
}

#[tokio::test]
async fn with_handle_post_commit_flushes_on_current_thread_runtime() {
    let ctx = new_ctx(1_775_100_300);
    let (_, _, flag_sync) = spawn_paused_wake(&ctx.systems, "ct_sync", 30_000_142, 90_777_401, &ctx.sde, false);
    let h_sync = ctx.systems.wake_for_session_arrival(30_000_142, SessionArrivalWakeReason::LoginInSpace).unwrap();
    assert!(flag_sync.load(Ordering::Acquire) && h_sync.view().balls.contains_key(&90_777_401));

    let (_, _, flag_async) = spawn_paused_wake(&ctx.systems, "ct_async", 30_002_187, 90_777_402, &ctx.sde, false);
    let h_async = ctx.systems.wake_for_session_arrival_async(30_002_187, SessionArrivalWakeReason::Jump).await.unwrap();
    assert!(flag_async.load(Ordering::Acquire) && h_async.view().balls.contains_key(&90_777_402));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dsg_dungeon_asteroids_seed_mineable_and_rehydrate_skipping_depleted() {
    let t0 = 1_775_100_400_u64;
    let mut sde = (*shared_sde()).clone();
    sde.dungeon_asteroids.insert(98, vec![eve_sde::DungeonAsteroidEntry { room_id: 1, type_id: 1230, asteroid_count: 2 }]);
    let ctx = ServerContext::with_sde_and_repository(Arc::new(sde), Arc::new(WorldRepository::new_empty()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(t0)));

    let sys_id = 30_000_142_u32;
    let (sess, _ship_id, h1) = spawn_ship_and_subscribe(&ctx, "dsg_ast", 90_777_501, sys_id).await;
    assert_eq!(ctx.systems.run_content_maintenance_for_active_systems(t0 + 1), Ok(1));

    let ast_ids: Vec<i64> = ctx.db.with_snapshot(|snap| {
        let inst = snap.dungeon_runtime.instances.values()
            .find(|i| i.solar_system_id == sys_id && i.dungeon_id == 98)
            .expect("DSG dungeon 98 persisted");
        let ids: Vec<i64> = inst.rooms[0].objects.iter().filter(|o| o.is_asteroid).map(|o| o.ball_id).collect();
        assert_eq!(ids.len(), 2, "expected 2 DSG dungeon asteroids");
        for &aid in &ids {
            let rec = snap.asteroids.get(&aid).expect("AsteroidRecord persisted in snap.asteroids");
            assert!(rec.quantity > 0 && rec.type_id == 1230);
        }
        ids
    });
    for &aid in &ast_ids {
        wait_ball(&h1, aid).await;
        assert!(h1.get_asteroid_state(aid).await.ok().flatten().is_some_and(|a| a.remaining_units > 0));
    }

    ctx.db.with_mut_snapshot(|snap| {
        snap.asteroids.get_mut(&ast_ids[0]).unwrap().quantity = 0;
        snap.asteroids.get_mut(&ast_ids[1]).unwrap().quantity = 400;
    });
    drop((sess, h1));
    assert!(ctx.systems.stop_system(sys_id).await);

    let h2 = ctx.systems.wake_for_session_arrival_async(sys_id, SessionArrivalWakeReason::LoginInSpace).await.unwrap();
    let v2 = h2.view();
    assert!(!v2.balls.contains_key(&ast_ids[0]) && !v2.asteroids.contains_key(&ast_ids[0]));
    assert!(v2.balls.contains_key(&ast_ids[1]));
    assert_eq!(v2.asteroids.get(&ast_ids[1]).map(|a| a.remaining_units), Some(400));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn world_sim_dispatch_and_system_actor_persistence_hooks_wire_and_execute_end_to_end() {
    use crate::router::dispatch::{
        ensure_zarzakh_patrols_and_gate_guns_via_hook, try_dispatch_world_sim_hooks,
    };
    use crate::services::combat_crimewatch::extended_npcs_in_system;
    use crate::system_actor::{
        populate_persisted_space_objects_with_warps_via_hook, try_system_actor_persistence_hooks,
        ActorWarpState,
    };
    use eve_db::{PersistedSpaceObjectMeta, UpwellStructureRecord};
    use eve_destiny::Ballpark;

    const ZARZAKH_SYS: u32 = 30_100_000;
    const HYDRATE_SYS: u32 = 30_000_144;
    let t0 = 1_775_200_000_u64;

    // 1. Fresh bare SdeRegistry without ServerContext wiring has neither hook and falls back cleanly.
    let bare_sde = Arc::new(SdeRegistry::default());
    assert!(try_dispatch_world_sim_hooks(&bare_sde).is_none());
    assert!(try_system_actor_persistence_hooks(&bare_sde).is_none());
    let bare_db = Arc::new(WorldRepository::new_empty());
    let bare_struct_id = 998_300_000_i64;
    bare_db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            bare_struct_id,
            UpwellStructureRecord {
                structure_id: bare_struct_id,
                type_id: 35_832,
                owner_corp_id: 1_000_170,
                solar_system_id: HYDRATE_SYS,
                name: "BareFallbackCitadel".into(),
                position: [1_000.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                fuel_blocks: 100,
                quantum_core_installed: true,
                ..Default::default()
            },
        );
    });
    let mut bare_bp = Ballpark::new(HYDRATE_SYS);
    let mut bare_warps = ActorWarpState::default();
    let bare_pending = populate_persisted_space_objects_with_warps_via_hook(
        &mut bare_bp,
        HYDRATE_SYS,
        &bare_sde,
        &bare_db,
        &mut bare_warps,
    );
    assert!(bare_pending.is_empty());
    assert!(!bare_bp.balls.contains_key(&bare_struct_id));

    // 2. ServerContext installs both hooks automatically via register_default_pve_content_providers,
    //    and re-running registration is idempotent.
    let db = Arc::new(WorldRepository::with_demo_seed());
    let ctx = ServerContext::with_repository(db);
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(t0)));
    assert!(try_dispatch_world_sim_hooks(&ctx.sde).is_some());
    assert!(try_system_actor_persistence_hooks(&ctx.sde).is_some());
    register_default_pve_content_providers(
        &ctx.systems,
        Arc::clone(&ctx.sde),
        Arc::clone(&ctx.db),
        Arc::clone(&ctx.mechanic_rng),
    )
    .expect("idempotent re-registration succeeds");
    assert!(try_dispatch_world_sim_hooks(&ctx.sde).is_some());
    assert!(try_system_actor_persistence_hooks(&ctx.sde).is_some());

    // 3. Hook 1 (router/dispatch.rs): cold Zarzakh stays cold, while live MachoBindObject("beyonce")
    //    spawns Zarzakh gate guns and patrols through DispatchWorldSimHooks.
    assert!(ctx.systems.get_handle(ZARZAKH_SYS).is_none());
    ensure_zarzakh_patrols_and_gate_guns_via_hook(&ctx, ZARZAKH_SYS).await;
    assert!(ctx.systems.get_handle(ZARZAKH_SYS).is_none());

    let char_id = 90_000_001_i64;
    let ship_id = ctx.db.with_snapshot(|snap| snap.characters[&char_id].active_ship_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = ZARZAKH_SYS;
            ch.station_id = None;
            ch.structure_id = None;
        }
        if let Some(ship) = snap.items.get_mut(&ship_id) {
            ship.location_id = i64::from(ZARZAKH_SYS);
            ship.flag = InventoryFlag::None;
        }
    });
    let zarzakh_handle = ctx.systems.get_or_spawn(ZARZAKH_SYS);
    assert!(
        extended_npcs_in_system(&ctx, ZARZAKH_SYS)
            .iter()
            .all(|n| !matches!(n.archetype.as_str(), "ZarzakhGateGun" | "ZarzakhPatrol")),
        "expected no Zarzakh gate guns/patrols before beyonce bind"
    );
    let mut sess = SessionState::new(7_701);
    sess.user_id = Some(1001);
    sess.character_id = Some(char_id);
    sess.ship_id = Some(ship_id);
    sess.solar_system_id = Some(ZARZAKH_SYS);
    sess.role = service_roles::ROLE_PLAYER_DEFAULT;
    ctx.dispatch_rpc(
        &mut sess,
        "beyonce",
        None,
        "MachoBindObject",
        &[PyRep::Integer(i64::from(ZARZAKH_SYS)), PyRep::None],
        &HashMap::new(),
        None,
    )
    .await
    .expect("beyonce MachoBindObject in Zarzakh must succeed");
    let zarzakh_npcs = extended_npcs_in_system(&ctx, ZARZAKH_SYS);
    let zarzakh_balls = zarzakh_handle.view();
    assert!(
        zarzakh_npcs
            .iter()
            .any(|n| n.archetype == "ZarzakhGateGun" && zarzakh_balls.balls.contains_key(&n.ball_id)),
        "dispatch beyonce bind hook must spawn ZarzakhGateGun in live Zarzakh"
    );
    assert!(
        zarzakh_npcs
            .iter()
            .any(|n| n.archetype == "ZarzakhPatrol" && zarzakh_balls.balls.contains_key(&n.ball_id)),
        "dispatch beyonce bind hook must spawn ZarzakhPatrol in live Zarzakh"
    );

    // 4. Hook 2 (system_actor.rs): get_or_spawn hydrates persisted space objects and pending
    //    anchoring disruptors through SystemActorPersistenceHooks.
    let mwd_type_id = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 361)
        .map(|t| t.type_id)
        .expect("mobile warp disruptor type (group 361) in canonical SDE");
    let struct_id = 998_300_101_i64;
    let mwd_id = 998_300_102_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35_832,
                owner_corp_id: 1_000_170,
                solar_system_id: HYDRATE_SYS,
                name: "HookHydratedCitadel".into(),
                position: [15_000.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                fuel_blocks: 100,
                quantum_core_installed: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mwd_id,
            InventoryItemRecord {
                item_id: mwd_id,
                type_id: mwd_type_id,
                owner_id: char_id,
                location_id: i64::from(HYDRATE_SYS),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                dynamic_attributes: Default::default(),
                source_mutaplasmid_id: None,
                insured_payout_isk: 0.0,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
            },
        );
        snap.item_positions.insert(mwd_id, [25_000.0, 0.0, 0.0]);
        snap.sp6_lifecycle.space_object_meta.insert(
            mwd_id,
            PersistedSpaceObjectMeta {
                anchor_start_unix: Some(t0),
                anchoring_delay_secs: 120.0,
                anchor_completed: false,
                bubble_radius_m: Some(20_000.0),
                ..Default::default()
            },
        );
    });
    let hydrated_handle = ctx.systems.get_or_spawn(HYDRATE_SYS);
    let hydrated_view = hydrated_handle.view();
    assert!(
        hydrated_view.balls.contains_key(&struct_id),
        "system_actor persistence hook must restore persisted Upwell structure ball"
    );
    assert!(
        hydrated_view.balls.contains_key(&mwd_id),
        "system_actor persistence hook must restore persisted anchoring warp disruptor ball"
    );
    assert_eq!(
        hydrated_view.pending_anchoring_disruptor_count, 1,
        "system_actor persistence hook must wire returned PendingAnchoringDisruptor into actor state"
    );
}




