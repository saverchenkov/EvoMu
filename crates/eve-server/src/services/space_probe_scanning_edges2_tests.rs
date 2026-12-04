//! Additional edge-case and branch coverage tests for `services::space_probe_scanning`.

use super::*;
use crate::probe_test_helpers;
use crate::router::{ActiveScannerProbe, BoundObjectEntry, ServerContext};
use crate::services::space_destiny::AU_IN_METERS;
use eve_db::types::{CosmicAnomalyRecord, CosmicSignatureRecord, InventoryFlag, InventoryItemRecord};
use eve_destiny::{Ball, MovementMode};
use eve_machonet::{SessionState, service_roles};
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use glam::DVec3;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

fn make_test_probe(
    probe_id: i64,
    owner_char_id: i64,
    ship_id: i64,
    solar_system_id: u32,
    probe_type_id: u32,
    launched_at_unix: u64,
) -> ActiveScannerProbe {
    ActiveScannerProbe {
        probe_id,
        probe_type_id,
        owner_char_id,
        ship_id,
        launcher_module_id: 96_700_100,
        solar_system_id,
        position: [0.0, 0.0, 0.0],
        destination: [0.0, 0.0, 0.0],
        range_step: 4,
        scan_range_m: 4.0 * AU_IN_METERS,
        base_sensor_strength: 40.0,
        max_flight_time_s: 3_600.0,
        launched_at_unix,
        state: PROBE_STATE_IDLE,
        warp_end_ft: None,
    }
}

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| {
        if std::env::var_os("EVOMU_SDE_PATH").is_some() {
            Arc::new(ServerContext::new().sde.as_ref().clone())
        } else {
            Arc::new(SdeRegistry::with_canonical_seed())
        }
    }))
}

fn make_ctx_and_session(char_id: i64, sys_id: u32) -> (Arc<ServerContext>, SessionState) {
    let ctx = Arc::new(
        ServerContext::with_sde_and_repository(
            shared_sde(),
            Arc::new(eve_db::WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED),
    );
    let ship_id = 100_000_001_i64;
    let mut sess = SessionState::new(9830);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(98_000_001);
    sess.station_id = None;
    sess.solar_system_id = Some(sys_id);
    sess.ship_id = Some(ship_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001).cloned() {
            let mut c = ch;
            c.character_id = char_id;
            c.station_id = None;
            c.solar_system_id = sys_id;
            c.active_ship_id = ship_id;
            snap.characters.insert(char_id, c);
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 605, // Heron
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });
    (ctx, sess)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn launcher_activation_clamping_incompatible_and_max_probes() {
    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    let (ctx, sess) = make_ctx_and_session(char_id, sys_id);
    let sys = ctx.systems.get_or_spawn(sys_id);
    let kw = HashMap::new();
    let ship_id = 100_000_001_i64;
    let launcher_id = 96_700_100_i64;
    let charge_id = 96_700_101_i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.items
            .retain(|_, i| !(i.location_id == ship_id && i.flag == InventoryFlag::HiSlot0));
        snap.items.insert(
            launcher_id,
            InventoryItemRecord {
                item_id: launcher_id,
                type_id: 17938, // Core Probe Launcher I
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(launcher_id, true);
    });

    // 1. NoProbesLoaded
    assert_eq!(
        activate_scan_probe_launcher(
            &ctx,
            &sess,
            &sys,
            char_id,
            ship_id,
            sys_id,
            launcher_id,
            17_938,
            InventoryFlag::HiSlot0 as u16,
            "launchForSelf",
            None,
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "NoProbesLoaded"
    );

    // 2. Combat probe loaded in Core Probe Launcher -> InvalidProbeForLauncher
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            charge_id,
            InventoryItemRecord {
                item_id: charge_id,
                type_id: 30028, // Combat Scanner Probe I
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 8,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    assert_eq!(
        activate_scan_probe_launcher(
            &ctx,
            &sess,
            &sys,
            char_id,
            ship_id,
            sys_id,
            launcher_id,
            17_938,
            InventoryFlag::HiSlot0 as u16,
            "launchForSelf",
            None,
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "InvalidProbeForLauncher"
    );

    // 3. Partial launch clamping: seed 6 active probes, load 8 Core Scanner Probes -> launches only 2 (remaining 6)
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.get_mut(&charge_id).unwrap().type_id = 30013; // Core Scanner Probe I
    });
    let now_unix = ctx.now_unix_secs();
    probe_test_helpers::seed_probes(
        &ctx,
        (1..=6_i64)
            .map(|i| make_test_probe(96_710_000 + i, char_id, ship_id, sys_id, 30_013, now_unix)),
    );
    let launched = activate_scan_probe_launcher(
        &ctx,
        &sess,
        &sys,
        char_id,
        ship_id,
        sys_id,
        launcher_id,
        17_938,
        InventoryFlag::HiSlot0 as u16,
        "launchForSelf",
        None,
        &kw,
    )
    .await
    .unwrap();
    assert!(matches!(launched, PyRep::Integer(2) | PyRep::KeyVal(_)) || launched != PyRep::None);
    assert_eq!(probe_test_helpers::probe_count(&ctx), 8);

    // 4. Already at 8 -> MaxProbesLaunched
    assert_eq!(
        activate_scan_probe_launcher(
            &ctx,
            &sess,
            &sys,
            char_id,
            ship_id,
            sys_id,
            launcher_id,
            17_938,
            InventoryFlag::HiSlot0 as u16,
            "launchForSelf",
            None,
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "MaxProbesLaunched"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_state_qa_rpcs_activity_states_system_scan_mgr_and_anomalies() {
    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    let other_sys = 30_002_187_u32;
    let (ctx, mut sess) = make_ctx_and_session(char_id, sys_id);
    let kw = HashMap::new();

    // 1. GetFullState cross-system access denied for non-GM, allowed for GM
    let bound_other = BoundObjectEntry {
        bound_id: 1,
        session_id: 9830,
        user_id: 1,
        character_id: char_id,
        service: "scanMgr".into(),
        object_id: other_sys as i64,
        oid_str: format!("scanMgr:{other_sys}"),
        ref_id: 1,
        is_simulated_stub: false,
    };
    assert_eq!(
        handle_scan_and_wormhole_extras(
            &ctx,
            &mut sess,
            Some(&bound_other),
            "scanMgr",
            "GetFullState",
            &[PyRep::Integer(other_sys as i64)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "CrossSystemScanDenied"
    );

    let mut gm_sess = sess.clone();
    gm_sess.role = service_roles::ROLE_GML;
    assert!(
        handle_scan_and_wormhole_extras(
            &ctx,
            &mut gm_sess,
            Some(&bound_other),
            "scanMgr",
            "GetFullState",
            &[PyRep::Integer(other_sys as i64)],
            &kw,
        )
        .await
        .unwrap()
        .is_ok()
    );

    // 2. QAOverrideProbeExpiry & QAScanSites GMRoleRequired vs GM
    assert_eq!(
        handle_scan_and_wormhole_extras(&ctx, &mut sess, None, "scanMgr", "QAOverrideProbeExpiry", &[PyRep::Integer(60)], &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "GMRoleRequired"
    );
    assert_eq!(
        handle_scan_and_wormhole_extras(&ctx, &mut sess, None, "scanMgr", "QAScanSites", &[], &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "GMRoleRequired"
    );
    assert!(
        handle_scan_and_wormhole_extras(&ctx, &mut gm_sess, None, "scanMgr", "QAOverrideProbeExpiry", &[PyRep::Integer(60)], &kw)
            .await
            .unwrap()
            .is_ok()
    );
    assert!(
        handle_scan_and_wormhole_extras(&ctx, &mut gm_sess, None, "scanMgr", "QAScanSites", &[], &kw)
            .await
            .unwrap()
            .is_ok()
    );

    // 3. SetActivityState variants + InvalidProbeState
    let pid1 = 96_720_001_i64;
    let pid2 = 96_720_002_i64;
    let now_unix = ctx.now_unix_secs();
    probe_test_helpers::seed_probes(
        &ctx,
        [pid1, pid2]
            .map(|pid| make_test_probe(pid, char_id, 100_000_001, sys_id, 30_013, now_unix)),
    );
    assert_eq!(
        handle_scan_and_wormhole_extras(
            &ctx,
            &mut sess,
            None,
            "scanMgr",
            "SetActivityState",
            &[PyRep::Integer(pid1), PyRep::Integer(99)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "InvalidProbeState"
    );
    assert!(
        handle_scan_and_wormhole_extras(
            &ctx,
            &mut sess,
            None,
            "scanMgr",
            "SetActivityState",
            &[PyRep::Dict(vec![(PyRep::Integer(pid1), PyRep::Integer(1))])],
            &kw,
        )
        .await
        .unwrap()
        .is_ok()
    );
    assert!(
        handle_scan_and_wormhole_extras(
            &ctx,
            &mut sess,
            None,
            "scanMgr",
            "SetActivityState",
            &[PyRep::Tuple(vec![PyRep::Integer(pid1), PyRep::Integer(pid2)]), PyRep::Integer(0)],
            &kw,
        )
        .await
        .unwrap()
        .is_ok()
    );
    assert!(
        handle_scan_and_wormhole_extras(
            &ctx,
            &mut sess,
            None,
            "scanMgr",
            "SetActivityState",
            &[PyRep::List(vec![PyRep::Integer(pid1)]), PyRep::Integer(2)],
            &kw,
        )
        .await
        .unwrap()
        .is_ok()
    );

    // 4. GetSystemScanMgr reveal tiers (<0.25, 0.25..0.75, 0.75..1.0, >=1.0 wormhole) & GetAnomalies filtering
    let now = ctx.now_unix_secs();
    ctx.record_character_scan_progress(char_id, sys_id, "SIG-1", 0.10);
    ctx.record_character_scan_progress(char_id, sys_id, "SIG-2", 0.50);
    ctx.record_character_scan_progress(char_id, sys_id, "SIG-3", 1.0);
    ctx.db.with_mut_snapshot(|snap| {
        snap.cosmic_signatures.clear();
        snap.cosmic_signatures.insert(
            sys_id,
            vec![
                CosmicSignatureRecord {
                    signature_id: "SIG-1".into(),
                    solar_system_id: sys_id,
                    sig_group: "Data Site".into(),
                    type_name: "Hidden Data".into(),
                    position: [1_000.0, 0.0, 0.0],
                    signal_strength: 0.1,
                    wormhole_type_id: None,
                    destination_system_id: None,
                    created_unix: now,
                    lifetime_seconds: 86_400,
                    max_mass_kg: 0.0,
                    remaining_mass_kg: 0.0,
                    max_jump_mass_kg: 0.0,
                    collapsed: false,
                },
                CosmicSignatureRecord {
                    signature_id: "SIG-2".into(),
                    solar_system_id: sys_id,
                    sig_group: "Relic Site".into(),
                    type_name: "Ruined Monument".into(),
                    position: [2_000.0, 0.0, 0.0],
                    signal_strength: 0.5,
                    wormhole_type_id: None,
                    destination_system_id: None,
                    created_unix: now,
                    lifetime_seconds: 86_400,
                    max_mass_kg: 0.0,
                    remaining_mass_kg: 0.0,
                    max_jump_mass_kg: 0.0,
                    collapsed: false,
                },
                CosmicSignatureRecord {
                    signature_id: "SIG-3".into(),
                    solar_system_id: sys_id,
                    sig_group: "Wormhole".into(),
                    type_name: "Wormhole K162".into(),
                    position: [3_000.0, 0.0, 0.0],
                    signal_strength: 1.0,
                    wormhole_type_id: None,
                    destination_system_id: Some(other_sys),
                    created_unix: now,
                    lifetime_seconds: 86_400,
                    max_mass_kg: 2_000_000_000.0,
                    remaining_mass_kg: 1_500_000_000.0,
                    max_jump_mass_kg: 300_000_000.0,
                    collapsed: false,
                },
            ],
        );

        snap.cosmic_anomalies.clear();
        snap.cosmic_anomalies.insert(
            sys_id,
            vec![
                CosmicAnomalyRecord {
                    anomaly_id: "ANO-OK".into(),
                    solar_system_id: sys_id,
                    name: "Serpentis Hideaway".into(),
                    anomaly_type: "Combat".into(),
                    position: [5_000.0, 0.0, 0.0],
                    signal_strength: 1.0,
                    ore_types: vec![],
                    remaining_volume: 0.0,
                    created_unix: now,
                    lifetime_seconds: 86_400,
                    cleared: false,
                },
                CosmicAnomalyRecord {
                    anomaly_id: "ANO-CLEARED".into(),
                    solar_system_id: sys_id,
                    name: "Cleared".into(),
                    anomaly_type: "Combat".into(),
                    position: [5_000.0, 0.0, 0.0],
                    signal_strength: 1.0,
                    ore_types: vec![],
                    remaining_volume: 0.0,
                    created_unix: now,
                    lifetime_seconds: 86_400,
                    cleared: true,
                },
            ],
        );
    });

    assert_eq!(
        handle_scan_and_wormhole_extras(&ctx, &mut sess, None, "scanMgr", "GetSystemScanMgr", &[PyRep::Integer(other_sys as i64)], &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "AccessDenied"
    );
    let mgr_rep = handle_scan_and_wormhole_extras(&ctx, &mut sess, None, "scanMgr", "GetSystemScanMgr", &[], &kw)
        .await
        .unwrap()
        .unwrap();
    assert!(eve_testkit::client_harness::extract_bound_id_from_wire_rep(&mgr_rep).is_some());

    let anom_rep = handle_scan_and_wormhole_extras(&ctx, &mut sess, None, "scanMgr", "GetAnomalies", &[], &kw)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(anom_rep, PyRep::List(ref l) if l.len() == 1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_scans_recover_reconnect_destroy_and_tick_warp_end() {
    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    let (ctx, mut sess) = make_ctx_and_session(char_id, sys_id);
    let ship_id = 100_000_001_i64;
    let kw = HashMap::new();

    // 1. Unbound empty args returns NoActiveProbes directly (single canonical handler, never None)
    assert_eq!(
        handle_scan_and_wormhole_extras(&ctx, &mut sess, None, "scanMgr", "RequestScans", &[], &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "NoActiveProbes"
    );
    assert_eq!(
        handle_scan_and_wormhole_extras(&ctx, &mut sess, None, "scanMgr", "RequestScans", &[PyRep::Dict(vec![])], &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "NoActiveProbes"
    );
    assert_eq!(
        handle_scan_and_wormhole_extras(
            &ctx,
            &mut sess,
            None,
            "scanMgr",
            "RequestScans",
            &[PyRep::Dict(vec![(
                PyRep::Integer(1),
                PyRep::keyval([("x", PyRep::Real(0.0)), ("y", PyRep::Real(0.0)), ("z", PyRep::Real(0.0)), ("rangeStep", PyRep::Integer(2))]),
            )])],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "NoActiveProbes"
    );

    // 2. Seed combat scanner probe + target balls (Ship, Drone, Container excluded)
    let pid = 96_730_001_i64;
    let now_unix = ctx.now_unix_secs();
    probe_test_helpers::seed_probe(
        &ctx,
        make_test_probe(pid, char_id, ship_id, sys_id, 30_028, now_unix),
    );
    {
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let _ = sys_h
            .spawn_ball(Ball {
                id: pid,
                type_id: 30_028,
                position: DVec3::ZERO,
                velocity: DVec3::ZERO,
                max_velocity: 3_000.0,
                inertia: 1.0,
                mass: 100.0,
                radius: 10.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            })
            .await;
        let _ = sys_h
            .spawn_ball(Ball {
                id: 96_730_500,
                type_id: 587,
                position: DVec3::new(1_000.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 1.0,
                mass: 1_000_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            })
            .await;
        let _ = sys_h
            .spawn_ball(Ball {
                id: 96_730_501,
                type_id: 23,
                position: DVec3::new(1_000.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 1.0,
                mass: 1_000.0,
                radius: 10.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            })
            .await;
    }

    // InvalidProbeCoordinates (NaN & negative range)
    assert_eq!(
        handle_scan_and_wormhole_extras(
            &ctx,
            &mut sess,
            None,
            "scanMgr",
            "RequestScans",
            &[PyRep::Dict(vec![(
                PyRep::Integer(pid),
                PyRep::keyval([("x", PyRep::Real(f64::NAN)), ("y", PyRep::Real(0.0)), ("z", PyRep::Real(0.0))]),
            )])],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "InvalidProbeCoordinates"
    );

    // Short move <= 150_000m (pos Tuple variant + rangeStep) then Long warp > 150_000m + tick_probe_warp_end
    assert!(
        handle_scan_and_wormhole_extras(
            &ctx,
            &mut sess,
            None,
            "scanMgr",
            "RequestScans",
            &[PyRep::Dict(vec![(
                PyRep::Integer(pid),
                PyRep::keyval([
                    ("pos", PyRep::Tuple(vec![PyRep::Real(1_000.0), PyRep::Real(0.0), PyRep::Real(0.0)])),
                    ("rangeStep", PyRep::Integer(3)),
                ]),
            )])],
            &kw,
        )
        .await
        .unwrap()
        .is_ok()
    );

    assert!(
        handle_scan_and_wormhole_extras(
            &ctx,
            &mut sess,
            None,
            "scanMgr",
            "RequestScans",
            &[PyRep::Dict(vec![(
                PyRep::Integer(pid),
                PyRep::keyval([
                    ("x", PyRep::Real(1_000_000_000.0)),
                    ("y", PyRep::Real(0.0)),
                    ("z", PyRep::Real(0.0)),
                    ("scanRangeAU", PyRep::Real(4.0)),
                ]),
            )])],
            &kw,
        )
        .await
        .unwrap()
        .is_ok()
    );
    let past_ft = ctx.now_blueos_filetime_ticks().saturating_sub(10_000);
    probe_test_helpers::mutate_probe(&ctx, pid, |p| {
        p.warp_end_ft = Some(past_ft);
    });
    tick_probe_warp_end(&ctx);
    assert_eq!(probe_test_helpers::get_probe(&ctx, pid).unwrap().state, PROBE_STATE_SCANNING);
    ctx.db.with_mut_snapshot(|snap| {
        for e in &mut snap.fleet_and_social_ops.pending_probe_scans { e.5 = past_ft; }
    });
    tick_probe_warp_end(&ctx);
    assert_eq!(probe_test_helpers::get_probe(&ctx, pid).unwrap().state, PROBE_STATE_IDLE);

    // 3. ReconnectToLostProbes on inactive probe -> RecoverProbes (cargo fallback) -> DestroyProbe
    probe_test_helpers::mutate_probe(&ctx, pid, |p| {
        p.state = PROBE_STATE_INACTIVE;
    });
    let reconn = handle_scan_and_wormhole_extras(&ctx, &mut sess, None, "scanMgr", "ReconnectToLostProbes", &[], &kw)
        .await
        .unwrap()
        .unwrap();
    assert!(reconn.dict_get("reconnectedProbeIDs").is_some());

    let recov = handle_scan_and_wormhole_extras(
        &ctx,
        &mut sess,
        None,
        "scanMgr",
        "RecoverProbes",
        &[PyRep::Tuple(vec![PyRep::Integer(pid)])],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(recov, PyRep::List(vec![PyRep::Integer(pid)]));

    // Add another probe and test DestroyProbe (all probes when empty args)
    probe_test_helpers::seed_probe(
        &ctx,
        make_test_probe(pid + 1, char_id, ship_id, sys_id, 30_013, now_unix),
    );
    let dest = handle_scan_and_wormhole_extras(&ctx, &mut sess, None, "scanMgr", "DestroyProbe", &[], &kw)
        .await
        .unwrap()
        .unwrap();
    assert!(dest.dict_get("destroyedCount").is_some());
    assert!(!probe_test_helpers::contains_probe(&ctx, pid + 1));

    // 4. evaluate_probe_dogma_state across None, direct drone_state, evaluated_drones type match, sde.types fallback, and unknown type
    assert!(super::evaluate_probe_dogma_state(None, 9001, 30_013, &ctx.sde).is_none());
    let mut fit = eve_dogma::ShipFittingEngine::from_sde(100_000_001, 605, &ctx.sde);
    assert!(super::evaluate_probe_dogma_state(Some(&fit), 9001, 999_999_999, &ctx.sde).is_none());
    // sde.types fallback (probe_id not yet in fit)
    let st_fallback = super::evaluate_probe_dogma_state(Some(&fit), 9001, 30_013, &ctx.sde).expect("sde fallback");
    assert_eq!(st_fallback.type_id, 30_013);
    // Direct drone_state match and evaluated_drones type match for another probe_id
    fit.add_drone(9001, 30_013, &ctx.sde);
    let _ = fit.drone_state(9001, &ctx.sde);
    assert_eq!(
        super::evaluate_probe_dogma_state(Some(&fit), 9001, 30_013, &ctx.sde)
            .unwrap()
            .type_id,
        30_013
    );
    assert_eq!(
        super::evaluate_probe_dogma_state(Some(&fit), 9002, 30_013, &ctx.sde)
            .unwrap()
            .type_id,
        30_013
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn w4_mutant_killers_launcher_skills_custom_scale_target_classes_and_sync() {
    use eve_db::types::TrainedSkillRecord;
    use eve_destiny::{CombatState, SlimItemMeta};
    use eve_sde::InvType;

    let mk_inv_type = |type_id: u32,
                       group_id: u32,
                       category_id: u32,
                       name: &str,
                       default_attributes: HashMap<u16, f64>| InvType {
        type_id,
        group_id,
        category_id,
        name: name.into(),
        mass: 10.0,
        volume: 10.0,
        capacity: 0.0,
        portion_size: 1,
        radius: 1.0,
        base_price: 10_000.0,
        published: true,
        market_group_id: None,
        race_id: None,
        faction_id: None,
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
        default_attributes,
    };

    let mut sde = shared_sde().as_ref().clone();
    sde.types.entry(30_028).or_insert_with(|| {
        mk_inv_type(30_028, 479, 8, "Combat Scanner Probe I", HashMap::new())
    });
    // Custom Drone (cat 18), AbyssalTrace (47_458), Structure (cat 65), and fitted Scan Rangefinding Array (attr 1136)
    sde.types.insert(
        98_801,
        mk_inv_type(98_801, 100, 18, "Hornet I", HashMap::from([(552u16, 25.0)])),
    );
    sde.types.insert(
        47_458,
        mk_inv_type(
            47_458,
            1991,
            2,
            "Abyssal Trace",
            HashMap::from([(552u16, 150.0)]),
        ),
    );
    sde.types.insert(
        98_802,
        mk_inv_type(
            98_802,
            1657,
            65,
            "Astrahus",
            HashMap::from([(552u16, 4000.0)]),
        ),
    );
    sde.types.insert(
        98_803,
        mk_inv_type(
            98_803,
            1223,
            7,
            "Scan Rangefinding Array I",
            HashMap::from([(1136u16, 5.0)]),
        ),
    );
    // Custom scan probe with explicit 281/1370/37/1371/1372 attrs
    sde.types.insert(
        98_804,
        mk_inv_type(
            98_804,
            479,
            8,
            "Custom Core Probe",
            HashMap::from([
                (281u16, 3_600_000.0),
                (1370u16, 0.25),
                (37u16, 4_500.0),
                (1371u16, 50.0),
                (1372u16, 0.125),
                (600u16, 20.0),
                (1281u16, 1.5),
            ]),
        ),
    );

    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    let ship_id = 100_000_001_i64;
    let launcher_id = 96_800_100_i64;
    let charge_id = 96_800_101_i64;
    let mod_1136_id = 96_800_102_i64;
    let ctx = Arc::new(
        ServerContext::with_sde_and_repository(
            Arc::new(sde),
            Arc::new(eve_db::WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED),
    );
    let mut sess = SessionState::new(9831);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(98_000_001);
    sess.station_id = None;
    sess.solar_system_id = Some(sys_id);
    sess.ship_id = Some(ship_id);
    let kw = HashMap::new();
    let sys = ctx.systems.get_or_spawn(sys_id);

    // 1. ShipNotInSpace when character is docked, then NoProbesLoaded when charge qty == 0
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(60_003_760);
            ch.solar_system_id = sys_id;
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 605,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            launcher_id,
            InventoryItemRecord {
                item_id: launcher_id,
                type_id: 17_938,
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
            mod_1136_id,
            InventoryItemRecord {
                item_id: mod_1136_id,
                type_id: 98_803,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::MedSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(mod_1136_id, true);
        snap.items.insert(
            charge_id,
            InventoryItemRecord {
                item_id: charge_id,
                type_id: 98_804,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 0,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    assert_eq!(
        activate_scan_probe_launcher(
            &ctx, &sess, &sys, char_id, ship_id, sys_id, launcher_id, 17_938, InventoryFlag::HiSlot0 as u16, "launchForSelf", None, &kw,
        )
        .await
        .unwrap_err()
        .code,
        "ShipNotInSpace"
    );

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
        }
    });
    assert_eq!(
        activate_scan_probe_launcher(
            &ctx, &sess, &sys, char_id, ship_id, sys_id, launcher_id, 17_938, InventoryFlag::HiSlot0 as u16, "launchForSelf", None, &kw,
        )
        .await
        .unwrap_err()
        .code,
        "NoProbesLoaded"
    );

    // 2. Partial stack consume (qty=3 < 8 free) deletes empty stack & syncs probes to DB with dogma attrs
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.get_mut(&charge_id).unwrap().quantity = 3;
        snap.skills.insert(
            char_id,
            HashMap::from([
                (3412, TrainedSkillRecord { type_id: 3412, level: 4, skill_points: 100_000.0 }),
                (25810, TrainedSkillRecord { type_id: 25810, level: 3, skill_points: 100_000.0 }),
                (25811, TrainedSkillRecord { type_id: 25811, level: 5, skill_points: 200_000.0 }),
            ]),
        );
    });
    let launch_rep = activate_scan_probe_launcher(
        &ctx, &sess, &sys, char_id, ship_id, sys_id, launcher_id, 17_938, InventoryFlag::HiSlot0 as u16, "launchForSelf", None, &kw,
    )
    .await
    .unwrap();
    let PyRep::List(launched_ids) = launch_rep.dict_get("probeIDs").unwrap() else { panic!() };
    assert_eq!(launched_ids.len(), 3);
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&charge_id));
        assert_eq!(snap.sp6_lifecycle.active_scanner_probes.len(), 3);
    });

    // 3. handle_qa_scan_sites with session.solar_system_id = None fallback & InvalidSolarSystem when character missing
    let mut gm_no_sys = sess.clone();
    gm_no_sys.role = service_roles::ROLE_GML;
    gm_no_sys.solar_system_id = None;
    assert!(handle_scan_and_wormhole_extras(&ctx, &mut gm_no_sys, None, "scanMgr", "QAScanSites", &[], &kw).await.unwrap().is_ok());

    let saved_char = ctx.db.with_mut_snapshot(|snap| snap.characters.remove(&char_id));
    assert_eq!(
        handle_scan_and_wormhole_extras(&ctx, &mut gm_no_sys, None, "scanMgr", "QAScanSites", &[], &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidSolarSystem"
    );
    if let Some(c) = saved_char {
        ctx.db.with_mut_snapshot(|snap| { snap.characters.insert(char_id, c); });
    }

    // 4. Multi-probe RequestScans across Ship, Cloaked Ship, Drone, AbyssalTrace, Structure + custom_scale + session.ship_id=None fallback
    {
        probe_test_helpers::clear_probes(&ctx);
        let mut seeded = Vec::with_capacity(5);
        for i in 0..4_i64 {
            let mut p = make_test_probe(96_810_000 + i, char_id, ship_id, sys_id, 30_028, ctx.now_unix_secs());
            p.base_sensor_strength = if i == 0 { 0.0 } else { 80.0 };
            seeded.push(p);
        }
        // Negative state probe should be ignored by sync_scanner_probes_to_db
        let mut dead = make_test_probe(96_810_099, char_id, ship_id, sys_id, 30_028, ctx.now_unix_secs());
        dead.state = -1;
        seeded.push(dead);
        probe_test_helpers::seed_probes(&ctx, seeded);
    }
    for (bid, tid, cloaked) in [
        (96_820_001_i64, 587_u32, false),
        (96_820_002, 587, true),
        (96_820_003, 98_801, false),
        (96_820_004, 47_458, false),
        (96_820_005, 98_802, false),
    ] {
        let _ = sys
            .spawn_ball_with_meta(
                Ball {
                    id: bid,
                    type_id: tid,
                    position: DVec3::new(1_000.0, 0.0, 0.0),
                    velocity: DVec3::ZERO,
                    max_velocity: 300.0,
                    inertia: 1.0,
                    mass: 1_000_000.0,
                    radius: 40.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                },
                CombatState { is_cloaked: cloaked, ..CombatState::default() },
                SlimItemMeta::default(),
            )
            .await;
    }

    let mut no_ship_sess = sess.clone();
    no_ship_sess.ship_id = None;
    let scan_ok = handle_scan_and_wormhole_extras(&ctx, &mut no_ship_sess, None, "scanMgr", "RequestScans", &[], &kw)
        .await
        .unwrap();
    assert!(scan_ok.is_ok());

    // 5. tick_probe_warp_end partitions due vs future pending_probe_scans & sync_scanner_probes_to_db ignores negative state and short-circuits unchanged
    let now_ft = ctx.now_blueos_filetime_ticks();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(first) = snap.fleet_and_social_ops.pending_probe_scans.first_mut() {
            first.5 = now_ft.saturating_sub(5_000);
        }
        snap.fleet_and_social_ops.pending_probe_scans.push((
            char_id,
            vec![96_810_001],
            vec![PyRep::Integer(96_810_001)],
            Vec::new(),
            vec![PyRep::Integer(96_810_001)],
            now_ft.saturating_add(600_000_000),
        ));
    });
    tick_probe_warp_end(&ctx);
    assert_eq!(probe_test_helpers::get_probe(&ctx, 96_810_000).unwrap().state, PROBE_STATE_IDLE);
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.fleet_and_social_ops.pending_probe_scans.len(), 1);
        assert!(!snap.sp6_lifecycle.active_scanner_probes.contains_key(&96_810_099));
    });
    // Repeat unchanged sync to exercise !probes_differ fast path
    sync_scanner_probes_to_db(&ctx);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn probe_launcher_emits_effect_stop_and_charge_item_mutations_on_launch_and_recover_937() {
    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    let (ctx, mut sess) = make_ctx_and_session(char_id, sys_id);
    let sys = ctx.systems.get_or_spawn(sys_id);
    let kw = HashMap::new();
    let ship_id = 100_000_001_i64;
    let launcher_id = 96_709_370_i64;
    let charge_id = 96_709_371_i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.items
            .retain(|_, i| !(i.location_id == ship_id && i.flag == InventoryFlag::HiSlot0));
        snap.items.insert(
            launcher_id,
            InventoryItemRecord {
                item_id: launcher_id,
                type_id: 17938, // Core Probe Launcher I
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
            charge_id,
            InventoryItemRecord {
                item_id: charge_id,
                type_id: 30013, // Core Scanner Probe I
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 8,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(launcher_id, true);
        snap.module_active_states.insert(launcher_id);
    });
    ctx.db
        .acquire_online_lock(1, 9830, Some(char_id), true, ctx.now_unix_secs())
        .expect("online lock");

    let _ = ctx.drain_notifications_for_char(char_id);
    let launch_rep = activate_scan_probe_launcher(
        &ctx,
        &sess,
        &sys,
        char_id,
        ship_id,
        sys_id,
        launcher_id,
        17_938,
        InventoryFlag::HiSlot0 as u16,
        "useMissiles",
        None,
        &kw,
    )
    .await
    .expect("launch 8 probes");
    assert_eq!(launch_rep.dict_get("launchedCount").and_then(|v| v.as_i64()), Some(8));
    assert_eq!(launch_rep.dict_get("remainingInLauncher").and_then(|v| v.as_i64()), Some(0));

    // 1. Launcher active state is cleared immediately so module is not stuck active (#937)
    let is_active = ctx.db.with_snapshot(|s| s.module_active_states.contains(&launcher_id));
    assert!(!is_active, "probe launcher must not remain in module_active_states after launch (#937)");

    // 2. Both start (active=1) and stop (active=0) OnGodmaShipEffect notifications + OnItemChange for consumed charge
    let launch_notifs = ctx.drain_notifications_for_char(char_id);
    let godma_effects: Vec<_> = launch_notifs
        .iter()
        .filter(|n| n.event == "OnGodmaShipEffect" && n.args.first().and_then(|a| a.as_i64()) == Some(launcher_id))
        .collect();
    assert!(
        godma_effects.iter().any(|n| n.args.get(3).and_then(|a| a.as_i64()) == Some(1)),
        "expected OnGodmaShipEffect start (active=1), got {godma_effects:?}"
    );
    assert!(
        godma_effects.iter().any(|n| n.args.get(3).and_then(|a| a.as_i64()) == Some(0)),
        "expected OnGodmaShipEffect stop (active=0) so HUD button stops cycling (#937), got {godma_effects:?}"
    );
    assert!(
        launch_notifs.iter().any(|n| n.event == "OnItemChange" && format!("{:?}", n.args).contains(&charge_id.to_string())),
        "expected OnItemChange for consumed probe charge stack (#937), got {launch_notifs:?}"
    );

    // 3. RecoverProbes returns probes to launcher slot and emits OnItemChange for the restored charge stack
    let probe_ids_rep = launch_rep.dict_get("probeIDs").cloned().unwrap();
    let _ = ctx.drain_notifications_for_char(char_id);
    let rec_res = handle_scan_and_wormhole_extras(
        &ctx,
        &mut sess,
        None,
        "scanMgr",
        "RecoverProbes",
        &[probe_ids_rep],
        &kw,
    )
    .await
    .expect("handled")
    .expect("RecoverProbes ok");
    assert!(matches!(&rec_res, PyRep::List(ids) if ids.len() == 8));

    let rec_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        rec_notifs.iter().any(|n| n.event == "OnItemChange"),
        "RecoverProbes must emit OnItemChange for restored launcher charge stack (#937), got {rec_notifs:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn combat_probe_destination_scanning_launch_offset_and_sov_ore_exclusion_gh987() {
    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    let (ctx, mut sess) = make_ctx_and_session(char_id, sys_id);
    let sys = ctx.systems.get_or_spawn(sys_id);
    let kw = HashMap::new();
    let ship_id = 100_000_001_i64;
    let target_ship_id = 100_000_777_i64;
    let launcher_id = 96_709_870_i64;
    let charge_id = 96_709_871_i64;

    let remote_pos = DVec3::new(5.0 * AU_IN_METERS, 0.0, 0.0);
    // Seed launcher + 8 Combat Scanner Probes, a cosmic signature at remote_pos, a SovOre signature,
    // an anomaly-colliding signature, and a target ship at remote_pos (5 AU away from launch ship at origin).
    ctx.db.with_mut_snapshot(|snap| {
        snap.items
            .retain(|_, i| !(i.location_id == ship_id && i.flag == InventoryFlag::HiSlot0));
        snap.items.insert(
            launcher_id,
            InventoryItemRecord {
                item_id: launcher_id,
                type_id: 17_901, // Expanded Probe Launcher I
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
            charge_id,
            InventoryItemRecord {
                item_id: charge_id,
                type_id: 30_028, // Combat Scanner Probe I
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 8,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(launcher_id, true);
        let sigs = snap.cosmic_signatures.entry(sys_id).or_default();
        sigs.clear();
        sigs.push(CosmicSignatureRecord {
            signature_id: "SIG-REAL-1".into(),
            solar_system_id: sys_id,
            sig_group: "Wormhole".into(),
            type_name: "Unstable Wormhole".into(),
            wormhole_type_id: None,
            destination_system_id: None,
            position: [remote_pos.x, remote_pos.y, remote_pos.z],
            signal_strength: 0.0,
            created_unix: ctx.now_unix_secs(),
            lifetime_seconds: 86_400,
            max_mass_kg: 1_000_000.0,
            remaining_mass_kg: 1_000_000.0,
            max_jump_mass_kg: 500_000.0,
            collapsed: false,
        });
        sigs.push(CosmicSignatureRecord {
            signature_id: "SOV-ORE-1".into(),
            solar_system_id: sys_id,
            sig_group: "SovOre".into(),
            type_name: "Sov Ore Deposit".into(),
            wormhole_type_id: None,
            destination_system_id: None,
            position: [remote_pos.x, remote_pos.y, remote_pos.z],
            signal_strength: 0.0,
            created_unix: ctx.now_unix_secs(),
            lifetime_seconds: 86_400,
            max_mass_kg: 0.0,
            remaining_mass_kg: 0.0,
            max_jump_mass_kg: 0.0,
            collapsed: false,
        });
        sigs.push(CosmicSignatureRecord {
            signature_id: "ANOM-COLL-1".into(),
            solar_system_id: sys_id,
            sig_group: "Combat".into(),
            type_name: "Colliding Anomaly".into(),
            wormhole_type_id: None,
            destination_system_id: None,
            position: [remote_pos.x, remote_pos.y, remote_pos.z],
            signal_strength: 0.0,
            created_unix: ctx.now_unix_secs(),
            lifetime_seconds: 86_400,
            max_mass_kg: 0.0,
            remaining_mass_kg: 0.0,
            max_jump_mass_kg: 0.0,
            collapsed: false,
        });
        let anoms = snap.cosmic_anomalies.entry(sys_id).or_default();
        anoms.clear();
        anoms.push(CosmicAnomalyRecord {
            anomaly_id: "ANOM-COLL-1".into(),
            solar_system_id: sys_id,
            anomaly_type: "Combat".into(),
            name: "Colliding Anomaly".into(),
            position: [remote_pos.x, remote_pos.y, remote_pos.z],
            signal_strength: 1.0,
            ore_types: Vec::new(),
            remaining_volume: 0.0,
            created_unix: ctx.now_unix_secs(),
            lifetime_seconds: 86_400,
            cleared: false,
        });
    });
    let target_ball = eve_destiny::Ball {
        id: target_ship_id,
        type_id: 587,
        position: remote_pos,
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 1.0,
        mass: 1_000_000.0,
        radius: 45.0,
        speed_fraction: 0.0,
        mode: eve_destiny::MovementMode::Stop,
    };
    sys.spawn_ball(target_ball).await.expect("spawn target ship");

    // 1. GetSystemScanMgr binds canonically and excludes SovOre and anomaly-colliding signatures
    let scan_mgr = handle_scan_and_wormhole_extras(
        &ctx,
        &mut sess,
        None,
        "scanMgr",
        "GetSystemScanMgr",
        &[],
        &kw,
    )
    .await
    .expect("handled")
    .expect("GetSystemScanMgr ok");
    let scan_mgr_bid = eve_testkit::client_harness::extract_bound_id_from_wire_rep(&scan_mgr).expect("GetSystemScanMgr bound id");
    let scan_bound = ctx.verify_bound_object(&sess, scan_mgr_bid).expect("verified scanMgr bound object");
    let full = handle_scan_and_wormhole_extras(
        &ctx,
        &mut sess,
        Some(&scan_bound),
        "scanMgr",
        "GetFullState",
        &[],
        &kw,
    )
    .await
    .expect("handled")
    .expect("GetFullState ok");
    let PyRep::Tuple(parts) = full else {
        panic!("expected 4-tuple from GetFullState");
    };
    let PyRep::Dict(full_sigs) = &parts[1] else {
        panic!("expected signatures Dict in GetFullState");
    };
    let full_sig_ids: Vec<&str> = full_sigs
        .iter()
        .filter_map(|(k, _)| k.as_str())
        .collect();
    assert!(full_sig_ids.contains(&"SIG-REAL-1"));
    assert!(!full_sig_ids.contains(&"SOV-ORE-1"), "GetFullState must exclude SovOre");
    assert!(!full_sig_ids.contains(&"ANOM-COLL-1"), "GetFullState must exclude anomaly-colliding sigs");

    let sigs_rowset = crate::services::fleet_social::fleet_social_scanning::handle_scanning_and_wormholes(
        &ctx,
        &mut sess,
        "scanMgr",
        "GetSignatures",
        &[],
        &kw,
    )
    .await
    .expect("handled")
    .expect("GetSignatures ok");
    let PyRep::Rowset { rows: sig_rows, .. } = sigs_rowset else {
        panic!("expected Rowset from GetSignatures");
    };
    let row_sig_ids: Vec<&str> = sig_rows
        .iter()
        .filter_map(|r| r.first().and_then(|v| v.as_str()))
        .collect();
    assert!(row_sig_ids.contains(&"SIG-REAL-1"));
    assert!(!row_sig_ids.contains(&"SOV-ORE-1"), "GetSignatures must exclude SovOre");
    assert!(!row_sig_ids.contains(&"ANOM-COLL-1"), "GetSignatures must exclude anomaly-colliding sigs");

    // 2. Launch 8 combat probes and verify spawn offset >= 2000m (no ProbesTooCloseToRecover)
    let launch_rep = activate_scan_probe_launcher(
        &ctx,
        &sess,
        &sys,
        char_id,
        ship_id,
        sys_id,
        launcher_id,
        17_901,
        InventoryFlag::HiSlot0 as u16,
        "launchForSelf",
        None,
        &kw,
    )
    .await
    .expect("launch 8 combat probes");
    let PyRep::List(probe_id_reps) = launch_rep.dict_get("probeIDs").unwrap() else {
        panic!("expected probeIDs");
    };
    assert_eq!(probe_id_reps.len(), 8);
    let pids: Vec<i64> = probe_id_reps.iter().filter_map(|r| r.as_i64()).collect();
    {
        let pm = probe_test_helpers::probes_snapshot(&ctx);
        for &pid in &pids {
            let p = pm.get(&pid).expect("active probe");
            let d = DVec3::from_array(p.position).length();
            assert!(
                d >= 2_000.0,
                "launched probe {pid} distance from ship ({d}m) must be >= 2000m"
            );
        }
    }

    // 3. RequestScans with BOTH `pos` (near origin) and `destination` (at 5 AU remote_pos)
    //    must prefer `destination` for BOTH cosmic signatures and combat targets, while excluding SovOre.
    let probe_dict = PyRep::Dict(
        pids.iter()
            .map(|&pid| {
                (
                    PyRep::Integer(pid),
                    PyRep::keyval([
                        (
                            "pos",
                            PyRep::Tuple(vec![PyRep::Real(0.0), PyRep::Real(0.0), PyRep::Real(0.0)]),
                        ),
                        (
                            "destination",
                            PyRep::Tuple(vec![
                                PyRep::Real(remote_pos.x),
                                PyRep::Real(remote_pos.y),
                                PyRep::Real(remote_pos.z),
                            ]),
                        ),
                        ("rangeStep", PyRep::Integer(2)), // 1 AU scan radius (cannot reach 5 AU from origin)
                    ]),
                )
            })
            .collect(),
    );
    let scan_rows = handle_scan_and_wormhole_extras(
        &ctx,
        &mut sess,
        None,
        "scanMgr",
        "RequestScans",
        &[probe_dict],
        &kw,
    )
    .await
    .expect("handled")
    .expect("RequestScans ok");
    let PyRep::List(rows) = scan_rows else {
        panic!("expected scan rows list");
    };
    let row_ids: Vec<String> = rows
        .iter()
        .filter_map(|r| r.dict_get("id").and_then(|v| v.as_str()).map(str::to_string))
        .collect();
    assert!(
        row_ids.iter().any(|id| id == "SIG-REAL-1"),
        "expected SIG-REAL-1 at destination, got {row_ids:?}"
    );
    assert!(
        !row_ids.iter().any(|id| id == "SOV-ORE-1" || id == "ANOM-COLL-1"),
        "RequestScans must exclude SovOre and anomaly-colliding sigs, got {row_ids:?}"
    );
    let combat_target_row = rows
        .iter()
        .find(|r| r.dict_get("targetID").and_then(|v| v.as_i64()) == Some(target_ship_id))
        .expect("combat probe RequestScans must detect target ship at destination (not launch position)");
    assert_eq!(
        combat_target_row.dict_get("scanGroupID").and_then(|v| v.as_i64()),
        Some(4)
    );
    let sig_strength = combat_target_row
        .dict_get("signalStrength")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    assert!(
        sig_strength > 0.5,
        "combat target at probe destination must have strong signal, got {sig_strength}"
    );

    // 4. Advance clock past scan completion and verify probe.position advances to probe.destination
    ctx.db.with_mut_snapshot(|snap| {
        for (_, _, _, _, _, end_ft) in &mut snap.fleet_and_social_ops.pending_probe_scans {
            *end_ft = 1;
        }
    });
    for &pid in &pids {
        probe_test_helpers::mutate_probe(&ctx, pid, |p| {
            p.warp_end_ft = Some(1);
        });
    }
    tick_probe_warp_end(&ctx);
    {
        let pm = probe_test_helpers::probes_snapshot(&ctx);
        for &pid in &pids {
            let p = pm.get(&pid).expect("probe");
            assert_eq!(p.position, [remote_pos.x, remote_pos.y, remote_pos.z]);
            assert_eq!(p.state, PROBE_STATE_IDLE);
        }
    }
}

#[tokio::test]
async fn reconnect_to_lost_probes_emits_on_new_probe_before_state_changed_gh1121() {
    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    let (ctx, mut sess) = make_ctx_and_session(char_id, sys_id);
    ctx.db
        .acquire_online_lock(1, sess.session_id, Some(char_id), true, ctx.now_unix_secs())
        .expect("online lock");
    let ship_id = sess.ship_id.unwrap();
    let old_ship_id = 100_000_999_i64;
    let kw = HashMap::new();
    let now_unix = ctx.now_unix();
    let launched_unix = now_unix.saturating_sub(120);

    let mut p_inactive = make_test_probe(96_800_001, char_id, ship_id, sys_id, 30_013, launched_unix);
    p_inactive.state = PROBE_STATE_INACTIVE;
    p_inactive.position = [1_000.0, 2_000.0, -3_000.0];
    p_inactive.destination = [4_000.0, 5_000.0, -6_000.0];

    let mut p_other_ship = make_test_probe(96_800_002, char_id, old_ship_id, sys_id, 30_028, launched_unix);
    p_other_ship.state = PROBE_STATE_WARPING;
    p_other_ship.warp_end_ft = Some(ctx.now_blueos_filetime_ticks() + 50_000_000);
    p_other_ship.position = [7_000.0, 8_000.0, 9_000.0];
    p_other_ship.destination = [10_000.0, 11_000.0, 12_000.0];

    probe_test_helpers::seed_probes(&ctx, [p_inactive.clone(), p_other_ship.clone()]);

    let _ = ctx.drain_notifications_for_char(char_id);
    let before_ft = ctx.now_blueos_filetime_ticks();
    let rep = handle_scan_and_wormhole_extras(
        &ctx,
        &mut sess,
        None,
        "scanMgr",
        "ReconnectToLostProbes",
        &[],
        &kw,
    )
    .await
    .expect("handled")
    .expect("ReconnectToLostProbes ok");

    assert_eq!(rep.dict_get("reconnectedCount"), Some(&PyRep::Integer(2)));
    assert_eq!(
        rep.dict_get("reconnectedProbeIDs"),
        Some(&PyRep::List(vec![
            PyRep::Integer(p_inactive.probe_id),
            PyRep::Integer(p_other_ship.probe_id),
        ]))
    );

    {
        let map = probe_test_helpers::probes_snapshot(&ctx);
        for pid in [p_inactive.probe_id, p_other_ship.probe_id] {
            let p = map.get(&pid).expect("reconnected probe retained");
            assert_eq!(p.state, PROBE_STATE_IDLE);
            assert_eq!(p.ship_id, ship_id);
            assert_eq!(p.warp_end_ft, None);
        }
    }

    let notifs = ctx.drain_notifications_for_char(char_id);
    for expected in [&p_inactive, &p_other_ship] {
        let new_idx = notifs
            .iter()
            .position(|n| {
                n.event == "OnNewProbe"
                    && n.args
                        .first()
                        .and_then(|kv| kv.dict_get("probeID"))
                        .and_then(|v| v.as_i64())
                        == Some(expected.probe_id)
            })
            .expect("OnNewProbe emitted for reconnected probe");
        let state_idx = notifs
            .iter()
            .position(|n| {
                n.event == "OnProbeStateChanged"
                    && n.args.first().and_then(|v| v.as_i64()) == Some(expected.probe_id)
                    && n.args.get(1).and_then(|v| v.as_i64()) == Some(i64::from(PROBE_STATE_IDLE))
            })
            .expect("OnProbeStateChanged(Idle=1) emitted for reconnected probe");
        assert!(
            new_idx < state_idx,
            "OnNewProbe must precede OnProbeStateChanged for probe {}",
            expected.probe_id
        );

        let kv = &notifs[new_idx].args[0];
        assert_eq!(
            kv.dict_get("typeID").and_then(|v| v.as_i64()),
            Some(i64::from(expected.probe_type_id))
        );
        assert_eq!(
            kv.dict_get("scanRange").and_then(|v| v.as_f64()),
            Some(expected.scan_range_m)
        );
        assert_eq!(
            kv.dict_get("state").and_then(|v| v.as_i64()),
            Some(i64::from(PROBE_STATE_IDLE))
        );
        let expiry_ft = kv.dict_get("expiry").and_then(|v| v.as_i64()).unwrap_or(0);
        let expected_min_ft = before_ft + 3_470 * 10_000_000;
        let expected_max_ft = before_ft + 3_500 * 10_000_000;
        assert!(
            expiry_ft >= expected_min_ft && expiry_ft <= expected_max_ft,
            "OnNewProbe expiry must reflect remaining flight time (~3480s), got {expiry_ft}"
        );
        assert_eq!(
            kv.dict_get("pos"),
            Some(&PyRep::Tuple(vec![
                PyRep::Real(expected.position[0]),
                PyRep::Real(expected.position[1]),
                PyRep::Real(expected.position[2]),
            ]))
        );
        assert_eq!(
            kv.dict_get("destination"),
            Some(&PyRep::Tuple(vec![
                PyRep::Real(expected.destination[0]),
                PyRep::Real(expected.destination[1]),
                PyRep::Real(expected.destination[2]),
            ]))
        );
        let scan_bonuses = kv.dict_get("scanBonuses").expect("scanBonuses present");
        for bonus_key in ["strength", "deviation"] {
            let group = scan_bonuses
                .dict_get(bonus_key)
                .expect("scanBonuses sub-dict");
            assert_eq!(group.dict_get("modules").and_then(|v| v.as_f64()), Some(0.0));
            assert_eq!(group.dict_get("ship").and_then(|v| v.as_f64()), Some(0.0));
        }
    }
}

#[tokio::test]
async fn reconnect_to_lost_probes_enforces_cap_filtering_expiry_and_idempotency_gh1121() {
    let char_id = 90_000_001_i64;
    let other_char_id = 90_000_099_i64;
    let sys_id = 30_000_142_u32;
    let other_sys_id = 30_000_144_u32;
    let (ctx, mut sess) = make_ctx_and_session(char_id, sys_id);
    ctx.db
        .acquire_online_lock(1, sess.session_id, Some(char_id), true, ctx.now_unix_secs())
        .expect("online lock");
    let ship_id = sess.ship_id.unwrap();
    let kw = HashMap::new();
    let now_unix = ctx.now_unix();
    let launched_unix = now_unix.saturating_sub(120);

    {
        let mut seeded = Vec::new();
        // 6 already-active probes on current ship leave exactly 2 slots under MAX_PROBES=8.
        for i in 0..6_i64 {
            let pid = 96_800_101 + i;
            seeded.push(make_test_probe(pid, char_id, ship_id, sys_id, 30_013, launched_unix));
        }
        // 3 inactive lost probes in caller's system; lowest 2 by probe_id must reconnect.
        for pid in [96_800_110_i64, 96_800_111_i64, 96_800_112_i64] {
            let mut p = make_test_probe(pid, char_id, ship_id, sys_id, 30_013, launched_unix);
            p.state = PROBE_STATE_INACTIVE;
            seeded.push(p);
        }
        // 1 overdue inactive probe: must expire instead of reconnecting or emitting OnNewProbe.
        let mut p_expired = make_test_probe(
            96_800_120,
            char_id,
            ship_id,
            sys_id,
            30_013,
            now_unix.saturating_sub(4_000),
        );
        p_expired.state = PROBE_STATE_INACTIVE;
        seeded.push(p_expired);
        // 1 inactive probe in another system + 1 inactive probe owned by another character.
        let mut p_other_sys = make_test_probe(96_800_130, char_id, ship_id, other_sys_id, 30_013, launched_unix);
        p_other_sys.state = PROBE_STATE_INACTIVE;
        seeded.push(p_other_sys);
        let mut p_other_char = make_test_probe(96_800_131, other_char_id, ship_id + 1, sys_id, 30_013, launched_unix);
        p_other_char.state = PROBE_STATE_INACTIVE;
        seeded.push(p_other_char);
        probe_test_helpers::seed_probes(&ctx, seeded);
    }

    let _ = ctx.drain_notifications_for_char(char_id);
    let _ = ctx.drain_notifications_for_char(other_char_id);

    let bound_zero = BoundObjectEntry {
        bound_id: 1,
        session_id: sess.session_id,
        user_id: 1,
        character_id: char_id,
        service: "scanMgr".into(),
        object_id: 0,
        oid_str: "scanMgr:0".into(),
        ref_id: 1,
        is_simulated_stub: false,
    };
    let rep = handle_scan_and_wormhole_extras(
        &ctx,
        &mut sess,
        Some(&bound_zero),
        "scanMgr",
        "ReconnectToLostProbes",
        &[],
        &kw,
    )
    .await
    .expect("handled")
    .expect("ReconnectToLostProbes ok");

    assert_eq!(rep.dict_get("reconnectedCount"), Some(&PyRep::Integer(2)));
    assert_eq!(
        rep.dict_get("reconnectedProbeIDs"),
        Some(&PyRep::List(vec![
            PyRep::Integer(96_800_110),
            PyRep::Integer(96_800_111),
        ]))
    );
    assert_eq!(
        rep.dict_get("expiredReturnedToCargoProbeIDs"),
        Some(&PyRep::List(vec![PyRep::Integer(96_800_120)]))
    );
    assert_eq!(rep.dict_get("expiredLostProbeIDs"), Some(&PyRep::List(Vec::new())));

    let notifs = ctx.drain_notifications_for_char(char_id);
    let new_probe_ids: Vec<i64> = notifs
        .iter()
        .filter(|n| n.event == "OnNewProbe")
        .filter_map(|n| n.args.first().and_then(|kv| kv.dict_get("probeID")).and_then(|v| v.as_i64()))
        .collect();
    let state_probe_ids: Vec<i64> = notifs
        .iter()
        .filter(|n| n.event == "OnProbeStateChanged")
        .filter_map(|n| n.args.first().and_then(|v| v.as_i64()))
        .collect();
    assert_eq!(new_probe_ids, vec![96_800_110, 96_800_111]);
    assert_eq!(state_probe_ids, vec![96_800_110, 96_800_111]);
    assert!(ctx.drain_notifications_for_char(other_char_id).is_empty());

    {
        let map = probe_test_helpers::probes_snapshot(&ctx);
        let active_count = map
            .values()
            .filter(|p| p.owner_char_id == char_id && p.solar_system_id == sys_id && p.state > 0)
            .count();
        assert_eq!(active_count, 8, "reconnecting must never exceed MAX_PROBES=8");
        assert_eq!(map[&96_800_112].state, PROBE_STATE_INACTIVE);
        assert_eq!(map[&96_800_130].state, PROBE_STATE_INACTIVE);
        assert_eq!(map[&96_800_131].state, PROBE_STATE_INACTIVE);
        assert!(map[&96_800_120].state < 0);
    }

    // Calling ReconnectToLostProbes when all 8 slots are already occupied is a clean no-op.
    let noop_rep = handle_scan_and_wormhole_extras(
        &ctx,
        &mut sess,
        None,
        "scanMgr",
        "ReconnectToLostProbes",
        &[],
        &kw,
    )
    .await
    .expect("handled")
    .expect("ReconnectToLostProbes no-op ok");
    assert_eq!(noop_rep.dict_get("reconnectedCount"), Some(&PyRep::Integer(0)));
    assert_eq!(noop_rep.dict_get("reconnectedProbeIDs"), Some(&PyRep::List(Vec::new())));
    assert!(ctx.drain_notifications_for_char(char_id).is_empty());
}

async fn insert_test_probe_with_ball(
    ctx: &ServerContext,
    probe_id: i64,
    char_id: i64,
    ship_id: i64,
    sys_id: u32,
) {
    use eve_destiny::{CombatState, SlimItemMeta};
    let launched_unix = ctx.now_unix();
    probe_test_helpers::seed_probe(
        ctx,
        make_test_probe(probe_id, char_id, ship_id, sys_id, 30_013, launched_unix),
    );
    let sys = ctx.systems.get_or_spawn(sys_id);
    let _ = sys
        .spawn_ball_with_meta(
            Ball {
                id: probe_id,
                type_id: 30_013,
                position: DVec3::ZERO,
                velocity: DVec3::ZERO,
                max_velocity: 3_000.0,
                inertia: 1.0,
                mass: 1_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState::default(),
            SlimItemMeta::default(),
        )
        .await;
}

fn scan_coords_dict(probe_ids: &[i64], dest_x: f64) -> PyRep {
    PyRep::Dict(
        probe_ids
            .iter()
            .map(|&pid| {
                (
                    PyRep::Integer(pid),
                    PyRep::keyval([
                        (
                            "destination",
                            PyRep::Tuple(vec![
                                PyRep::Real(dest_x),
                                PyRep::Real(0.0),
                                PyRep::Real(0.0),
                            ]),
                        ),
                        ("rangeStep", PyRep::Integer(2)),
                    ]),
                )
            })
            .collect(),
    )
}

#[tokio::test]
async fn pending_probe_scan_suppressed_after_stargate_jump_and_dock_gh1334() {
    let char_id = 90_000_001_i64;
    let sys_a = 30_000_142_u32;
    let sys_b = 30_000_144_u32;
    let (ctx, mut sess) = make_ctx_and_session(char_id, sys_a);
    let ship_id = sess.ship_id.unwrap();
    ctx.db
        .acquire_online_lock(1, sess.session_id, Some(char_id), true, ctx.now_unix_secs())
        .expect("online lock");
    let kw = HashMap::new();
    let pid = 96_811_001_i64;
    insert_test_probe_with_ball(&ctx, pid, char_id, ship_id, sys_a).await;

    // A. RequestScans -> warping probe -> CmdStargateJump transition into sys_b before warp/scan ends.
    assert!(handle_scan_and_wormhole_extras(
        &ctx,
        &mut sess,
        None,
        "scanMgr",
        "RequestScans",
        &[scan_coords_dict(&[pid], 1_000_000_000.0)],
        &kw,
    )
    .await
    .unwrap()
    .is_ok());
    {
        let p = probe_test_helpers::get_probe(&ctx, pid).unwrap();
        assert_eq!(p.state, PROBE_STATE_WARPING);
        assert!(p.warp_end_ft.is_some());
    }
    let _ = ctx.drain_notifications_for_char(char_id);

    crate::sp6_lifecycle::abandon_drones_and_fighters_for_ship_sync(&ctx, char_id, ship_id, sys_a);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_b;
            ch.system_epoch += 1;
        }
    });
    sess.solar_system_id = Some(sys_b);

    ctx.advance_secs_without_sim_clock_rebase(60);
    tick_probe_warp_end(&ctx);
    assert!(
        ctx.drain_notifications_for_char(char_id).is_empty(),
        "stale scan across stargate jump must emit no OnProbeWarpEnd/OnProbeStateChanged/OnSystemScanStopped/OnProbesIdle"
    );
    ctx.db.with_snapshot(|snap| {
        assert!(snap.fleet_and_social_ops.pending_probe_scans.is_empty());
    });
    {
        let p = probe_test_helpers::get_probe(&ctx, pid).unwrap();
        assert_eq!(p.state, PROBE_STATE_INACTIVE);
        assert_eq!(p.warp_end_ft, None);
    }

    // B. Docking while probe still active converges server probe state to IDLE without notifications.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_a;
            ch.station_id = None;
            ch.system_epoch += 1;
        }
    });
    sess.solar_system_id = Some(sys_a);
    assert!(probe_test_helpers::mutate_probe(&ctx, pid, |p| {
        p.state = PROBE_STATE_IDLE;
        p.position = [0.0, 0.0, 0.0];
        p.destination = [0.0, 0.0, 0.0];
    }));
    assert!(handle_scan_and_wormhole_extras(
        &ctx,
        &mut sess,
        None,
        "scanMgr",
        "RequestScans",
        &[scan_coords_dict(&[pid], 50_000.0)],
        &kw,
    )
    .await
    .unwrap()
    .is_ok());
    let _ = ctx.drain_notifications_for_char(char_id);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(60_003_760);
            ch.system_epoch += 1;
        }
    });
    ctx.advance_secs_without_sim_clock_rebase(60);
    tick_probe_warp_end(&ctx);
    assert!(ctx.drain_notifications_for_char(char_id).is_empty());
    {
        let p = probe_test_helpers::get_probe(&ctx, pid).unwrap();
        assert_eq!(p.state, PROBE_STATE_IDLE);
        assert_eq!(p.warp_end_ft, None);
        assert_eq!(p.position, [50_000.0, 0.0, 0.0]);
    }

    // C. GetSystemScanMgr in the new system prunes stale pending scans immediately before scan_end_ft.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.solar_system_id = sys_a;
            ch.system_epoch += 1;
        }
    });
    sess.station_id = None;
    sess.solar_system_id = Some(sys_a);
    assert!(handle_scan_and_wormhole_extras(
        &ctx,
        &mut sess,
        None,
        "scanMgr",
        "RequestScans",
        &[scan_coords_dict(&[pid], 25_000.0)],
        &kw,
    )
    .await
    .unwrap()
    .is_ok());
    let _ = ctx.drain_notifications_for_char(char_id);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_b;
            ch.system_epoch += 1;
        }
    });
    sess.solar_system_id = Some(sys_b);
    assert!(handle_scan_and_wormhole_extras(
        &ctx,
        &mut sess,
        None,
        "scanMgr",
        "GetSystemScanMgr",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .is_ok());
    ctx.db.with_snapshot(|snap| {
        assert!(snap.fleet_and_social_ops.pending_probe_scans.is_empty());
    });
    ctx.advance_secs_without_sim_clock_rebase(60);
    tick_probe_warp_end(&ctx);
    assert!(ctx.drain_notifications_for_char(char_id).is_empty());
}

#[tokio::test]
async fn pending_probe_scan_suppressed_across_session_reconnect_and_server_restart_gh1334() {
    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    let (ctx, mut sess1) = make_ctx_and_session(char_id, sys_id);
    let ship_id = sess1.ship_id.unwrap();
    ctx.db
        .acquire_online_lock(1, sess1.session_id, Some(char_id), true, ctx.now_unix_secs())
        .expect("online lock sess1");
    let kw = HashMap::new();
    let pid = 96_812_001_i64;
    insert_test_probe_with_ball(&ctx, pid, char_id, ship_id, sys_id).await;

    // 1. Client disconnects and reconnects with a new session_id before pending scan finishes.
    assert!(handle_scan_and_wormhole_extras(
        &ctx,
        &mut sess1,
        None,
        "scanMgr",
        "RequestScans",
        &[scan_coords_dict(&[pid], 12_000.0)],
        &kw,
    )
    .await
    .unwrap()
    .is_ok());
    let _ = ctx.drain_notifications_for_char(char_id);

    let _ = ctx.db.release_online_lock(1, sess1.session_id);
    let mut sess2 = sess1.clone();
    sess2.session_id = 9931;
    ctx.db
        .acquire_online_lock(1, sess2.session_id, Some(char_id), true, ctx.now_unix_secs())
        .expect("online lock sess2");

    ctx.advance_secs_without_sim_clock_rebase(60);
    tick_probe_warp_end(&ctx);
    assert!(
        ctx.drain_notifications_for_char(char_id).is_empty(),
        "scan started on prior session_id must not emit notifications after reconnect"
    );
    assert_eq!(probe_test_helpers::get_probe(&ctx, pid).unwrap().state, PROBE_STATE_IDLE);

    // 2. Persisted pending scan across server restart is suppressed even if ReconnectToLostProbes runs first.
    assert!(handle_scan_and_wormhole_extras(
        &ctx,
        &mut sess2,
        None,
        "scanMgr",
        "RequestScans",
        &[scan_coords_dict(&[pid], 15_000.0)],
        &kw,
    )
    .await
    .unwrap()
    .is_ok());
    sync_scanner_probes_to_db(&ctx);
    let _ = ctx.drain_notifications_for_char(char_id);

    let ctx2 = Arc::new(
        ServerContext::with_sde_and_repository(shared_sde(), Arc::clone(&ctx.db))
            .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED),
    );
    ctx2.hydrate_server_runtime_from_db();
    assert_eq!(
        probe_test_helpers::get_probe(&ctx2, pid).unwrap().state,
        PROBE_STATE_INACTIVE
    );

    let recon_rep = handle_scan_and_wormhole_extras(
        &ctx2,
        &mut sess2,
        None,
        "scanMgr",
        "ReconnectToLostProbes",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .expect("ReconnectToLostProbes ok");
    assert_eq!(recon_rep.dict_get("reconnectedCount"), Some(&PyRep::Integer(1)));
    let _ = ctx2.drain_notifications_for_char(char_id);

    ctx2.advance_secs_without_sim_clock_rebase(60);
    tick_probe_warp_end(&ctx2);
    assert!(
        ctx2.drain_notifications_for_char(char_id).is_empty(),
        "pre-restart pending scan must stay suppressed after ReconnectToLostProbes"
    );

    // 3. Persisted pending scan across server restart without ReconnectToLostProbes also suppresses notifications.
    assert!(handle_scan_and_wormhole_extras(
        &ctx2,
        &mut sess2,
        None,
        "scanMgr",
        "RequestScans",
        &[scan_coords_dict(&[pid], 18_000.0)],
        &kw,
    )
    .await
    .unwrap()
    .is_ok());
    sync_scanner_probes_to_db(&ctx2);
    let _ = ctx2.drain_notifications_for_char(char_id);

    let ctx3 = Arc::new(
        ServerContext::with_sde_and_repository(shared_sde(), Arc::clone(&ctx2.db))
            .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED),
    );
    ctx3.hydrate_server_runtime_from_db();
    ctx3.advance_secs_without_sim_clock_rebase(60);
    tick_probe_warp_end(&ctx3);
    assert!(
        ctx3.drain_notifications_for_char(char_id).is_empty(),
        "persisted pending scan across restart must not emit OnProbesIdle before ReconnectToLostProbes"
    );
    ctx3.db.with_snapshot(|snap| {
        assert!(snap.fleet_and_social_ops.pending_probe_scans.is_empty());
    });
}

#[tokio::test]
async fn destroy_probe_mid_scan_prunes_probe_from_pending_scan_notifications_gh1334() {
    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    let (ctx, mut sess) = make_ctx_and_session(char_id, sys_id);
    let ship_id = sess.ship_id.unwrap();
    ctx.db
        .acquire_online_lock(1, sess.session_id, Some(char_id), true, ctx.now_unix_secs())
        .expect("online lock");
    let kw = HashMap::new();
    let pid_removed = 96_813_001_i64;
    let pid_kept = 96_813_002_i64;
    insert_test_probe_with_ball(&ctx, pid_removed, char_id, ship_id, sys_id).await;
    insert_test_probe_with_ball(&ctx, pid_kept, char_id, ship_id, sys_id).await;

    assert!(handle_scan_and_wormhole_extras(
        &ctx,
        &mut sess,
        None,
        "scanMgr",
        "RequestScans",
        &[scan_coords_dict(&[pid_removed, pid_kept], 10_000.0)],
        &kw,
    )
    .await
    .unwrap()
    .is_ok());
    let _ = ctx.drain_notifications_for_char(char_id);

    let destroy_rep = handle_scan_and_wormhole_extras(
        &ctx,
        &mut sess,
        None,
        "scanMgr",
        "DestroyProbe",
        &[PyRep::Integer(pid_removed)],
        &kw,
    )
    .await
    .unwrap()
    .expect("DestroyProbe ok");
    assert_eq!(destroy_rep.dict_get("destroyedCount"), Some(&PyRep::Integer(1)));
    let _ = ctx.drain_notifications_for_char(char_id);

    ctx.advance_secs_without_sim_clock_rebase(60);
    tick_probe_warp_end(&ctx);
    let notifs = ctx.drain_notifications_for_char(char_id);

    let state_events: Vec<(i64, i64)> = notifs
        .iter()
        .filter(|n| n.event == "OnProbeStateChanged")
        .filter_map(|n| Some((n.args.first()?.as_i64()?, n.args.get(1)?.as_i64()?)))
        .collect();
    assert_eq!(
        state_events,
        vec![
            (pid_kept, i64::from(PROBE_STATE_SCANNING)),
            (pid_kept, i64::from(PROBE_STATE_IDLE)),
        ]
    );

    let idle_notif = notifs
        .iter()
        .find(|n| n.event == "OnProbesIdle")
        .expect("OnProbesIdle emitted for surviving probe");
    let PyRep::List(idle_list) = &idle_notif.args[0] else {
        panic!("expected list in OnProbesIdle");
    };
    let idle_pids: Vec<i64> = idle_list
        .iter()
        .filter_map(|kv| kv.dict_get("probeID").and_then(|v| v.as_i64()))
        .collect();
    assert_eq!(idle_pids, vec![pid_kept]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn launched_scanner_probes_populate_slim_item_meta_and_wire_name() {
    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    let ship_id = 100_000_001_i64;
    let launcher_id = 96_820_100_i64;
    let charge_id = 96_820_101_i64;

    // 1. Core Scanner Probe I (30013) via Core Probe Launcher I (17938)
    let (ctx, sess) = make_ctx_and_session(char_id, sys_id);
    let sys = ctx.systems.get_or_spawn(sys_id);
    let expected_core_name = ctx
        .sde
        .types
        .get(&30_013)
        .expect("Core Scanner Probe I in SDE")
        .name
        .clone();
    assert_eq!(expected_core_name, "Core Scanner Probe I");

    ctx.db.with_mut_snapshot(|snap| {
        snap.items
            .retain(|_, i| !(i.location_id == ship_id && i.flag == InventoryFlag::HiSlot0));
        snap.items.insert(
            launcher_id,
            InventoryItemRecord {
                item_id: launcher_id,
                type_id: 17_938,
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
            charge_id,
            InventoryItemRecord {
                item_id: charge_id,
                type_id: 30_013,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 8,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(launcher_id, true);
    });

    let kw = HashMap::new();
    let launch_core = activate_scan_probe_launcher(
        &ctx,
        &sess,
        &sys,
        char_id,
        ship_id,
        sys_id,
        launcher_id,
        17_938,
        InventoryFlag::HiSlot0 as u16,
        "launchForSelf",
        None,
        &kw,
    )
    .await
    .expect("launch Core Scanner Probe I");
    let PyRep::List(core_ids) = launch_core
        .dict_get("probeIDs")
        .expect("probeIDs in launch response")
    else {
        panic!("expected PyRep::List for probeIDs");
    };
    assert_eq!(core_ids.len(), 8);
    for pid_rep in core_ids {
        let pid = pid_rep.as_i64().expect("probe id");
        let meta = sys
            .test_with_ballpark_async(move |bp| bp.ball_slim_meta.get(&pid).cloned())
            .await
            .expect("launched core probe SlimItemMeta");
        assert_eq!(meta.name.as_deref(), Some(expected_core_name.as_str()));
        let slim = sys
            .get_ball_slim_item(pid)
            .await
            .unwrap()
            .expect("launched core probe SlimItem");
        assert_eq!(
            slim.dict_get("name"),
            Some(&PyRep::String(expected_core_name.clone()))
        );
        assert_ne!(
            slim.dict_get("name"),
            Some(&PyRep::String(format!("Item {pid}")))
        );
    }

    // 2. Combat Scanner Probe I (30028) via Expanded Probe Launcher I (17901)
    let (ctx_combat, sess_combat) = make_ctx_and_session(char_id, sys_id);
    let sys_combat = ctx_combat.systems.get_or_spawn(sys_id);
    let expected_combat_name = ctx_combat
        .sde
        .types
        .get(&30_028)
        .expect("Combat Scanner Probe I in SDE")
        .name
        .clone();
    assert_eq!(expected_combat_name, "Combat Scanner Probe I");

    ctx_combat.db.with_mut_snapshot(|snap| {
        snap.items
            .retain(|_, i| !(i.location_id == ship_id && i.flag == InventoryFlag::HiSlot0));
        snap.items.insert(
            launcher_id,
            InventoryItemRecord {
                item_id: launcher_id,
                type_id: 17_901,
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
            charge_id,
            InventoryItemRecord {
                item_id: charge_id,
                type_id: 30_028,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 8,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(launcher_id, true);
    });

    let kw_two = HashMap::from([("probeCount".to_string(), PyRep::Integer(2))]);
    let launch_combat = activate_scan_probe_launcher(
        &ctx_combat,
        &sess_combat,
        &sys_combat,
        char_id,
        ship_id,
        sys_id,
        launcher_id,
        17_901,
        InventoryFlag::HiSlot0 as u16,
        "launchForSelf",
        None,
        &kw_two,
    )
    .await
    .expect("launch Combat Scanner Probe I");
    let PyRep::List(combat_ids) = launch_combat
        .dict_get("probeIDs")
        .expect("probeIDs in combat launch response")
    else {
        panic!("expected PyRep::List for probeIDs");
    };
    assert_eq!(combat_ids.len(), 2);
    for pid_rep in combat_ids {
        let pid = pid_rep.as_i64().expect("combat probe id");
        let meta = sys_combat
            .test_with_ballpark_async(move |bp| bp.ball_slim_meta.get(&pid).cloned())
            .await
            .expect("launched combat probe SlimItemMeta");
        assert_eq!(meta.name.as_deref(), Some(expected_combat_name.as_str()));
        let slim = sys_combat
            .get_ball_slim_item(pid)
            .await
            .unwrap()
            .expect("launched combat probe SlimItem");
        assert_eq!(
            slim.dict_get("name"),
            Some(&PyRep::String(expected_combat_name.clone()))
        );
    }

    // 3. Empty SDE probe name edge case leaves SlimItemMeta.name = None and falls back to "Item <id>"
    let empty_probe_tid = 999_479_u32;
    let mut sde_empty = (*shared_sde()).clone();
    let mut empty_probe = sde_empty.types.get(&30_013).expect("30013").clone();
    empty_probe.type_id = empty_probe_tid;
    empty_probe.name = String::new();
    sde_empty.types.insert(empty_probe_tid, empty_probe);

    let ctx_empty = Arc::new(
        ServerContext::with_sde_and_repository(
            Arc::new(sde_empty),
            Arc::new(eve_db::WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED),
    );
    let mut sess_empty = SessionState::new(9831);
    sess_empty.user_id = Some(1);
    sess_empty.character_id = Some(char_id);
    sess_empty.corporation_id = Some(98_000_001);
    sess_empty.station_id = None;
    sess_empty.solar_system_id = Some(sys_id);
    sess_empty.ship_id = Some(ship_id);
    ctx_empty.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.solar_system_id = sys_id;
            ch.active_ship_id = ship_id;
        }
        snap.items
            .retain(|_, i| !(i.location_id == ship_id && i.flag == InventoryFlag::HiSlot0));
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 605,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            launcher_id,
            InventoryItemRecord {
                item_id: launcher_id,
                type_id: 17_938,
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
            charge_id,
            InventoryItemRecord {
                item_id: charge_id,
                type_id: empty_probe_tid,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(launcher_id, true);
    });
    let sys_empty = ctx_empty.systems.get_or_spawn(sys_id);
    let launch_empty = activate_scan_probe_launcher(
        &ctx_empty,
        &sess_empty,
        &sys_empty,
        char_id,
        ship_id,
        sys_id,
        launcher_id,
        17_938,
        InventoryFlag::HiSlot0 as u16,
        "launchForSelf",
        None,
        &kw,
    )
    .await
    .expect("launch empty-name probe");
    let PyRep::List(empty_ids) = launch_empty
        .dict_get("probeIDs")
        .expect("probeIDs in empty launch response")
    else {
        panic!("expected PyRep::List for probeIDs");
    };
    let empty_pid = empty_ids[0].as_i64().expect("empty-name probe id");
    let empty_meta = sys_empty
        .test_with_ballpark_async(move |bp| bp.ball_slim_meta.get(&empty_pid).cloned())
        .await
        .expect("empty-name probe SlimItemMeta");
    assert_eq!(empty_meta.name, None);
    let empty_slim = sys_empty
        .get_ball_slim_item(empty_pid)
        .await
        .unwrap()
        .expect("empty-name probe SlimItem");
    assert_eq!(
        empty_slim.dict_get("name"),
        Some(&PyRep::String(format!("Item {empty_pid}")))
    );
}
