//! Unit and integration tests for `pve_exploration_seeding`.

use super::*;
use crate::router::ServerContext;
use crate::services::pve_exploration::with_pve_exploration_reg;
use eve_db::clock::VirtualServerClock;
use eve_db::WorldRepository;
use eve_sde::{SdeRegistry, SolarSystemId};
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

#[test]
fn test_faction_and_site_catalog_tables_across_security_bands() {
    let sde = shared_sde();

    // Sample systems across highsec, lowsec, nullsec, and C1..C6 wormholes
    for sec in [0.9, 0.3, -0.5] {
        let anoms = anomaly_dungeons_for_system(&sde, 30_000_142, sec);
        assert_eq!(anoms.len(), 2);
        let (gid, gname) = ghost_site_dungeon_for_system(&sde, 30_000_142, sec, None);
        assert!(gid > 0 && !gname.is_empty());
        let (sid, sname) = sleeper_cache_dungeon_for_system(&sde, sec, None);
        assert!(sid > 0 && !sname.is_empty());
    }

    // Wormhole anomalies, ghost sites, and sleeper caches across C1..=C6
    for wh_class in [1_u8, 3_u8, 5_u8] {
        let wh_sys = sde
            .solar_systems
            .values()
            .find(|s| {
                crate::services::pve_exploration::wormhole_class_for_system(s.solar_system_id)
                    == Some(wh_class)
            })
            .map(|s| s.solar_system_id)
            .expect("wormhole system in SDE");
        let wh_anoms = anomaly_dungeons_for_system(&sde, wh_sys, -1.0);
        assert_eq!(wh_anoms.len(), 2);
        assert_eq!(wh_anoms[0].4, Some(wh_class));
        let (g_id, g_name) = ghost_site_dungeon_for_system(&sde, wh_sys, -1.0, Some(wh_class));
        assert!(g_id > 0 && g_name.contains("Superior"));
        let (s_id, s_name) = sleeper_cache_dungeon_for_system(&sde, -1.0, Some(wh_class));
        assert!(s_id > 0 && s_name.contains("Superior"));
    }

    // Exercise faction-distinct systems from SDE regions (Amarr, Minmatar, Gallente, Caldari)
    let mut seen_factions = std::collections::HashSet::new();
    for sys in sde.solar_systems.values() {
        if sys.solar_system_id >= 30_100_000 || sys.security_status < -1.0 {
            continue;
        }
        let fac = pirate_faction_for_system(&sde, sys.solar_system_id);
        let tag = match fac {
            PirateFaction::Guristas => "G",
            PirateFaction::BloodRaiders => "B",
            PirateFaction::Sansha => "S",
            PirateFaction::Serpentis => "Se",
            PirateFaction::AngelCartel => "A",
        };
        if seen_factions.insert(tag) {
            for r in [1_u8, 2, 4, 6, 8, 10] {
                let (did, dname) = ded_complex_for_rating(&sde, sys.solar_system_id, r);
                assert!(did > 0 && !dname.is_empty());
            }
            for sec in [0.9, 0.3, -0.5] {
                assert!(!anomaly_dungeons_for_system(&sde, sys.solar_system_id, sec).is_empty());
                let (gid, gname) =
                    ghost_site_dungeon_for_system(&sde, sys.solar_system_id, sec, None);
                assert!(gid > 0 && !gname.is_empty());
            }
            let npc_tid = pirate_npc_type_for_system(&sde, sys.solar_system_id);
            assert!(!(10_959..=10_963).contains(&npc_tid), "legacy non-existent NPC type_id {npc_tid} (#991)");
            assert!(
                sde.types.get(&npc_tid).is_some_and(|t| t.category_id == 11),
                "pirate NPC type_id {npc_tid} must exist in SDE with category_id == 11 (#991)"
            );
            let (loot_tid, faction_name) =
                pirate_commander_loot_for_system(&sde, sys.solar_system_id);
            assert!(loot_tid > 0 && !faction_name.is_empty());
        }
        if seen_factions.len() == 5 {
            break;
        }
    }
    assert_eq!(seen_factions.len(), 5);

    // Wave NPC ball builder & combat state builder
    let seed_db = Arc::new(WorldRepository::new_empty());
    let k_balls = build_wave_npc_balls(&sde, &seed_db, 30_000_142, 2, [0.0, 0.0, 0.0], None);
    assert_eq!(k_balls.len(), 2);
    let k_balls_2 = build_wave_npc_balls(&sde, &seed_db, 30_000_142, 2, [0.0, 0.0, 0.0], None);
    assert_eq!(k_balls_2.len(), 2);
    // PVE-213: dynamic alloc_entity_id produces strictly distinct ball IDs across calls
    let wave_ids: std::collections::HashSet<i64> =
        k_balls.iter().chain(k_balls_2.iter()).map(|b| b.id).collect();
    assert_eq!(wave_ids.len(), 4);
    assert!(!build_wave_npc_balls(&sde, &seed_db, 31_000_005, 1, [0.0, 0.0, 0.0], Some(1)).is_empty());
    assert!(!build_wave_npc_balls(&sde, &seed_db, 31_000_500, 3, [0.0, 0.0, 0.0], Some(3)).is_empty());
    assert!(!build_wave_npc_balls(&sde, &seed_db, 31_001_800, 4, [0.0, 0.0, 0.0], Some(5)).is_empty());

    let cs_real = build_type_combat_state_from_sde(&sde, 587);
    assert!(cs_real.max_shield_hp > 0.0);
    let cs_fallback = build_type_combat_state_from_sde(&sde, 999_999_999);
    assert!(cs_fallback.max_shield_hp >= 0.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_ensure_system_pve_sites_seeded_highsec_lowsec_nullsec_and_wh() {
    let sde = shared_sde();
    let db = Arc::new(WorldRepository::new_empty());
    db.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_776_200_000)));
    let ctx = ServerContext::with_sde_and_repository(sde.clone(), db);

    let lowsec_sys = sde
        .solar_systems
        .values()
        .filter(|s| {
            s.solar_system_id < 30_100_000
                && s.region_id != 10_000_070
                && wormhole_class_for_system(s.solar_system_id).is_none()
                && s.security_status > 0.0
                && s.security_status < 0.45
        })
        .min_by_key(|s| s.solar_system_id)
        .map(|s| s.solar_system_id)
        .unwrap_or(30_000_142);
    let nullsec_sys = sde
        .solar_systems
        .values()
        .filter(|s| {
            s.solar_system_id < 30_100_000
                && s.region_id != 10_000_070
                && wormhole_class_for_system(s.solar_system_id).is_none()
                && s.security_status <= 0.0
        })
        .min_by_key(|s| s.solar_system_id)
        .map(|s| s.solar_system_id)
        .unwrap_or(30_000_142);

    let test_systems: Vec<SolarSystemId> = vec![30_000_142, lowsec_sys, nullsec_sys, 31_000_005];
    for sys in &test_systems {
        if *sys == 31_000_005 {
            let _ = ctx.systems.get_or_spawn(*sys);
        }
        ensure_system_pve_sites_seeded(&ctx, *sys).await;
        // Calling a second time is idempotent
        ensure_system_pve_sites_seeded(&ctx, *sys).await;
    }

    with_pve_exploration_reg(&ctx, |reg| {
        for sys in &test_systems {
            assert!(reg.seeded_systems.get(sys).copied().unwrap_or(false));
            let sites = reg.sites_by_system.get(sys).expect("seeded sites");
            assert!(!sites.is_empty());
        }
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signal_tracker_register_seeds_offgrid_anoms_warp_works_and_cleared_sites_stay_cleared() {
    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    let sys_id: SolarSystemId = 30_000_142;
    let char_id = 90_000_001_i64;
    let ship_id = 995_001_i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.cosmic_anomalies.remove(&sys_id);
    });
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    sys_handle.try_spawn_ball_with_meta(
        Ball {
            id: ship_id,
            type_id: 587,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 350.0,
            inertia: 2.0,
            mass: 1_100_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
        ctx.build_ship_combat_state(char_id, ship_id, 587),
        ctx.build_ship_slim_meta(char_id, 587),
    );

    let mut sess = eve_machonet::SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        solar_system_id: Some(sys_id),
        ship_id: Some(ship_id),
        ..Default::default()
    };
    let kw = std::collections::HashMap::new();

    // Active subscriber + content maintenance tick seeds the live system cleanly without lazy RPC seeding.
    let _tick_rx = sys_handle.event_tx.subscribe();
    ctx.systems
        .run_content_maintenance_for_active_systems(ctx.now_unix())
        .expect("run content maintenance");

    let _ = crate::services::fleet_social_scanning::handle_scanning_and_wormholes(
        &ctx,
        &mut sess,
        "scanMgr",
        "SignalTrackerRegister",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .expect("SignalTrackerRegister");

    let anoms = ctx.db.with_snapshot(|s| {
        s.cosmic_anomalies
            .get(&sys_id)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|a| a.anomaly_id.starts_with("PVE-ANOM-"))
            .collect::<Vec<_>>()
    });
    assert!(!anoms.is_empty(), "SignalTrackerRegister must seed PVE-ANOM sites");
    for a in &anoms {
        let dist = DVec3::from_array(a.position).length();
        assert!(
            dist >= 10_000_000_000.0,
            "PVE-ANOM {} must be off-grid (>= 10e9 m), got {dist}",
            a.anomaly_id
        );
    }

    // CmdWarpToStuff("ep_instance", anom_id) succeeds (#730)
    let target_anom_id = anoms[0].anomaly_id.clone();
    let warp_rep = crate::services::space_warp_jump::handle(
        &ctx,
        &mut sess,
        None,
        "beyonce",
        "CmdWarpToStuff",
        &[
            eve_proto::PyRep::String("ep_instance".into()),
            eve_proto::PyRep::String(target_anom_id.clone()),
        ],
        &kw,
    )
    .await
    .unwrap()
    .expect("CmdWarpToStuff ep_instance");
    assert!(warp_rep.as_i64().is_some());

    // Cleared anomaly stays cleared on re-seed, and legacy near-Sun anomaly gets moved off-grid
    let second_anom_id = anoms.get(1).map(|a| a.anomaly_id.clone());
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(list) = snap.cosmic_anomalies.get_mut(&sys_id) {
            if let Some(first) = list.iter_mut().find(|a| a.anomaly_id == target_anom_id) {
                first.cleared = true;
            }
            if let Some(sec_id) = &second_anom_id {
                if let Some(sec) = list.iter_mut().find(|a| a.anomaly_id == *sec_id) {
                    sec.position = [150_000.0, 0.0, 0.0];
                }
            }
        }
    });
    with_pve_exploration_reg(&ctx, |reg| {
        reg.seeded_systems.remove(&sys_id);
        reg.sites_by_system.remove(&sys_id);
    });
    ensure_system_pve_sites_seeded(&ctx, sys_id).await;

    with_pve_exploration_reg(&ctx, |reg| {
        let sites = reg.sites_by_system.get(&sys_id).expect("re-seeded sites");
        assert!(
            !sites.iter().any(|s| s.site_id == target_anom_id),
            "cleared anomaly {target_anom_id} must not respawn"
        );
    });
    if let Some(sec_id) = second_anom_id {
        let upgraded_pos = ctx.db.with_snapshot(|s| {
            s.cosmic_anomalies
                .get(&sys_id)
                .and_then(|l| l.iter().find(|a| a.anomaly_id == sec_id))
                .map(|a| DVec3::from_array(a.position).length())
                .unwrap_or(0.0)
        });
        assert!(
            upgraded_pos >= 10_000_000_000.0,
            "legacy near-Sun anomaly must be upgraded off-grid, got {upgraded_pos}"
        );
    }
}

#[test]
fn synthetic_sde_covers_all_faction_fallbacks_ded_ratings_and_dungeon_name_lookup() {
    use eve_sde::{ConstellationInfo, DungeonTemplate, InvType, RegionInfo, SolarSystem};

    let mut sde = SdeRegistry::default();
    let cases = [
        (1u32, 101u32, "The Forge", Some(500_001u32), PirateFaction::Guristas),
        (2, 102, "Derelik", Some(500_003), PirateFaction::Sansha),
        (3, 103, "Kor-Azor", Some(500_003), PirateFaction::BloodRaiders),
        (4, 104, "Sinq Laison", Some(500_004), PirateFaction::Serpentis),
        (5, 105, "Heimatar", Some(500_002), PirateFaction::AngelCartel),
        (6, 106, "Lonetrek", None, PirateFaction::Guristas),
        (7, 107, "Everyshore", None, PirateFaction::Serpentis),
        (8, 108, "Bleak Lands", None, PirateFaction::BloodRaiders),
        (9, 109, "Scalding Pass", None, PirateFaction::AngelCartel),
    ];
    for (idx, (sys_id, reg_id, reg_name, fac, expected)) in cases.into_iter().enumerate() {
        let con_id = 200 + idx as u32;
        sde.regions.insert(
            reg_id,
            RegionInfo {
                region_id: reg_id,
                name: reg_name.into(),
                center: [0.0; 3],
                faction_id: fac,
                wormhole_class_id: None,
            },
        );
        sde.constellations.insert(
            con_id,
            ConstellationInfo {
                constellation_id: con_id,
                region_id: reg_id,
                name: format!("Con-{idx}"),
                center: [0.0; 3],
                faction_id: None,
                wormhole_class_id: None,
            },
        );
        sde.solar_systems.insert(
            sys_id,
            SolarSystem {
                solar_system_id: sys_id,
                region_id: reg_id,
                constellation_id: con_id,
                name: format!("Sys-{idx}"),
                security_status: 0.5,
                radius: 1.0e12,
                galactic_pos_ly: [0.0; 3],
                planet_ids: Vec::new(),
                stations: Vec::new(),
                wormhole_class_id: None,
            },
        );
        assert_eq!(pirate_faction_for_system(&sde, sys_id), expected);
    }
    // Unknown system falls back to Guristas
    assert_eq!(pirate_faction_for_system(&sde, 999_999_999), PirateFaction::Guristas);

    // Every DED rating arm across all 5 factions (sys 1..=5)
    for sys_id in 1..=5_u32 {
        for r in 1..=10_u8 {
            let (did, name) = ded_complex_for_rating(&sde, sys_id, r);
            assert!(did > 0 && !name.is_empty());
        }
        for sec in [0.8, 0.2, -0.4] {
            let anoms = anomaly_dungeons_for_system(&sde, sys_id, sec);
            assert_eq!(anoms.len(), 2);
        }
    }
    // Serpentis 2 vs 3 distinct, Angel 6..=10 distinct
    assert_ne!(ded_complex_for_rating(&sde, 4, 2).0, ded_complex_for_rating(&sde, 4, 3).0);
    assert_ne!(ded_complex_for_rating(&sde, 5, 6).0, ded_complex_for_rating(&sde, 5, 7).0);
    assert_ne!(ded_complex_for_rating(&sde, 5, 8).0, ded_complex_for_rating(&sde, 5, 9).0);
    assert_ne!(ded_complex_for_rating(&sde, 5, 9).0, ded_complex_for_rating(&sde, 5, 10).0);

    // Ghost site & Sleeper cache fallback when SDE lacks target ID (first no match, then name match)
    assert_eq!(
        ghost_site_dungeon_for_system(&sde, 1, 0.8, None),
        (5541, "Lesser Guristas Covert Research Facility".into())
    );
    assert_eq!(
        sleeper_cache_dungeon_for_system(&sde, 0.8, None),
        (5604, "Limited Sleeper Cache".into())
    );
    sde.dungeons.insert(
        99_001,
        DungeonTemplate {
            dungeon_id: 99_001,
            name: "  Lesser Guristas Covert Research Facility  ".into(),
            archetype_id: None,
            faction_id: None,
            difficulty: None,
        },
    );
    sde.dungeons.insert(
        99_002,
        DungeonTemplate {
            dungeon_id: 99_002,
            name: "Standard Sleeper Cache".into(),
            archetype_id: None,
            faction_id: None,
            difficulty: None,
        },
    );
    assert_eq!(ghost_site_dungeon_for_system(&sde, 1, 0.8, None).0, 99_001);
    assert_eq!(sleeper_cache_dungeon_for_system(&sde, 0.2, None).0, 99_002);

    // build_wave_npc_balls clamping and WH class 2/4/6
    let seed_db = Arc::new(WorldRepository::new_empty());
    assert_eq!(build_wave_npc_balls(&sde, &seed_db, 1, 0, [0.0; 3], Some(2)).len(), 2);
    assert_eq!(build_wave_npc_balls(&sde, &seed_db, 1, 9, [0.0; 3], Some(4)).len(), 4);
    assert_eq!(build_wave_npc_balls(&sde, &seed_db, 1, 3, [0.0; 3], Some(6))[0].type_id, 30_198);

    // Type in SDE without combat attributes uses radius.max(25.0) & defaults
    sde.types.insert(
        77_001,
        InvType {
            type_id: 77_001,
            group_id: 25,
            category_id: 6,
            name: "TestType".into(),
            mass: 1_000.0,
            volume: 100.0,
            capacity: 10.0,
            radius: 10.0,
            base_price: 0.0,
            published: true,
            portion_size: 1,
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
            tech_level: None,
            default_effect_id: None,
            description: String::new(),
            effect_ids: Vec::new(),
            default_attributes: std::collections::HashMap::new(),
        },
    );
    let cs = build_type_combat_state_from_sde(&sde, 77_001);
    assert_eq!(cs.max_shield_hp, 50.0);
    assert_eq!(cs.signature_radius, 25.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seeding_preserves_expeditions_emits_tracker_deltas_and_handles_special_wh() {
    let sde = shared_sde();
    let db = Arc::new(WorldRepository::with_demo_seed());
    db.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_776_200_000)));
    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    db.acquire_online_lock(1, 701, Some(char_id), true, 1_776_200_000)
        .expect("online lock");
    let ctx = ServerContext::with_sde_and_repository(sde.clone(), db);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.characters.get_mut(&char_id) {
            c.solar_system_id = sys_id;
        }
        snap.fleet_and_social_ops.signal_tracker_subs.insert(sys_id, vec![char_id]);
    });

    // Pre-insert an Expedition site; ensure_system_pve_sites_seeded must preserve it
    with_pve_exploration_reg(&ctx, |reg| {
        reg.sites_by_system.entry(sys_id).or_default().push(PveSiteInstance {
            site_id: "EXP-KEEP-1".into(),
            solar_system_id: sys_id,
            site_category: "Expedition".into(),
            ..Default::default()
        });
    });

    ensure_system_pve_sites_seeded(&ctx, sys_id).await;

    with_pve_exploration_reg(&ctx, |reg| {
        let sites = &reg.sites_by_system[&sys_id];
        assert!(sites.iter().any(|s| s.site_id == "EXP-KEEP-1"));
        assert!(sites.iter().any(|s| s.site_category == "DED"));
        assert!(sites.iter().any(|s| s.site_category == "Deadspace"));
        assert!(sites.iter().any(|s| s.site_category == "Ghost"));
        assert!(sites.iter().any(|s| s.site_category == "SleeperCache"));

        // PVE-213: newly seeded sites, cans, NPCs, and acceleration gates must use unique alloc_entity_id()s
        let mut allocated_ids = std::collections::HashSet::new();
        for site in sites.iter().filter(|s| s.site_id != "EXP-KEEP-1") {
            let sid = reg
                .site_instance_ids
                .get(&site.site_id)
                .copied()
                .expect("seeded site must have allocated ExplorationSiteId");
            assert!(sid.as_i64() > 0 && allocated_ids.insert(sid.as_i64()));
            if let Some(gate_id) = site.gate_ball_id {
                assert!(gate_id > 0 && allocated_ids.insert(gate_id));
            }
            for &can_id in &site.hackable_can_ids {
                assert!(can_id > 0 && allocated_ids.insert(can_id));
            }
            for &npc_id in &site.active_npc_ball_ids {
                assert!(npc_id > 0 && allocated_ids.insert(npc_id));
            }
        }
    });
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.cosmic_anomalies[&sys_id].is_empty());
        assert!(snap.cosmic_signatures[&sys_id].len() >= 5);
    });
    let notifs = ctx.drain_notifications_for_char(char_id);
    assert!(notifs.iter().any(|n| n.event == "OnSignalTrackerAnomalyUpdate" || n.event.contains("SignalTracker")));

    // Special C14..C18 wormhole system hits early-return branch in seed_special_wormhole_pve_sites
    if let Some(c14_sys) = sde
        .solar_systems
        .keys()
        .copied()
        .find(|&sid| (31_000_000..32_000_000).contains(&sid) && sid >= 31_002_600)
    {
        let _ = ctx.systems.get_or_spawn(c14_sys);
        ensure_system_pve_sites_seeded(&ctx, c14_sys).await;
        with_pve_exploration_reg(&ctx, |reg| {
            assert!(reg.seeded_systems.get(&c14_sys).copied().unwrap_or(false));
        });
    }
}

fn setup_live_pilot_repo_sys(
    sde: &Arc<SdeRegistry>,
    t0: u64,
    conn_id: u64,
    sys_id: SolarSystemId,
    char_id: i64,
    ship_id: i64,
) -> (Arc<WorldRepository>, ServerContext) {
    let db = Arc::new(WorldRepository::with_demo_seed());
    db.set_clock(Arc::new(VirtualServerClock::with_fixed_base(t0)));
    db.acquire_online_lock(1, conn_id, Some(char_id), true, t0).expect("online lock");
    let ctx = ServerContext::with_sde_and_repository(Arc::clone(sde), Arc::clone(&db));
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.characters.get_mut(&char_id) {
            (c.solar_system_id, c.station_id, c.structure_id, c.active_ship_id) =
                (sys_id, None, None, ship_id);
        }
        snap.cosmic_anomalies.remove(&sys_id);
        snap.cosmic_signatures.remove(&sys_id);
    });
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    sys_handle.try_spawn_ball_with_meta(
        Ball {
            id: ship_id,
            type_id: 587,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 350.0,
            inertia: 2.0,
            mass: 1_100_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
        ctx.build_ship_combat_state(char_id, ship_id, 587),
        ctx.build_ship_slim_meta(char_id, 587),
    );
    (db, ctx)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signal_tracker_register_before_tick_receives_live_anomaly_and_signature_deltas() {
    let sde = shared_sde();
    let (t0, kw) = (1_776_210_000_u64, std::collections::HashMap::new());
    let (char_id, ship_id) = (90_000_001_i64, 100_000_001_i64);

    for sys_id in [30_000_142_u32, 31_002_538_u32] {
        let (_db, ctx) = setup_live_pilot_repo_sys(&sde, t0, 702, sys_id, char_id, ship_id);
        let mut sess = eve_machonet::SessionState {
            user_id: Some(1),
            character_id: Some(char_id),
            solar_system_id: Some(sys_id),
            ship_id: Some(ship_id),
            ..Default::default()
        };
        let _ = crate::services::fleet_social_scanning::handle_scanning_and_wormholes(&ctx, &mut sess, "scanMgr", "SignalTrackerRegister", &[], &kw)
            .await.unwrap().expect("SignalTrackerRegister");
        let _ = ctx.drain_notifications_for_char(char_id);
        ctx.systems.run_content_maintenance_for_active_systems(t0 + 1).expect("tick maintenance");

        let notifs = ctx.drain_notifications_for_char(char_id);
        assert!(notifs.iter().any(|n| n.event == "OnSignalTrackerAnomalyUpdate"), "missing anomaly delta in {sys_id}");
        assert!(notifs.iter().any(|n| n.event == "OnSignalTrackerSignatureUpdate"), "missing signature delta in {sys_id}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_sync_seeding_serializes_per_system_without_duplicates() {
    let (sde, t0, sys_id) = (shared_sde(), 1_776_220_000_u64, 30_000_142_u32);
    let (_db, ctx) = setup_live_pilot_repo_sys(&sde, t0, 703, sys_id, 90_000_001, 100_000_001);

    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                barrier.wait();
                ctx.systems.run_content_maintenance_for_active_systems(t0 + 2).expect("concurrent sync maintenance");
            });
        }
    });

    with_pve_exploration_reg(&ctx, |reg| {
        assert_eq!(reg.seeded_systems.get(&sys_id).copied(), Some(true));
        let sites = &reg.sites_by_system[&sys_id];
        let mut unique_ids = std::collections::HashSet::new();
        for s in sites {
            assert!(unique_ids.insert(s.site_id.clone()), "duplicate site_id {}", s.site_id);
        }
        assert_eq!(sites.iter().filter(|s| s.site_category == "Deadspace").count(), 1);
    });
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            snap.dungeon_runtime.instances.values().filter(|i| i.solar_system_id == sys_id).count(),
            1,
            "concurrent sync seeding must create exactly one DSG DungeonRuntimeInstance"
        );
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_rehydration_syncs_combat_runtime_persists_dsg_and_rebuilds_ai_entities() {
    let (sde, t0, sys_id) = (shared_sde(), 1_776_230_000_u64, 30_000_142_u32);
    let (db, dsg_npc_ids, fallback_k_npc_id, fallback_wh_npc_id) = {
        let (db, ctx1) = setup_live_pilot_repo_sys(&sde, t0, 704, sys_id, 90_000_001, 100_000_001);
        ctx1.systems.run_content_maintenance_for_active_systems(t0 + 2).expect("seed exploration & DSG dungeon");

        let dsg_npcs: Vec<i64> = ctx1.db.with_snapshot(|snap| {
            snap.dungeon_runtime.instances.values()
                .filter(|i| i.solar_system_id == sys_id)
                .flat_map(|i| i.rooms.iter())
                .flat_map(|r| r.npc_groups.iter())
                .flat_map(|g| g.npc_ball_ids.iter().copied())
                .collect()
        });
        assert!(!dsg_npcs.is_empty(), "DSG must persist NPC ball IDs");
        for &bid in &dsg_npcs {
            assert!(
                crate::services::combat_crimewatch::has_extended_npc(&ctx1, sys_id, bid),
                "DSG NPC {bid} must register in combat runtime"
            );
        }
        let (fb_k, fb_wh) = (889_100_001_i64, 889_100_002_i64);
        with_pve_exploration_reg(&ctx1, |reg| {
            let sites = reg.sites_by_system.entry(sys_id).or_default();
            sites.push(PveSiteInstance {
                site_id: "REHYDRATE-FB-K".into(), solar_system_id: sys_id, site_category: "Combat".into(),
                position: [12_000_000.0, 0.0, 0.0], current_wave: 1, active_npc_ball_ids: vec![fb_k],
                npc_guards_spawned: true, created_unix: t0, lifetime_seconds: 86_400, ..Default::default()
            });
            sites.push(PveSiteInstance {
                site_id: "REHYDRATE-FB-WH".into(), solar_system_id: sys_id, site_category: "WormholeCombat".into(),
                wormhole_class: Some(3), position: [-12_000_000.0, 0.0, 0.0], current_wave: 1,
                active_npc_ball_ids: vec![fb_wh], npc_guards_spawned: true, created_unix: t0,
                lifetime_seconds: 86_400, ..Default::default()
            });
        });
        assert!(ctx1.systems.stop_system(sys_id).await);
        ctx1.sync_runtime_to_db();
        (db, dsg_npcs, fb_k, fb_wh)
    };

    // Restart sharing persisted WorldRepository: DSG NPCs hydrate from DB; fallback WH NPC stays absent until wake.
    let ctx2 = ServerContext::with_sde_and_repository(sde, Arc::clone(&db));
    for &bid in &dsg_npc_ids {
        assert!(
            crate::services::combat_crimewatch::has_extended_npc(&ctx2, sys_id, bid),
            "persisted DSG NPC {bid} must survive restart"
        );
    }
    assert!(
        !crate::services::combat_crimewatch::has_extended_npc(&ctx2, sys_id, fallback_k_npc_id)
            && !crate::services::combat_crimewatch::has_extended_npc(
                &ctx2,
                sys_id,
                fallback_wh_npc_id
            )
    );

    ctx2.systems.arm_force_publish_wouldblock_for_test();
    assert!(
        ctx2.systems.wake_for_session_arrival_async(sys_id, crate::system_actor::SessionArrivalWakeReason::Jump).await.is_err(),
        "aborted wake must return Err"
    );
    assert!(!crate::services::combat_crimewatch::has_extended_npc(
        &ctx2,
        sys_id,
        fallback_wh_npc_id
    ));

    let (e_restart, c_restart) = (ctx2.db.state_epoch(), ctx2.db.tx_commit_count());
    let rehydrated = ctx2.systems
        .wake_for_session_arrival_async(sys_id, crate::system_actor::SessionArrivalWakeReason::Jump)
        .await.expect("restart rehydration wake");
    assert_eq!((ctx2.db.state_epoch(), ctx2.db.tx_commit_count()), (e_restart, c_restart), "rehydrate must perform 0 DB writes");
    for &bid in &dsg_npc_ids {
        assert!(
            crate::services::combat_crimewatch::has_extended_npc(&ctx2, sys_id, bid)
                && rehydrated.view().balls.contains_key(&bid)
        );
    }
    assert!(
        !crate::services::combat_crimewatch::has_extended_npc(&ctx2, sys_id, fallback_k_npc_id),
        "non-WH fallback spawns passive ball without AI"
    );
    assert!(crate::services::combat_crimewatch::has_extended_npc(
        &ctx2,
        sys_id,
        fallback_wh_npc_id
    ));
    assert!(rehydrated.view().balls.contains_key(&fallback_k_npc_id));
    assert!(rehydrated.view().balls.contains_key(&fallback_wh_npc_id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bf06_unified_claim_serializes_async_and_sync_seeders_and_live_reentrant_wh() {
    let ctx = ServerContext::with_sde_and_repository(shared_sde(), Arc::new(WorldRepository::new_empty()));
    let (sys_a, sys_b): (SolarSystemId, SolarSystemId) = (30_000_142, 30_000_144);

    let guard_a = try_claim_exploration_seed(&ctx.db, sys_a).expect("initial sync claim");
    assert!(try_claim_exploration_seed(&ctx.db, sys_a).is_none());
    let guard_b = try_claim_exploration_seed(&ctx.db, sys_b).expect("distinct system claim");
    drop(guard_b);

    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let db_cl = Arc::clone(&ctx.db);
    let waiter = tokio::spawn(async move {
        let _async_guard = acquire_exploration_seed_async(&db_cl, sys_a).await;
        let _ = tx.send(());
    });
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    assert!(rx.try_recv().is_err(), "async waiter must stay blocked while sync claim held");
    drop(guard_a);
    tokio::time::timeout(std::time::Duration::from_secs(2), rx).await.expect("wakes").expect("tx");
    waiter.await.expect("waiter task join");

    let shat_sys = ctx.sde.solar_systems.keys().copied().find(|&sid| {
        let (cls, _, shat, _) = crate::services::wormhole_lifecycle_ops::system_wormhole_profile_sde(&ctx.sde, sid);
        (1..=6).contains(&cls) && shat
    }).unwrap_or(31_002_510);
    let _ = ctx.systems.get_or_spawn(shat_sys);
    tokio::time::timeout(std::time::Duration::from_secs(5), ensure_system_pve_sites_seeded(&ctx, shat_sys))
        .await.expect("must not self-deadlock on special WH");
    with_pve_exploration_reg(&ctx, |reg| assert_eq!(reg.seeded_systems.get(&shat_sys), Some(&true)));
}

#[tokio::test]
async fn reseed_preserves_active_non_expedition_sites_without_prefix_sniffing_or_duplication() {
    let sde = shared_sde();
    let db = Arc::new(WorldRepository::new_empty());
    let ctx = ServerContext::with_sde_and_repository(sde, db);
    ctx.set_clock(Arc::new(eve_db::clock::VirtualServerClock::with_fixed_base(1_776_500_000)));
    let sys_id: SolarSystemId = 30_000_142;
    let _sys_h = ctx.systems.get_or_spawn(sys_id);

    ensure_system_pve_sites_seeded(&ctx, sys_id).await;

    // Advance one seeded CombatAnomaly to Wave 2, add a custom non-SHK/non-GHK live site,
    // plus a cleared site and an expired site, then clear `seeded_systems` and re-seed (`PVE-155`).
    let (active_anom_id, active_anom_npcs) = with_pve_exploration_reg(&ctx, |reg| {
        let now = crate::services::pve_exploration::now_sec(reg);
        let sites = reg.sites_by_system.get_mut(&sys_id).expect("seeded sites");
        let anom = sites
            .iter_mut()
            .find(|s| s.site_category == "CombatAnomaly")
            .expect("combat anomaly");
        anom.current_wave = 2;
        let saved = (anom.site_id.clone(), anom.active_npc_ball_ids.clone());
        sites.push(PveSiteInstance {
            site_id: "CUSTOM-LIVE-NONPREFIX".into(),
            dungeon_id: 2134,
            dungeon_name: "Active Custom Site".into(),
            solar_system_id: sys_id,
            site_category: "CombatSignature".into(),
            position: [12_000_000_000.0, 0.0, 0.0],
            current_wave: 2,
            total_waves: 3,
            created_unix: now,
            lifetime_seconds: 86_400,
            ..Default::default()
        });
        sites.push(PveSiteInstance {
            site_id: "CUSTOM-CLEARED".into(),
            dungeon_id: 2134,
            dungeon_name: "Already Cleared".into(),
            solar_system_id: sys_id,
            site_category: "CombatAnomaly".into(),
            cleared: true,
            created_unix: now,
            lifetime_seconds: 86_400,
            ..Default::default()
        });
        sites.push(PveSiteInstance {
            site_id: "CUSTOM-EXPIRED".into(),
            dungeon_id: 2134,
            dungeon_name: "Expired Site".into(),
            solar_system_id: sys_id,
            site_category: "CombatAnomaly".into(),
            created_unix: now.saturating_sub(100_000),
            lifetime_seconds: 3_600,
            ..Default::default()
        });
        reg.seeded_systems.remove(&sys_id);
        saved
    });

    ensure_system_pve_sites_seeded(&ctx, sys_id).await;

    read_pve_exploration_reg(&ctx, |reg| {
        let sites = reg.sites_by_system.get(&sys_id).expect("re-seeded sites");
        let matching_anoms: Vec<_> = sites.iter().filter(|s| s.site_id == active_anom_id).collect();
        assert_eq!(matching_anoms.len(), 1, "active anomaly must not be duplicated on re-seed");
        assert_eq!(matching_anoms[0].current_wave, 2, "in-progress wave must survive re-seed");
        assert_eq!(matching_anoms[0].active_npc_ball_ids, active_anom_npcs);
        assert!(
            sites.iter().any(|s| s.site_id == "CUSTOM-LIVE-NONPREFIX"),
            "active non-expedition site without SHK-/GHK- prefix must survive re-seed"
        );
        assert!(!sites.iter().any(|s| s.site_id == "CUSTOM-CLEARED"), "cleared sites pruned on re-seed");
        assert!(!sites.iter().any(|s| s.site_id == "CUSTOM-EXPIRED"), "expired sites pruned on re-seed");
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kspace_and_wh_seeded_hackable_containers_persist_positions_spawn_balls_and_rehydrate_gh1777() {
    use crate::services::pve_exploration_seeding::ensure_system_pve_sites_seeded;
    use crate::system_actor::SessionArrivalWakeReason;

    let sde = shared_sde();
    let t0 = 1_776_600_000_u64;
    // Test both Jita highsec (30_000_142) and a standard wormhole system (31_000_005).
    for (conn_id, sys_id) in [(801_u64, 30_000_142_u32), (802_u64, 31_000_005_u32)] {
        let (_db, ctx) = setup_live_pilot_repo_sys(&sde, t0, conn_id, sys_id, 90_000_001, 100_000_001);
        let sys_h = ctx.systems.get_handle(sys_id).expect("system handle");

        ensure_system_pve_sites_seeded(&ctx, sys_id).await;

        let sites_with_cans: Vec<(String, String, [f64; 3], Vec<i64>)> = read_pve_exploration_reg(&ctx, |reg| {
            reg.sites_by_system
                .get(&sys_id)
                .expect("seeded sites")
                .iter()
                .filter(|s| !s.hackable_can_ids.is_empty())
                .map(|s| (s.site_id.clone(), s.site_category.clone(), s.position, s.hackable_can_ids.clone()))
                .collect()
        });
        assert!(!sites_with_cans.is_empty(), "sys {sys_id} must seed hackable exploration sites");

        let mut expected_cans = Vec::new();
        for (site_id, cat, site_pos, can_ids) in &sites_with_cans {
            assert_eq!(can_ids.len(), 3, "{sys_id}/{site_id} ({cat}) must allocate 3 hackable cans");
            let site_v = DVec3::from_array(*site_pos);
            let mut positions = Vec::with_capacity(can_ids.len());
            for &cid in can_ids {
                let (item, pos) = ctx.db.with_snapshot(|snap| {
                    (
                        snap.items.get(&cid).cloned(),
                        snap.item_positions.get(&cid).copied(),
                    )
                });
                let item = item.unwrap_or_else(|| panic!("sys {sys_id} missing DB item for can {cid} ({site_id})"));
                assert_eq!(item.location_id, i64::from(sys_id));
                let pos = pos.unwrap_or_else(|| panic!("sys {sys_id} missing item_positions for can {cid} ({site_id})"));
                let pos_v = DVec3::from_array(pos);
                let dist_to_site = pos_v.distance(site_v);
                assert!(
                    (100.0..=3_000.0).contains(&dist_to_site),
                    "can {cid} in {site_id} must cluster around site pos (dist={dist_to_site}m)"
                );
                for prev in &positions {
                    assert!(
                        pos_v.distance(*prev) >= 500.0,
                        "cans in {site_id} must have distinct clustered coordinates"
                    );
                }
                positions.push(pos_v);

                let (_, ball) = sys_h
                    .get_ball_snapshot(cid)
                    .await
                    .expect("ball query")
                    .unwrap_or_else(|| panic!("sys {sys_id} missing live Ballpark ball for can {cid} ({site_id})"));
                assert_eq!(ball.type_id, item.type_id);
                assert_eq!(ball.mode, MovementMode::Stop);
                assert_eq!(ball.position, pos_v);
                let ball_type_id = ball.type_id;

                let (group_id, category_id, is_hib_block) = sys_h
                    .test_with_ballpark_async(move |bp| {
                        let meta = eve_destiny::wire::resolve_slim_item_meta(Some(bp), &ball);
                        (meta.group_id, meta.category_id, bp.is_hibernation_blocking_ball(cid))
                    })
                    .await;
                let sde_ty = sde
                    .types
                    .get(&ball_type_id)
                    .unwrap_or_else(|| panic!("can {cid} type {ball_type_id} must exist in SDE"));
                assert!(
                    eve_sde::classification::is_container_type(&sde, ball_type_id),
                    "can {cid} type {ball_type_id} must belong to an SDE container group"
                );
                assert!(
                    eve_sde::classification::classify_npc_type(&sde, ball_type_id)
                        .is_some_and(|k| !k.is_attackable()),
                    "can {cid} type {ball_type_id} must be a non-attackable entity container"
                );
                assert_eq!(group_id, sde_ty.group_id, "can {cid} slim group_id must match SDE");
                assert_eq!(category_id, sde_ty.category_id, "can {cid} slim category_id must match SDE");
                assert!(!is_hib_block, "can {cid} must not block empty-system hibernation");

                expected_cans.push((cid, item.type_id, pos_v));
            }
        }

        // Remove temporary pilot ship so we can test hibernation + zero-DB-write reactivation.
        let _ = sys_h.remove_ball(100_000_001).await;
        let _ = sys_h.step_manual(1.0).await;
        assert!(sys_h.is_hibernated(), "seeded hackable cans must leave empty sys {sys_id} hibernated");
        assert!(ctx.systems.stop_system(sys_id).await);

        let (ep0, cm0) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());
        let h_re = ctx
            .systems
            .wake_for_session_arrival_async(sys_id, SessionArrivalWakeReason::Undock)
            .await
            .expect("reactivate seeded exploration system");
        assert_eq!(ctx.db.state_epoch(), ep0, "rehydration must perform 0 DB writes");
        assert_eq!(ctx.db.tx_commit_count(), cm0, "rehydration must perform 0 DB writes");

        for (cid, tid, expected_pos) in expected_cans {
            let (_, ball) = h_re
                .get_ball_snapshot(cid)
                .await
                .expect("rehydrated ball query")
                .unwrap_or_else(|| panic!("sys {sys_id} missing rehydrated Ballpark ball for can {cid}"));
            assert_eq!(ball.type_id, tid);
            assert_eq!(ball.position, expected_pos);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expired_exploration_site_prune_cleans_hackable_containers_items_positions_and_balls() {
    use crate::services::pve_exploration::{
        expire_and_prune_site_in_reg, finalize_expired_site_prune_core,
    };
    use crate::services::pve_exploration_seeding::ensure_system_pve_sites_seeded;

    let sde = shared_sde();
    let t0 = 1_776_700_000_u64;
    let sys_id: SolarSystemId = 30_000_142;
    let (_db, ctx) = setup_live_pilot_repo_sys(&sde, t0, 811, sys_id, 90_000_011, 100_000_011);
    let sys_h = ctx.systems.get_handle(sys_id).expect("system handle");

    ensure_system_pve_sites_seeded(&ctx, sys_id).await;

    let (target_site_id, old_can_ids) = with_pve_exploration_reg(&ctx, |reg| {
        let sites = reg.sites_by_system.get_mut(&sys_id).expect("seeded sites");
        let site = sites
            .iter_mut()
            .find(|s| s.site_id == format!("DAT-{sys_id}"))
            .expect("seeded Data site");
        assert_eq!(site.hackable_can_ids.len(), 3);
        site.created_unix = t0.saturating_sub(site.lifetime_seconds + 10);
        (site.site_id.clone(), site.hackable_can_ids.clone())
    });

    for &cid in &old_can_ids {
        assert!(sys_h.get_ball_snapshot(cid).await.unwrap().is_some());
        ctx.db.with_snapshot(|snap| {
            assert!(snap.items.contains_key(&cid));
            assert!(snap.item_positions.contains_key(&cid));
        });
    }

    let pruned = with_pve_exploration_reg(&ctx, |reg| {
        expire_and_prune_site_in_reg(reg, sys_id, &target_site_id, t0)
            .expect("expired site must prune")
    });
    assert_eq!(pruned.drained_can_ids, old_can_ids);
    let _ = finalize_expired_site_prune_core(&ctx.db, &ctx.systems, pruned).await;

    read_pve_exploration_reg(&ctx, |reg| {
        let site = reg.sites_by_system[&sys_id]
            .iter()
            .find(|s| s.site_id == target_site_id)
            .expect("site entry");
        assert!(site.cleared);
        assert!(site.hackable_can_ids.is_empty());
    });
    for &cid in &old_can_ids {
        assert!(
            sys_h.get_ball_snapshot(cid).await.unwrap().is_none(),
            "expired site container ball {cid} must be despawned from Ballpark"
        );
        ctx.db.with_snapshot(|snap| {
            assert!(!snap.items.contains_key(&cid), "expired container item {cid} must be deleted");
            assert!(
                !snap.item_positions.contains_key(&cid),
                "expired container position {cid} must be deleted"
            );
        });
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reseed_evicts_dropped_site_hackable_containers_from_db_and_ballpark_without_stacking() {
    use crate::services::pve_content_providers::ActivationBallSink;
    use crate::services::pve_exploration_seeding::{
        ensure_system_pve_sites_seeded, seed_exploration_sites_in_activation,
    };

    let sde = shared_sde();
    let t0 = 1_776_750_000_u64;

    // 1. Async re-seed path in K-space (30_000_142).
    {
        let (_db, ctx) = setup_live_pilot_repo_sys(&sde, t0, 812, 30_000_142, 90_000_012, 100_000_012);
        let sys_id = 30_000_142_u32;
        let sys_h = ctx.systems.get_handle(sys_id).expect("system handle");
        ensure_system_pve_sites_seeded(&ctx, sys_id).await;

        let (site_id, old_cans) = with_pve_exploration_reg(&ctx, |reg| {
            let sites = reg.sites_by_system.get_mut(&sys_id).expect("seeded sites");
            let site = sites
                .iter_mut()
                .find(|s| s.site_id == format!("DAT-{sys_id}"))
                .expect("Data site");
            site.cleared = true;
            let old = site.hackable_can_ids.clone();
            reg.seeded_systems.remove(&sys_id);
            (site.site_id.clone(), old)
        });
        assert_eq!(old_cans.len(), 3);

        ensure_system_pve_sites_seeded(&ctx, sys_id).await;

        let new_cans = read_pve_exploration_reg(&ctx, |reg| {
            let matching: Vec<_> = reg.sites_by_system[&sys_id]
                .iter()
                .filter(|s| s.site_id == site_id)
                .collect();
            assert_eq!(matching.len(), 1);
            assert!(!matching[0].cleared);
            matching[0].hackable_can_ids.clone()
        });
        assert_eq!(new_cans.len(), 3);
        for &old_cid in &old_cans {
            assert!(!new_cans.contains(&old_cid));
            assert!(
                sys_h.get_ball_snapshot(old_cid).await.unwrap().is_none(),
                "re-seed must despawn dropped site container ball {old_cid}"
            );
            ctx.db.with_snapshot(|snap| {
                assert!(!snap.items.contains_key(&old_cid));
                assert!(!snap.item_positions.contains_key(&old_cid));
            });
        }
        for &new_cid in &new_cans {
            assert!(sys_h.get_ball_snapshot(new_cid).await.unwrap().is_some());
            ctx.db.with_snapshot(|snap| {
                assert!(snap.items.contains_key(&new_cid));
                assert!(snap.item_positions.contains_key(&new_cid));
            });
        }
    }

    // 2. Sync activation re-seed path (`ActivationBallSink::LiveHandle`) in standard WH (31_000_005).
    {
        let (_db, ctx) = setup_live_pilot_repo_sys(&sde, t0, 813, 31_000_005, 90_000_013, 100_000_013);
        let sys_id = 31_000_005_u32;
        let sys_h = ctx.systems.get_handle(sys_id).expect("system handle");
        ensure_system_pve_sites_seeded(&ctx, sys_id).await;

        let (site_id, old_cans) = with_pve_exploration_reg(&ctx, |reg| {
            let sites = reg.sites_by_system.get_mut(&sys_id).expect("seeded sites");
            let site = sites
                .iter_mut()
                .find(|s| s.site_id == format!("REL-{sys_id}"))
                .expect("Relic site");
            site.cleared = true;
            let old = site.hackable_can_ids.clone();
            reg.seeded_systems.remove(&sys_id);
            (site.site_id.clone(), old)
        });
        assert_eq!(old_cans.len(), 3);

        let mut sink = ActivationBallSink::from_live_handle_parts(
            sys_id,
            &ctx.systems,
            &sys_h,
            &ctx.sde,
            t0,
        );
        seed_exploration_sites_in_activation(
            &mut sink,
            &ctx.sde,
            &ctx.db,
            &ctx.systems,
            &ctx.mechanic_rng,
        );

        let new_cans = read_pve_exploration_reg(&ctx, |reg| {
            reg.sites_by_system[&sys_id]
                .iter()
                .find(|s| s.site_id == site_id)
                .expect("reseeded Relic site")
                .hackable_can_ids
                .clone()
        });
        assert_eq!(new_cans.len(), 3);
        for &old_cid in &old_cans {
            assert!(!new_cans.contains(&old_cid));
            assert!(
                sys_h.get_ball_snapshot(old_cid).await.unwrap().is_none(),
                "activation re-seed must despawn dropped container ball {old_cid}"
            );
            ctx.db.with_snapshot(|snap| {
                assert!(!snap.items.contains_key(&old_cid));
                assert!(!snap.item_positions.contains_key(&old_cid));
            });
        }
        for &new_cid in &new_cans {
            assert!(sys_h.get_ball_snapshot(new_cid).await.unwrap().is_some());
        }
    }
}
