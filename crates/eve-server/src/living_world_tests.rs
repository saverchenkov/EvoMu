//! Unit tests for 3-tier LOD living-world director, faction resolution, interdiction, and NPC mining (`living_world`).

use super::*;
use crate::system_actor::SystemRegistry;
use eve_db::clock::VirtualServerClock;
use eve_db::WorldRepository;
use eve_destiny::MovementMode;
use eve_sde::SdeRegistry;
use glam::DVec3;
use std::sync::Arc;

fn build_living_world_fixture() -> (Arc<SdeRegistry>, Arc<WorldRepository>, Arc<SystemRegistry>) {
    let mut sde = SdeRegistry::with_canonical_seed();
    let template_sys = sde
        .solar_systems
        .get(&30_000_142)
        .expect("Jita present in canonical SDE")
        .clone();
    let template_const = sde
        .constellations
        .get(&template_sys.constellation_id)
        .expect("Jita constellation present")
        .clone();

    // Add synthetic empire constellations + systems for Minmatar (500_002), Amarr (500_003),
    // Gallente (500_004), plus an unowned nullsec system (faction_id = None).
    let synthetic = [
        (30_900_002u32, 20_900_002u32, 60_900_002i64, Some(500_002u32)),
        (30_900_003u32, 20_900_003u32, 60_900_003i64, Some(500_003u32)),
        (30_900_004u32, 20_900_004u32, 60_900_004i64, Some(500_004u32)),
        (30_900_099u32, 20_900_099u32, 60_900_099i64, None),
    ];
    for (sys_id, const_id, st_id, faction_id) in synthetic {
        let mut c = template_const.clone();
        c.constellation_id = const_id;
        c.faction_id = faction_id;
        if faction_id.is_none() {
            c.region_id = 10_900_099;
        }
        sde.constellations.insert(const_id, c);

        let mut sys = template_sys.clone();
        sys.solar_system_id = sys_id;
        sys.constellation_id = const_id;
        if faction_id.is_none() {
            sys.region_id = 10_900_099;
        }
        if let Some(st) = sys.stations.first_mut() {
            st.station_id = st_id;
            st.solar_system_id = sys_id;
            st.constellation_id = const_id;
            st.region_id = sys.region_id;
            st.owner_faction_id = faction_id.map(|f| f as i64);
            st.owner_corporation_id = 0;
            sde.stations.insert(st_id, st.clone());
        }
        sde.solar_systems.insert(sys_id, sys);
    }

    // Clamp Venture (32880) Mining Hold (attr 1556) & capacity + Miner I (483) attributes.
    if let Some(t) = sde.types.get_mut(&32880) {
        t.capacity = 500.0; // 5,000 units of Veldspar (0.1 m3)
        t.default_attributes.insert(1556, 500.0);
        t.default_attributes.insert(102, 2.0);
        t.default_attributes.insert(3239, 100.0);
    }
    if let Some(t) = sde.types.get_mut(&483) {
        t.default_attributes.insert(77, 250.0);
        t.default_attributes.insert(73, 5_000.0);
    }

    let sde = Arc::new(sde);
    let db = Arc::new(WorldRepository::new_empty());
    db.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_760_000_000)));
    let _ = crate::world_seeder::seed_dual_anchor_markets(&db, &sde);
    let systems = Arc::new(SystemRegistry::with_sde_and_db(sde.clone(), db.clone()));
    (sde, db, systems)
}

#[test]
fn sde_ball_combat_and_faction_hull_resolution() {
    let (sde, _, _) = build_living_world_fixture();

    let (known_ball, known_combat) =
        sde_ball_and_combat(&sde, 42, 648, DVec3::new(100.0, 200.0, 300.0));
    assert_eq!(known_ball.id, 42);
    assert_eq!(known_ball.type_id, 648);
    assert_eq!(known_ball.mode, MovementMode::Stop);
    assert!(known_ball.mass >= 1_000.0);
    assert!(known_ball.max_velocity >= 1.0);
    assert!(known_combat.max_shield_hp >= 1.0);

    // Unknown type_id exercises fallback ball & combat parameters.
    let (fallback_ball, fallback_combat) =
        sde_ball_and_combat(&sde, 99, 999_999_999, DVec3::ZERO);
    assert_eq!(fallback_ball.mass, 1_200_000.0);
    assert_eq!(fallback_ball.radius, 40.0);
    assert_eq!(fallback_ball.max_velocity, 250.0);
    assert_eq!(fallback_combat.max_shield_hp, 1_500.0);

    // Empire faction resolution for hauler and miner hulls.
    assert_eq!(hauler_type_for_system(&sde, 30_000_142), 648); // Caldari Badger
    assert_eq!(hauler_type_for_system(&sde, 30_900_002), 653); // Minmatar Wreathe
    assert_eq!(hauler_type_for_system(&sde, 30_900_003), 649); // Amarr Bestower
    assert_eq!(hauler_type_for_system(&sde, 30_900_004), 651); // Gallente Iteron V
    assert_eq!(hauler_type_for_system(&sde, 99_999_999), 648); // Unknown system fallback

    assert_eq!(miner_type_for_system(&sde, 30_000_142), 21654);
    assert_eq!(miner_type_for_system(&sde, 30_900_002), 20163);
    assert_eq!(miner_type_for_system(&sde, 30_900_003), 26750);
    assert_eq!(miner_type_for_system(&sde, 30_900_004), 21840);
}

#[tokio::test]
async fn director_registry_materialize_lod2_and_interdiction() {
    let (sde, db, systems) = build_living_world_fixture();

    let empty_dir = LivingWorldDirector::default();
    assert!(empty_dir.list_convoys().is_empty());

    let director = LivingWorldDirector::new_seeded();
    let seeded = director.list_convoys();
    assert_eq!(seeded.len(), 3);
    assert_eq!(seeded[0].convoy_id, 800_000_001);
    assert_eq!(seeded[1].convoy_id, 800_000_002);
    assert_eq!(seeded[2].convoy_id, 800_000_003);

    // Companion mining hauler lookup checks ID threshold and archetype.
    assert!(director.get_mining_hauler_convoy(500_000).is_none());
    assert!(director
        .get_mining_hauler_convoy(1_000_000 + 800_000_001)
        .is_none());
    let mining_parent = director
        .get_mining_hauler_convoy(1_000_000 + 800_000_002)
        .expect("MiningOp companion hauler resolves parent");
    assert_eq!(mining_parent.convoy_id, 800_000_002);

    // Interdicting missing or non-LOD2 convoy returns error.
    assert!(director
        .interdict_convoy(999_999_999, 2112000001, &db)
        .is_err());
    let err_lod1 = director
        .interdict_convoy(800_000_001, 2112000001, &db)
        .unwrap_err();
    assert!(err_lod1.contains("must be materialized at LOD 2"));

    // Materialize Perimeter (MiningOp + companion hauler) and verify idempotency.
    systems
        .wake_for_session_arrival(
            30_000_144,
            crate::system_actor::SessionArrivalWakeReason::LoginInSpace,
        )
        .expect("wake Perimeter");
    let spawned_perim = director
        .materialize_system_lod2(30_000_144, &systems, &sde)
        .await;
    assert_eq!(spawned_perim, 1);
    assert_eq!(
        director
            .materialize_system_lod2(30_000_144, &systems, &sde)
            .await,
        0
    );
    assert!(systems
        .get_ball_position_sync(30_000_144, 800_000_002)
        .is_some());
    assert!(systems
        .get_ball_position_sync(30_000_144, 1_000_000 + 800_000_002)
        .is_some());

    // Materialize Jita HaulerConvoy to LOD 2 and interdict it.
    systems
        .wake_for_session_arrival(
            30_000_142,
            crate::system_actor::SessionArrivalWakeReason::LoginInSpace,
        )
        .expect("wake Jita");
    let spawned_jita = director
        .materialize_system_lod2(30_000_142, &systems, &sde)
        .await;
    assert_eq!(spawned_jita, 1);

    let (wreck_id, loot_id, ask_price) = director
        .interdict_convoy(800_000_001, 2112000001, &db)
        .expect("LOD 2 convoy interdiction succeeds");
    assert!(ask_price.0 > 0);
    db.with_snapshot(|snap| {
        let wreck = snap.items.get(&wreck_id).expect("wreck created in db");
        assert_eq!(wreck.type_id, 26557);
        assert_eq!(wreck.owner_id, 2112000001);
        let loot = snap.items.get(&loot_id).expect("cargo loot created in db");
        assert_eq!(loot.location_id, wreck_id);
        assert_eq!(loot.type_id, 34);
        assert_eq!(loot.quantity, 50_000);
    });

    // Destroyed convoy cannot be interdicted a second time.
    assert!(director
        .interdict_convoy(800_000_001, 2112000001, &db)
        .is_err());

    // Combat destruction & hauler cooldown enforcement.
    let hc_id = director.ensure_system_hauler_convoy(30_000_144, &sde);
    director.mark_convoy_destroyed_in_combat(hc_id);
    assert!(director.get_convoy(hc_id).unwrap().destroyed);
    assert_eq!(director.ensure_system_hauler_convoy(30_000_144, &sde), hc_id);
    // Once cooldown expires (or is cleared), ensure_system_hauler_convoy spawns a fresh hauler.
    director.hauler_cooldowns.write().unwrap().clear();
    let respawned_hc = director.ensure_system_hauler_convoy(30_000_144, &sde);
    assert!(!director.get_convoy(respawned_hc).unwrap().destroyed);
}

#[test]
fn director_ensure_system_entities_and_transit_duration() {
    let (sde, _, _) = build_living_world_fixture();
    let director = LivingWorldDirector::new();

    // Ensure MiningOp & idempotency.
    let m1 = director.ensure_system_mining_op(30_900_002, &sde);
    assert_eq!(m1, 800_100_000 + 30_900_002 % 100_000);
    assert_eq!(director.ensure_system_mining_op(30_900_002, &sde), m1);

    // Ensure EmpireNavyPatrol for Caldari/Minmatar/Amarr/Gallente + non-empire/missing systems.
    let p_cal = director.ensure_system_navy_patrol(30_000_142, &sde).unwrap();
    let p_min = director.ensure_system_navy_patrol(30_900_002, &sde).unwrap();
    let p_ama = director.ensure_system_navy_patrol(30_900_003, &sde).unwrap();
    let p_gal = director.ensure_system_navy_patrol(30_900_004, &sde).unwrap();
    assert_eq!(director.get_convoy(p_cal).unwrap().ship_type_id, 52_936);
    assert_eq!(director.get_convoy(p_min).unwrap().ship_type_id, 52_959);
    assert_eq!(director.get_convoy(p_ama).unwrap().ship_type_id, 52_927);
    assert_eq!(director.get_convoy(p_gal).unwrap().ship_type_id, 52_950);
    assert!(director.ensure_system_navy_patrol(30_900_099, &sde).is_none());
    assert!(director.ensure_system_navy_patrol(99_999_999, &sde).is_none());

    // Hauler transit duration with known gates/stations and fallback 15 AU.
    let d_known = LivingWorldDirector::compute_hauler_transit_duration_secs(
        &sde,
        648,
        30_000_142,
        Some(30_000_144),
        Some(30_000_144),
        60_003_760,
    );
    assert!(d_known >= 7);

    let d_fallback = LivingWorldDirector::compute_hauler_transit_duration_secs(
        &sde,
        999_999_999,
        99_999_999,
        None,
        None,
        0,
    );
    assert!(d_fallback > 10);
}

#[tokio::test]
async fn npc_mining_op_full_cycle_haul_and_destroyed_hauler_recovery() {
    let (sde, db, systems) = build_living_world_fixture();
    let director = LivingWorldDirector::new();

    // Error paths: missing convoy, wrong archetype, destroyed convoy.
    assert!(director
        .step_npc_mining_op(999_999_999, &systems, &db, &sde)
        .await
        .is_err());

    let wrong_arch = LivingWorldConvoy {
        convoy_id: 800_999_001,
        archetype: NpcArchetype::HaulerConvoy,
        ship_type_id: 648,
        origin_system_id: 30_000_144,
        current_system_id: 30_000_144,
        destination_system_id: 30_000_142,
        destination_station_id: 60_003_760,
        cargo_type_id: 34,
        cargo_quantity: 0,
        lod_level: 1,
        destroyed: false,
    };
    director.register_convoy(wrong_arch);
    assert!(director
        .step_npc_mining_op(800_999_001, &systems, &db, &sde)
        .await
        .is_err());

    let destroyed_op = LivingWorldConvoy {
        convoy_id: 800_999_002,
        archetype: NpcArchetype::MiningOp,
        ship_type_id: 32880,
        origin_system_id: 30_000_142,
        current_system_id: 30_000_142,
        destination_system_id: 30_000_142,
        destination_station_id: 60_003_760,
        cargo_type_id: 1230,
        cargo_quantity: 0,
        lod_level: 1,
        destroyed: true,
    };
    director.register_convoy(destroyed_op);
    assert!(director
        .step_npc_mining_op(800_999_002, &systems, &db, &sde)
        .await
        .is_err());

    // Synthetic system 30_900_002 has no asteroid belts -> returns Err("No minable asteroids...").
    let no_belt_op_id = 800_999_004;
    director.register_convoy(LivingWorldConvoy {
        convoy_id: no_belt_op_id,
        archetype: NpcArchetype::MiningOp,
        ship_type_id: 32880,
        origin_system_id: 30_900_002,
        current_system_id: 30_900_002,
        destination_system_id: 30_900_002,
        destination_station_id: 60_900_002,
        cargo_type_id: 1230,
        cargo_quantity: 0,
        lod_level: 1,
        destroyed: false,
    });
    systems
        .wake_for_session_arrival(
            30_900_002,
            crate::system_actor::SessionArrivalWakeReason::LoginInSpace,
        )
        .expect("wake 30_900_002");
    assert!(director
        .step_npc_mining_op(no_belt_op_id, &systems, &db, &sde)
        .await
        .is_err());
    director.mark_convoy_destroyed(no_belt_op_id);

    // Primary MiningOp in Perimeter (30_000_144): initial step spawns miner & hauler at belt.
    systems
        .wake_for_session_arrival(
            30_000_144,
            crate::system_actor::SessionArrivalWakeReason::LoginInSpace,
        )
        .expect("wake Perimeter");
    let mining_id = director.ensure_system_mining_op(30_000_144, &sde);
    {
        let mut guard = director.convoys.write().unwrap();
        let c = guard.get_mut(&mining_id).unwrap();
        c.ship_type_id = 32880; // Venture (500 m3 hold)
    }

    // Destroyed-hauler-in-transit branch: hauler has cargo in db without ball on grid -> clears cargo.
    let lost_hauler_op_id = 800_999_003;
    director.register_convoy(LivingWorldConvoy {
        convoy_id: lost_hauler_op_id,
        archetype: NpcArchetype::MiningOp,
        ship_type_id: 32880,
        origin_system_id: 30_000_144,
        current_system_id: 30_000_144,
        destination_system_id: 30_000_144,
        destination_station_id: 60_003_766,
        cargo_type_id: 1230,
        cargo_quantity: 0,
        lod_level: 2,
        destroyed: false,
    });
    db.with_mut_snapshot(|snap| {
        snap.next_entity_id += 1;
        let item_id = snap.next_entity_id;
        snap.items.insert(
            item_id,
            InventoryItemRecord {
                item_id,
                type_id: 1230,
                owner_id: 1000125,
                location_id: lost_hauler_op_id + 1_000_000,
                flag: InventoryFlag::Cargo,
                quantity: 1_200,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    assert_eq!(director.hauler_cargo_units(&db, lost_hauler_op_id), 1_200);
    let lost_step = director
        .step_npc_mining_op(lost_hauler_op_id, &systems, &db, &sde)
        .await
        .expect("mining op recovers when companion hauler disappears");
    assert!(!lost_step.hauled_to_station);
    assert_eq!(director.hauler_cargo_units(&db, lost_hauler_op_id), 0);

    // Mark lost_hauler_op_id destroyed so subsequent batch focuses on primary op.
    director.mark_convoy_destroyed(lost_hauler_op_id);
    let step1 = director
        .step_npc_mining_op(mining_id, &systems, &db, &sde)
        .await
        .expect("step 1 mines initial units");
    assert_eq!(step1.convoy_id, mining_id);
    assert!(!step1.hauled_to_station);
    assert_eq!(director.hauler_cargo_units(&db, mining_id), 0);

    // Advance clock +300s -> Venture fills hold (500 m3 / 0.1 = 5,000 units), loads companion hauler.
    db.clock().advance_secs(300);
    let step2 = director
        .step_npc_mining_op(mining_id, &systems, &db, &sde)
        .await
        .expect("step 2 fills ore hold and loads companion hauler");
    assert_eq!(step2.convoy_cargo_units, 0);
    assert!(!step2.hauled_to_station);
    let loaded = director.hauler_cargo_units(&db, mining_id);
    assert!(loaded >= 5_000, "loaded cargo was {loaded}");

    // Advance clock +30s (elapsed >= 15.0s -> arrived at station), step_all_mining_ops delivers ore.
    db.clock().advance_secs(30);
    let batch = director.step_all_mining_ops(&systems, &db, &sde).await;
    assert_eq!(batch.len(), 1);
    let (_, res) = &batch[0];
    let step3 = res.as_ref().expect("step 3 completes haul delivery");
    assert!(step3.hauled_to_station);
    assert_eq!(director.hauler_cargo_units(&db, mining_id), 0);
}

#[tokio::test]
async fn npc_mining_op_caps_clock_jump_and_preserves_belt_reserve() {
    let (base_sde, db, _) = build_living_world_fixture();
    let mut sde_mut = (*base_sde).clone();
    let sys_id = 30_900_002_u32;
    let belt1_id = 40_900_001_i64;
    let belt2_id = 40_900_002_i64;
    for (bid, idx, pos) in [
        (belt1_id, 1_i32, DVec3::new(1.0e9, 0.0, 0.0)),
        (belt2_id, 2_i32, DVec3::new(-1.0e9, 0.0, 0.0)),
    ] {
        sde_mut.insert_celestial(eve_sde::CelestialInfo {
            celestial_id: bid,
            solar_system_id: sys_id,
            type_id: 15,
            group_id: 9,
            name: format!("Test Belt {idx}"),
            radius: 1_500.0,
            position: pos,
            orbit_id: None,
            orbit_index: None,
            celestial_index: Some(idx),
        });
        let mut counts = std::collections::HashMap::new();
        counts.insert(1230_u32, 12_u32);
        Arc::make_mut(&mut sde_mut.asteroid_counts_by_belt).insert(bid, counts);
    }
    let sde = Arc::new(sde_mut);
    let systems = Arc::new(SystemRegistry::with_sde_and_db(sde.clone(), db.clone()));
    let handle = systems.get_or_spawn(sys_id);

    // Seed both 12-rock belts, then deplete 9 of 12 rocks in Belt 1 so Belt 1 sits at its
    // 3-rock reserve ((12 / 4).clamp(2, 5) == 3).
    let initial_asts = handle.populate_asteroid_belt_entities().await.unwrap();
    let belt1_asts: Vec<_> = initial_asts
        .iter()
        .filter(|a| a.belt_id == belt1_id)
        .cloned()
        .collect();
    assert_eq!(belt1_asts.len(), 12);
    for ast in belt1_asts.iter().take(9) {
        let res = handle
            .mine_asteroid_with_db_sync(ast.asteroid_id, ast.remaining_units, 0.0, true)
            .await
            .unwrap();
        assert!(res.depleted);
    }

    let director = LivingWorldDirector::new();
    let cid = 800_999_147_i64;
    director.register_convoy(LivingWorldConvoy {
        convoy_id: cid,
        archetype: NpcArchetype::MiningOp,
        ship_type_id: 32880,
        origin_system_id: sys_id,
        current_system_id: sys_id,
        destination_system_id: sys_id,
        destination_station_id: 60_900_002,
        cargo_type_id: 1230,
        cargo_quantity: 0,
        lod_level: 1,
        destroyed: false,
    });

    // Step 1 initializes mining timestamp without extraction.
    let step1 = director
        .step_npc_mining_op(cid, &systems, &db, &sde)
        .await
        .unwrap();
    assert_eq!(step1.mined_units, 0);

    // Advance by a huge +10,000s jump: extraction must cap to Venture 500 m3 hold (5,000 Veldspar)
    // and select Belt 2 instead of draining Belt 1 below its 3-rock reserve.
    db.clock().advance_secs(10_000);
    let step2 = director
        .step_npc_mining_op(cid, &systems, &db, &sde)
        .await
        .unwrap();
    assert!(
        step2.mined_units > 0 && step2.mined_units <= 5_000,
        "single-tick mining must stay within Venture hold cap, got {}",
        step2.mined_units
    );

    let after_asts = handle.populate_asteroid_belt_entities().await.unwrap();
    let belt1_alive: Vec<_> = after_asts
        .iter()
        .filter(|a| a.belt_id == belt1_id && !a.depleted && a.remaining_units > 0)
        .collect();
    assert_eq!(belt1_alive.len(), 3, "Belt 1 reserve rocks must stay untouched");
    for ast in &belt1_alive {
        assert_eq!(ast.remaining_units, ast.initial_units);
    }
    let belt2_mined_any = after_asts
        .iter()
        .filter(|a| a.belt_id == belt2_id)
        .any(|a| a.remaining_units < a.initial_units);
    assert!(belt2_mined_any, "NPC miner should rotate to Belt 2");
}

#[tokio::test]
async fn npc_mining_op_clamps_extraction_to_remaining_hold_capacity() {
    let (sde, db, systems) = build_living_world_fixture();
    let director = LivingWorldDirector::new();
    let sys_id = 30_000_144_u32;
    let cid = 800_999_148_i64;

    let handle = systems.get_or_spawn(sys_id);
    handle.populate_asteroid_belt_entities().await.unwrap();

    // Fixture Venture has a 500 m3 hold (5,000 units of 0.1 m3 Veldspar).
    // Pre-seeding 4,500 units leaves exact room for 500 units even when a 60s tick could yield 4,800.
    director.register_convoy(LivingWorldConvoy {
        convoy_id: cid,
        archetype: NpcArchetype::MiningOp,
        ship_type_id: 32880,
        origin_system_id: sys_id,
        current_system_id: sys_id,
        destination_system_id: sys_id,
        destination_station_id: 60_003_766,
        cargo_type_id: 1230,
        cargo_quantity: 4_500,
        lod_level: 1,
        destroyed: false,
    });

    let _ = director
        .step_npc_mining_op(cid, &systems, &db, &sde)
        .await
        .unwrap();
    db.clock().advance_secs(60);
    let step = director
        .step_npc_mining_op(cid, &systems, &db, &sde)
        .await
        .unwrap();
    assert_eq!(step.mined_units, 500);
    assert_eq!(step.convoy_cargo_units, 0);
    assert_eq!(director.hauler_cargo_units(&db, cid), 5_000);
}

#[tokio::test]
async fn cold_system_materialize_lod2_and_step_npc_mining_op_stay_cold() {
    let (sde, db, systems) = build_living_world_fixture();
    let director = LivingWorldDirector::new();
    let cold_sys = 30_000_144_u32;
    let mining_cid = 800_999_542_i64;
    let hauler_cid = 800_999_543_i64;

    director.register_convoy(LivingWorldConvoy {
        convoy_id: mining_cid,
        archetype: NpcArchetype::MiningOp,
        ship_type_id: 32880,
        origin_system_id: cold_sys,
        current_system_id: cold_sys,
        destination_system_id: cold_sys,
        destination_station_id: 60_003_766,
        cargo_type_id: 1230,
        cargo_quantity: 42,
        lod_level: 1,
        destroyed: false,
    });
    director.register_convoy(LivingWorldConvoy {
        convoy_id: hauler_cid,
        archetype: NpcArchetype::HaulerConvoy,
        ship_type_id: 648,
        origin_system_id: cold_sys,
        current_system_id: cold_sys,
        destination_system_id: 30_000_142,
        destination_station_id: 60_003_760,
        cargo_type_id: 34,
        cargo_quantity: 1_000,
        lod_level: 1,
        destroyed: false,
    });

    assert!(systems.get_handle(cold_sys).is_none());
    assert_eq!(
        director
            .materialize_system_lod2(cold_sys, &systems, &sde)
            .await,
        0
    );
    assert!(systems.get_handle(cold_sys).is_none());
    assert_eq!(director.get_convoy(mining_cid).unwrap().lod_level, 1);
    assert_eq!(director.get_convoy(hauler_cid).unwrap().lod_level, 1);

    let step = director
        .step_npc_mining_op(mining_cid, &systems, &db, &sde)
        .await
        .expect("cold step_npc_mining_op returns zero-mined Ok");
    assert_eq!(
        step,
        NpcMiningStepResult {
            convoy_id: mining_cid,
            system_id: cold_sys,
            asteroid_id: 0,
            ore_type_id: 1230,
            mined_units: 0,
            remaining_asteroid_units: 0,
            convoy_cargo_units: 42,
            hauled_to_station: false,
        }
    );
    assert!(systems.get_handle(cold_sys).is_none());

    // Once the system wakes, previously skipped convoys still promote and materialize at LOD 2.
    systems
        .wake_for_session_arrival(
            cold_sys,
            crate::system_actor::SessionArrivalWakeReason::LoginInSpace,
        )
        .expect("wake cold_sys");
    assert_eq!(
        director
            .materialize_system_lod2(cold_sys, &systems, &sde)
            .await,
        2
    );
    assert_eq!(director.get_convoy(mining_cid).unwrap().lod_level, 2);
    assert_eq!(director.get_convoy(hauler_cid).unwrap().lod_level, 2);
    assert!(systems.get_ball_position_sync(cold_sys, mining_cid).is_some());
    assert!(systems.get_ball_position_sync(cold_sys, hauler_cid).is_some());
}

#[test]
fn living_world_npc_hauler_cargo_helpers_use_indexed_lookups_with_zero_table_walks() {
    let db = Arc::new(WorldRepository::with_demo_seed());
    let director = LivingWorldDirector::new();
    let convoy_id = 800_999_601_i64;
    let hauler_ball_id = convoy_id + 1_000_000;
    let dest_station_id = 60_003_760_i64;
    let non_cargo_id = 800_999_602_i64;
    let singleton_hangar_id = 800_999_603_i64;

    db.with_mut_snapshot(|snap| {
        snap.items.insert(
            non_cargo_id,
            eve_db::InventoryItemRecord {
                item_id: non_cargo_id,
                type_id: 2454,
                owner_id: 1_000_125,
                location_id: hauler_ball_id,
                flag: eve_db::InventoryFlag::DroneBay,
                quantity: 3,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            singleton_hangar_id,
            eve_db::InventoryItemRecord {
                item_id: singleton_hangar_id,
                type_id: 1230,
                owner_id: 1,
                location_id: dest_station_id,
                flag: eve_db::InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });

    db.with_snapshot(|s| s.reset_full_table_walk_counts());

    db.with_mut_snapshot(|snap| {
        stack_or_insert_npc_ore_in_snap(
            snap,
            1_000_125,
            hauler_ball_id,
            eve_db::InventoryFlag::Cargo,
            1230,
            120,
        );
        stack_or_insert_npc_ore_in_snap(
            snap,
            1_000_125,
            hauler_ball_id,
            eve_db::InventoryFlag::Cargo,
            1230,
            80,
        );
    });
    assert_eq!(director.hauler_cargo_units(&db, convoy_id), 200);

    db.with_mut_snapshot(|snap| {
        clear_hauler_cargo_in_snap(snap, hauler_ball_id);
        stack_or_insert_npc_ore_in_snap(
            snap,
            1,
            dest_station_id,
            eve_db::InventoryFlag::Hangar,
            1230,
            150,
        );
        stack_or_insert_npc_ore_in_snap(
            snap,
            1,
            dest_station_id,
            eve_db::InventoryFlag::Hangar,
            1230,
            50,
        );
    });
    assert_eq!(director.hauler_cargo_units(&db, convoy_id), 0);
    db.with_snapshot(|snap| {
        assert!(snap.items.contains_key(&non_cargo_id));
        assert_eq!(snap.items[&singleton_hangar_id].quantity, 1);
        let stacked_qty: i32 = snap
            .items
            .items_in_location_with_flag(dest_station_id, eve_db::InventoryFlag::Hangar)
            .filter(|it| it.owner_id == 1 && it.type_id == 1230 && !it.singleton)
            .map(|it| it.quantity)
            .sum();
        assert_eq!(stacked_qty, 200);
        assert_eq!(snap.full_table_walk_counts(), (0, 0));
    });
}
