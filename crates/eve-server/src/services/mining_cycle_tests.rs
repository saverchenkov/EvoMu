use super::*;
use crate::router::ServerContext;
use eve_db::{
    AsteroidRecord, CosmicAnomalyRecord, CosmicSignatureRecord, InventoryFlag, InventoryItemRecord,
    TrainedSkillRecord, WorldRepository,
};
use eve_destiny::{Ball, CombatState, MovementMode, TargetLock};
use eve_sde::{DogmaEffectType, InvType, SdeRegistry};
use glam::DVec3;
use std::collections::HashMap;
use std::sync::Arc;

fn make_inv_type(
    type_id: u32,
    group_id: u32,
    category_id: u32,
    name: &str,
    volume: f64,
    capacity: f64,
    default_effect_id: Option<u16>,
    default_attributes: HashMap<u16, f64>,
) -> InvType {
    InvType {
        type_id,
        group_id,
        category_id,
        name: name.into(),
        mass: 1.0,
        volume,
        capacity,
        radius: 10.0,
        base_price: 100.0,
        published: true,
        portion_size: 100,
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
        default_effect_id,
        description: String::new(),
        effect_ids: default_effect_id.into_iter().chain([12, 16]).collect(),
        default_attributes,
    }
}

fn make_ctx() -> ServerContext {
    let mut sde = SdeRegistry::with_canonical_seed();
    sde.effects.insert(
        101,
        DogmaEffectType {
            effect_id: 101,
            name: "miningLaser".into(),
            effect_category: 1,
            is_offensive: false,
            is_assistance: false,
            ..Default::default()
        },
    );
    sde.effects.insert(
        102,
        DogmaEffectType {
            effect_id: 102,
            name: "miningClouds".into(),
            effect_category: 1,
            is_offensive: false,
            is_assistance: false,
            ..Default::default()
        },
    );
    // Skills: 3386 = Mining, 16281 = Ice Harvesting
    sde.types.insert(
        3386,
        make_inv_type(3386, 255, 16, "Mining", 0.01, 0.0, None, HashMap::new()),
    );
    sde.types.insert(
        16281,
        make_inv_type(
            16281,
            255,
            16,
            "Ice Harvesting",
            0.01,
            0.0,
            None,
            HashMap::new(),
        ),
    );
    // Miner I (type 483)
    sde.types.insert(
        483,
        make_inv_type(
            483,
            54,
            7,
            "Miner I",
            5.0,
            0.0,
            Some(101),
            HashMap::from([
                (attr::CAPACITOR_NEED, 10.0),
                (attr::MAX_RANGE, 10_000.0),
                (attr::DURATION, 60_000.0),
                (attr::MINING_AMOUNT, 60.0),
                (attr::REQUIRED_SKILL_1, 3386.0),
            ]),
        ),
    );
    // Gas Cloud Harvester I (type 25266)
    sde.types.insert(
        25266,
        make_inv_type(
            25266,
            737,
            7,
            "Gas Cloud Harvester I",
            5.0,
            0.0,
            Some(102),
            HashMap::from([
                (attr::CAPACITOR_NEED, 10.0),
                (attr::MAX_RANGE, 1_500.0),
                (attr::DURATION, 30_000.0),
                (attr::MINING_AMOUNT, 20.0),
            ]),
        ),
    );
    // Veldspar (type 1230, volume 0.1)
    sde.types.insert(
        1230,
        make_inv_type(
            1230,
            462,
            25,
            "Veldspar",
            0.1,
            0.0,
            None,
            HashMap::from([
                (attr::REQUIRED_SKILL_1, 3386.0),
                (eve_sde::attr_ids::REPROCESSING_SKILL_TYPE, 12195.0),
            ]),
        ),
    );
    // Blue Ice (type 16264, volume 1000.0)
    sde.types.insert(
        16264,
        make_inv_type(
            16264,
            465,
            25,
            "Blue Ice",
            1000.0,
            0.0,
            None,
            HashMap::from([(attr::REQUIRED_SKILL_1, 16281.0)]),
        ),
    );
    // Golden Cytoserocin (type 25268, gas, category 4, group 711)
    sde.types.insert(
        25268,
        make_inv_type(
            25268,
            711,
            4,
            "Golden Cytoserocin",
            10.0,
            0.0,
            None,
            HashMap::new(),
        ),
    );
    // Venture (type 32880) with GENERAL_MINING_HOLD = 5000.0
    sde.types.insert(
        32880,
        make_inv_type(
            32880,
            1283,
            6,
            "Venture",
            2900.0,
            50.0,
            None,
            HashMap::from([
                (attr::CAPACITY, 50.0),
                (attr::GENERAL_MINING_HOLD, 5_000.0),
                (12, 3.0),    // lowSlots
                (13, 3.0),    // medSlots
                (14, 3.0),    // hiSlots
                (482, 250.0), // capacitorCapacity
            ]),
        ),
    );

    let db = Arc::new(WorldRepository::with_demo_seed());
    db.acquire_online_lock(1, 501, Some(90_000_001), true, 1_775_400_000)
        .unwrap();
    ServerContext::with_sde_and_repository(Arc::new(sde), db)
}

#[test]
fn test_mining_stop_reasons_and_kind_and_can_harvest() {
    assert_eq!(MiningStopReason::HoldFull.code(), "MiningHoldFull");
    assert_eq!(
        MiningStopReason::AsteroidDepleted.code(),
        "AsteroidDepleted"
    );
    assert_eq!(MiningStopReason::TargetLost.code(), "TargetNotLocked");
    assert_eq!(MiningStopReason::OutOfRange.code(), "TargetOutOfRange");
    assert_eq!(
        MiningStopReason::Warping.code(),
        "CannotActivateWhileWarping"
    );
    assert_eq!(MiningStopReason::NotInSpace.code(), "NotInSpace");
    assert_eq!(
        MiningStopReason::Cloaked.code(),
        "CannotActivateWhileCloaked"
    );
    assert_eq!(MiningStopReason::CapacitorEmpty.code(), "CapacitorEmpty");
    assert_eq!(MiningStopReason::ModuleOffline.code(), "ModuleOffline");
    assert_eq!(MiningStopReason::Deactivated.code(), "Deactivated");

    let ctx = make_ctx();
    let miner = ctx.sde.types.get(&483).unwrap();
    let gas_harv = ctx.sde.types.get(&25266).unwrap();
    let veld = ctx.sde.types.get(&1230).unwrap();
    let ice = ctx.sde.types.get(&16264).unwrap();
    let gas = ctx.sde.types.get(&25268).unwrap();

    assert_eq!(mining_kind_of(&ctx.sde, miner), Some(MiningKind::Asteroid));
    assert_eq!(mining_kind_of(&ctx.sde, gas_harv), Some(MiningKind::Gas));
    assert_eq!(mining_kind_of(&ctx.sde, veld), None);

    assert!(can_harvest(miner, MiningKind::Asteroid, veld));
    assert!(!can_harvest(miner, MiningKind::Asteroid, ice)); // Miner I lacks Ice Harvesting
    assert!(!can_harvest(miner, MiningKind::Asteroid, gas));
    assert!(can_harvest(gas_harv, MiningKind::Gas, gas));
    assert!(!can_harvest(gas_harv, MiningKind::Gas, veld));
}

#[test]
fn test_destination_hold_units_for_and_clear_emptied_sites() {
    let ctx = make_ctx();
    assert_eq!(units_for(60.0, 0.1), 600);
    assert_eq!(units_for(0.05, 0.1), 0);

    let fit = eve_dogma::ShipFittingEngine::from_sde(100, 32880, &ctx.sde);
    let veld = ctx.sde.types.get(&1230).unwrap();
    let (flag, cap) = destination_hold(&ctx, &fit, veld);
    assert_eq!(flag, InventoryFlag::SpecializedOreHold);
    assert!((cap - 5_000.0).abs() < 1e-6);

    // clear_emptied_sites marks anomaly cleared and signature collapsed when no rocks > 0 remain
    let sys_id = 30_000_142;
    ctx.db.with_mut_snapshot(|snap| {
        snap.cosmic_anomalies
            .entry(sys_id)
            .or_default()
            .push(CosmicAnomalyRecord {
                anomaly_id: "ORE-1".into(),
                solar_system_id: sys_id,
                name: "Small Deposit".into(),
                anomaly_type: "OreAnomaly".into(),
                position: [1_000.0, 0.0, 0.0],
                signal_strength: 1.0,
                ore_types: vec![1230],
                remaining_volume: 100.0,
                created_unix: 100,
                lifetime_seconds: 3600,
                cleared: false,
            });
        snap.cosmic_signatures
            .entry(sys_id)
            .or_default()
            .push(CosmicSignatureRecord {
                signature_id: "ORE-1".into(),
                solar_system_id: sys_id,
                sig_group: "Ore".into(),
                type_name: "Small Deposit".into(),
                position: [1_000.0, 0.0, 0.0],
                signal_strength: 1.0,
                wormhole_type_id: None,
                destination_system_id: None,
                created_unix: 100,
                lifetime_seconds: 3600,
                max_mass_kg: 0.0,
                remaining_mass_kg: 0.0,
                max_jump_mass_kg: 0.0,
                collapsed: false,
            });
        snap.asteroids.insert(
            901,
            AsteroidRecord {
                asteroid_id: 901,
                solar_system_id: sys_id,
                belt_id: 0,
                type_id: 1230,
                quantity: 0,
                initial_quantity: 500,
                position: (1_500.0, 0.0, 0.0),
                radius: 50.0,
            },
        );
    });
    clear_emptied_sites(&ctx, sys_id, DVec3::new(1_500.0, 0.0, 0.0));
    ctx.db.with_snapshot(|snap| {
        let a = snap.cosmic_anomalies[&sys_id]
            .iter()
            .find(|x| x.anomaly_id == "ORE-1")
            .unwrap();
        assert!(a.cleared);
        assert_eq!(a.remaining_volume, 0.0);
        let s = snap.cosmic_signatures[&sys_id]
            .iter()
            .find(|x| x.signature_id == "ORE-1")
            .unwrap();
        assert!(s.collapsed);
    });
}

#[tokio::test]
async fn test_activate_process_and_deactivate_mining_cycle() {
    let ctx = make_ctx();
    let char_id = 90_000_001;
    let ship_id = 800_001;
    let mod_id = 800_002;
    let ast_id = 800_003;
    let sys_id = 30_000_142;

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
                type_id: 32880,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_id,
            InventoryItemRecord {
                item_id: mod_id,
                type_id: 483,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(mod_id, true);
        snap.skills.entry(char_id).or_default().insert(
            3386,
            eve_db::TrainedSkillRecord {
                type_id: 3386,
                level: 5,
                skill_points: 256_000.0,
            },
        );
        snap.asteroids.insert(
            ast_id,
            AsteroidRecord {
                asteroid_id: ast_id,
                solar_system_id: sys_id,
                belt_id: 0,
                type_id: 1230,
                quantity: 1_000,
                initial_quantity: 1_000,
                position: (2_000.0, 0.0, 0.0),
                radius: 100.0,
            },
        );
    });

    let sys = ctx.systems.get_or_spawn(sys_id);
    let _ = sys
        .spawn_ball(Ball {
            id: ast_id,
            type_id: 1230,
            position: DVec3::new(1000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1e9,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    let _ = sys
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 32880,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 200.0,
            inertia: 1.0,
            mass: 1e6,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    let _ = sys
        .set_combat_state(
            ship_id,
            CombatState {
                shield_hp: 500.0,
                max_shield_hp: 500.0,
                armor_hp: 500.0,
                max_armor_hp: 500.0,
                structure_hp: 500.0,
                max_structure_hp: 500.0,
                capacitor: 250.0,
                max_capacitor: 250.0,
                signature_radius: 40.0,
                ..Default::default()
            },
        )
        .await;
    let _ = sys
        .add_target_lock(
            ship_id,
            TargetLock {
                target_id: ast_id,
                lock_time_ms: 1000.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: Some(20_000.0),
            },
        )
        .await;

    let mut fit = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).unwrap();
    if let Some(m) = fit.modules.get_mut(&mod_id) {
        m.state = eve_dogma::ModuleState::Online;
    }
    ctx.store_ship_fitting(ship_id, fit);

    // Negative check: activating on an unlocked / nonexistent target must reject cleanly
    // without leaking OnGodmaShipEffect or OnSpecialFX notifications.
    let _ = ctx.drain_notifications_for_char(char_id);
    let bad_err = activate(&ctx, char_id, ship_id, sys_id, mod_id, 999_999_999)
        .await
        .expect_err("unlocked/missing target must fail");
    assert_eq!(bad_err.code, "TargetNotLocked");
    let leaked = ctx.drain_notifications_for_char(char_id);
    assert!(
        leaked
            .iter()
            .all(|n| n.event != "OnGodmaShipEffect" && n.event != "OnSpecialFX"),
        "Rejected mining activation must not leak OnGodmaShipEffect or OnSpecialFX: {leaked:?}"
    );

    let res = activate(&ctx, char_id, ship_id, sys_id, mod_id, ast_id)
        .await
        .expect("activate should succeed");
    assert_eq!(res.dict_get("moduleID").and_then(|v| v.as_i64()), Some(mod_id));
    assert_eq!(active_cycles_for_ship(&ctx, ship_id).len(), 1);

    let start_notifs = ctx.drain_notifications_for_char(char_id);
    let gse_start = start_notifs
        .iter()
        .find(|n| n.event == "OnGodmaShipEffect")
        .expect("activate must emit OnGodmaShipEffect");
    assert_eq!(gse_start.args.len(), 11);
    assert_eq!(gse_start.args[0], PyRep::Integer(mod_id));
    assert_eq!(gse_start.args[1], PyRep::Integer(101));
    assert!(gse_start.args[2].as_i64().unwrap() > 116_444_736_000_000_000);
    assert_eq!(&gse_start.args[3..5], &[PyRep::Integer(1), PyRep::Integer(1)]);
    assert!(matches!(&gse_start.args[5], PyRep::Tuple(env) if env.get(6) == Some(&PyRep::Integer(101))));
    assert!(gse_start.args[6].as_i64().unwrap() > 116_444_736_000_000_000);
    assert_eq!(gse_start.args[7], PyRep::Real(60_000.0));
    assert_eq!(gse_start.args[8], PyRep::Integer(1000));

    let sfx_start = start_notifs
        .iter()
        .find(|n| n.event == "OnSpecialFX")
        .expect("activate must emit OnSpecialFX");
    assert_eq!(sfx_start.args.len(), 14);
    assert_eq!(sfx_start.args[0], PyRep::Integer(ship_id));
    assert_eq!(sfx_start.args[1], PyRep::Integer(mod_id));
    assert_eq!(sfx_start.args[2], PyRep::Integer(483));
    assert_eq!(sfx_start.args[3], PyRep::Integer(ast_id));
    assert_eq!(sfx_start.args[5], PyRep::String("effects.Laser".into()));
    assert_eq!(&sfx_start.args[7..9], &[PyRep::Integer(1), PyRep::Integer(1)]);
    assert_eq!(sfx_start.args[9], PyRep::Real(60_000.0));
    assert_eq!(sfx_start.args[10], PyRep::Integer(1000));
    assert!(sfx_start.args[11].as_i64().unwrap() > 116_444_736_000_000_000);

    // Backdate cycle_start_ms by 60_000 ms so process_mining_cycles resolves one full cycle
    assert!(sys.set_mining_cycle_start_ms_for_test(mod_id, now_ms(&ctx).saturating_sub(60_000)));

    let outcomes = process_mining_cycles(&ctx).await;
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].units_removed, 600);
    assert_eq!(outcomes[0].units_delivered, 600);
    assert_eq!(outcomes[0].asteroid_remaining, 400);

    let cycle_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        cycle_notifs.iter().any(|n| n.event == "OnItemChange"),
        "process_mining_cycles must emit OnItemChange when delivering mined ore"
    );
    // Deactivate remaining running cycle
    let deact = deactivate(&ctx, char_id, Some(ship_id), mod_id)
        .await
        .expect("cycle was active")
        .expect("caller owns cycle");
    let _ = deact;
    assert!(active_cycles_for_ship(&ctx, ship_id).is_empty());

    let stop_notifs = ctx.drain_notifications_for_char(char_id);
    let gse_stop = stop_notifs
        .iter()
        .find(|n| n.event == "OnGodmaShipEffect")
        .expect("deactivate must emit OnGodmaShipEffect");
    assert_eq!(gse_stop.args[1], PyRep::Integer(101));
    assert_eq!(&gse_stop.args[3..5], &[PyRep::Integer(0), PyRep::Integer(0)]);
    assert!(gse_stop.args[10].as_i64().unwrap() > 116_444_736_000_000_000);

    let sfx_stop = stop_notifs
        .iter()
        .find(|n| n.event == "OnSpecialFX")
        .expect("deactivate must emit OnSpecialFX");
    assert_eq!(sfx_stop.args[5], PyRep::String("effects.Laser".into()));
    assert_eq!(&sfx_stop.args[7..9], &[PyRep::Integer(0), PyRep::Integer(0)]);
    assert_eq!(sfx_stop.args[10], PyRep::Integer(0));
    assert!(sfx_stop.args[11].as_i64().unwrap() > 116_444_736_000_000_000);
}

#[test]
fn test_compute_reprocessing_rates_for_item_npc_and_structure() {
    let ctx = make_ctx();
    let char_id = 90_000_001;
    let station_id = 60_003_760;
    let veld = ctx.sde.types.get(&1230).unwrap().clone();

    ctx.db.with_mut_snapshot(|snap| {
        let skills = snap.skills.entry(char_id).or_default();
        skills.insert(
            3385,
            TrainedSkillRecord {
                type_id: 3385,
                level: 5,
                skill_points: 256_000.0,
            },
        );
        skills.insert(
            3389,
            TrainedSkillRecord {
                type_id: 3389,
                level: 4,
                skill_points: 100_000.0,
            },
        );
        skills.insert(
            12195,
            TrainedSkillRecord {
                type_id: 12195,
                level: 3,
                skill_points: 50_000.0,
            },
        );
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.standings.insert(1_000_035, 4.0);
        }
    });

    let (base, yield_rate, tax_rate) = ctx.db.with_snapshot(|snap| {
        compute_reprocessing_rates_for_item(&ctx.sde, snap, char_id, station_id, &veld)
    });
    assert!((base - 0.50).abs() < 1e-6);
    assert!(yield_rate > 0.50 && yield_rate < 0.90);
    // standing 4.0 -> 0.05 - 0.0075 * 4.0 = 0.02
    assert!((tax_rate - 0.02).abs() < 1e-6);

    // Upwell structure ID (>= 1_000_000_000_000)
    let (s_base, s_yield, s_tax) = ctx.db.with_snapshot(|snap| {
        compute_reprocessing_rates_for_item_at(
            &ctx.sde,
            snap,
            char_id,
            1_000_000_000_001,
            &veld,
            Some(1_775_400_000),
        )
    });
    assert!((s_base - 0.50).abs() < 1e-6);
    assert!(s_yield > 0.50);
    assert_eq!(s_tax, 0.0);
}

#[tokio::test]
async fn dedicated_physics_and_cluster_ticks_yield_1x_mining_not_2x() {
    let ctx = make_ctx();
    let now = 1_750_000_000_u64;
    ctx.set_clock(Arc::new(eve_db::VirtualServerClock::with_fixed_base(now)));
    ctx.dedicated_physics_ticker_active
        .store(true, std::sync::atomic::Ordering::Release);

    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    let mod_id = 200_000_999_i64;
    let ast_id = 300_000_999_i64;
    let sys_id = 30_000_142_u32;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
            ch.active_ship_id = ship_id;
            ch.station_id = None;
            ch.structure_id = None;
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 32880,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_id,
            InventoryItemRecord {
                item_id: mod_id,
                type_id: 483,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.asteroids.insert(
            ast_id,
            AsteroidRecord {
                asteroid_id: ast_id,
                solar_system_id: sys_id,
                belt_id: 0,
                type_id: 1230,
                quantity: 10_000,
                initial_quantity: 10_000,
                position: (1000.0, 0.0, 0.0),
                radius: 50.0,
            },
        );
    });

    let sys = ctx.systems.get_or_spawn(sys_id);
    let _ = sys
        .spawn_ball(Ball {
            id: ast_id,
            type_id: 1230,
            position: DVec3::new(1000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1e9,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    let _ = sys
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 32880,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 200.0,
            inertia: 1.0,
            mass: 1e6,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    let _ = sys
        .set_combat_state(
            ship_id,
            CombatState {
                capacitor: 500.0,
                max_capacitor: 500.0,
                ..Default::default()
            },
        )
        .await;
    let _ = sys
        .add_target_lock(
            ship_id,
            TargetLock {
                target_id: ast_id,
                lock_time_ms: 1000.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: Some(20_000.0),
            },
        )
        .await;

    let mut fit = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).unwrap();
    if let Some(m) = fit.modules.get_mut(&mod_id) {
        m.state = eve_dogma::ModuleState::Online;
    }
    ctx.store_ship_fitting(ship_id, fit);
    activate(&ctx, char_id, ship_id, sys_id, mod_id, ast_id)
        .await
        .expect("activate");

    // Step 1 second x 60 using both dedicated physics tick and background cluster tick:
    // total yield after 60s must be strictly 1x (600 units), never 2x (1200).
    for _ in 0..60 {
        ctx.clock().advance_secs(1);
        crate::sp6_lifecycle::step_active_systems_physics_tick(&ctx, 1).await;
        crate::sp6_lifecycle::tick_background_cluster(&ctx).await;
    }

    ctx.db.with_snapshot(|snap| {
        let mined: i32 = snap
            .items
            .values()
            .filter(|i| i.owner_id == char_id && i.location_id == ship_id && i.type_id == 1230)
            .map(|i| i.quantity)
            .sum();
        assert_eq!(mined, 600, "60s mining cycle must deliver strictly 1x yield (600), got {mined}");
        assert_eq!(snap.asteroids[&ast_id].quantity, 9_400);
    });
}

#[tokio::test]
async fn gh1024_mining_and_godma_effect_timestamps_stay_anchored_across_advancetime_8_days() {
    let ctx = make_ctx();
    let char_id = 90_000_001_i64;
    let ship_id = 99_102_401_i64;
    let sys_id = 30_000_142_u32;
    let mod_id = 99_102_402_i64;
    let ast_id = 99_102_403_i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = sys_id;
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 32880,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_id,
            InventoryItemRecord {
                item_id: mod_id,
                type_id: 483, // Miner I
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(mod_id, true);
        snap.skills.entry(char_id).or_default().insert(
            3386,
            eve_db::TrainedSkillRecord {
                type_id: 3386,
                level: 5,
                skill_points: 256_000.0,
            },
        );
        snap.asteroids.insert(
            ast_id,
            AsteroidRecord {
                asteroid_id: ast_id,
                solar_system_id: sys_id,
                belt_id: 0,
                type_id: 1230,
                quantity: 5_000,
                initial_quantity: 5_000,
                position: (1_000.0, 0.0, 0.0),
                radius: 100.0,
            },
        );
    });

    let sys = ctx.systems.get_or_spawn(sys_id);
    let _ = sys
        .spawn_ball(Ball {
            id: ast_id,
            type_id: 1230,
            position: DVec3::new(1_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1e9,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    let _ = sys
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 32880,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 335.0,
            inertia: 1.0,
            mass: 1e6,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    let _ = sys
        .set_combat_state(
            ship_id,
            CombatState {
                shield_hp: 500.0,
                max_shield_hp: 500.0,
                armor_hp: 500.0,
                max_armor_hp: 500.0,
                structure_hp: 500.0,
                max_structure_hp: 500.0,
                capacitor: 250.0,
                max_capacitor: 250.0,
                signature_radius: 40.0,
                ..Default::default()
            },
        )
        .await;
    let _ = sys
        .add_target_lock(
            ship_id,
            TargetLock {
                target_id: ast_id,
                lock_time_ms: 1000.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: Some(20_000.0),
            },
        )
        .await;
    let mut fit = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).unwrap();
    if let Some(m) = fit.modules.get_mut(&mod_id) {
        m.state = eve_dogma::ModuleState::Online;
    }
    ctx.store_ship_fitting(ship_id, fit);

    // Simulate `/advancetime 691200` (+8 days) via `advance_secs_without_sim_clock_rebase`.
    ctx.advance_secs_without_sim_clock_rebase(691_200);
    let client_sim_ft = crate::router::host_wall_blueos_filetime_ticks();
    assert!(
        ctx.now_blueos_filetime_ticks() - client_sim_ft > 7 * 86_400 * 10_000_000,
        "virtual server clock must be >7 days ahead of client blue.os.GetSimTime()"
    );

    let max_skew_ticks: i64 = 5 * 10_000_000; // 5s tolerance around host wallclock
    let day_ticks: i64 = 86_400 * 10_000_000;

    // 1. Activate and manually deactivate Miner I after +8d advance.
    let _ = ctx.drain_notifications_for_char(char_id);
    activate(&ctx, char_id, ship_id, sys_id, mod_id, ast_id)
        .await
        .expect("mining activate after +8d");
    let _ = deactivate(&ctx, char_id, Some(ship_id), mod_id)
        .await
        .expect("cycle was active")
        .expect("mining deactivate ok");
    let notifs = ctx.drain_notifications_for_char(char_id);
    let gse_count = notifs.iter().filter(|n| n.event == "OnGodmaShipEffect").count();
    assert_eq!(gse_count, 2, "expected start + stop OnGodmaShipEffect");
    for n in notifs.iter().filter(|n| n.event == "OnGodmaShipEffect") {
        for &idx in &[2usize, 6usize] {
            let ts = n.args[idx].as_i64().expect("FILETIME int");
            let delta = (ts - client_sim_ft).abs();
            assert!(
                delta < max_skew_ticks && ts - client_sim_ft < day_ticks,
                "OnGodmaShipEffect arg[{idx}] drifted from client sim clock: delta_ms={}",
                delta / 10_000
            );
        }
        if let Some(stop_ts) = n.args.get(10).and_then(PyRep::as_i64) {
            let delta = (stop_ts - client_sim_ft).abs();
            assert!(
                delta < max_skew_ticks && stop_ts - client_sim_ft < day_ticks,
                "OnGodmaShipEffect actualStopTime drifted from client sim clock: delta_ms={}",
                delta / 10_000
            );
        }
    }
    for n in notifs.iter().filter(|n| n.event == "OnSpecialFX") {
        let ts = n.args[11].as_i64().expect("OnSpecialFX startTime FILETIME");
        assert!(
            (ts - client_sim_ft).abs() < max_skew_ticks,
            "OnSpecialFX startTime drifted from client sim clock"
        );
    }

    // 2. Also verify warp/auto-deactivation hook + router godma/attr helpers + ItemGetInfo/GetAllInfo.
    ctx.wire_module_deactivation_hook();
    let hook = ctx
        .systems
        .module_deactivation_hook
        .read()
        .unwrap()
        .clone()
        .expect("deactivation hook");
    hook(
        sys_id,
        char_id,
        &crate::system_actor::ActiveModuleCycle {
            module_id: mod_id,
            module_type_id: 483,
            ship_id,
            effect_name: "miningLaser".into(),
            duration_s: 60.0,
            ..Default::default()
        },
    );
    ctx.notify_ship_fitting_load_changes(char_id, ship_id, 10.0, 20.0, 5.0, 15.0);
    ctx.notify_ship_capacitor_change(char_id, ship_id, 200.0, 250.0, Some(220.0));
    let hook_notifs = ctx.drain_notifications_for_char(char_id);
    for n in hook_notifs.iter().filter(|n| n.event == "OnGodmaShipEffect") {
        let ts = n.args[2].as_i64().unwrap();
        let st = n.args[6].as_i64().unwrap();
        assert!((ts - client_sim_ft).abs() < max_skew_ticks);
        assert!((st - client_sim_ft).abs() < max_skew_ticks);
    }
    for n in hook_notifs.iter().filter(|n| n.event == "OnModuleAttributeChanges") {
        let PyRep::List(entries) = &n.args[0] else { panic!() };
        for e in entries {
            let PyRep::Tuple(t) = e else { panic!() };
            let ts = t[4].as_i64().expect("attr change timestamp");
            assert!((ts - client_sim_ft).abs() < max_skew_ticks);
        }
    }

    let mut sess = eve_machonet::SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        ship_id: Some(ship_id),
        solar_system_id: Some(sys_id),
        ..Default::default()
    };
    let item_info = crate::services::inventory_fitting::handle(
        &ctx,
        &mut sess,
        None,
        "dogmaIM",
        "ItemGetInfo",
        &[PyRep::Integer(mod_id)],
        &std::collections::HashMap::new(),
    )
    .await
    .unwrap()
    .expect("ItemGetInfo ok");
    let info_wt = item_info
        .dict_get("wallclockTime")
        .and_then(PyRep::as_i64)
        .expect("ItemGetInfo wallclockTime");
    assert!((info_wt - client_sim_ft).abs() < max_skew_ticks);
}

#[tokio::test]
async fn test_mining_yield_multiplier_scales_cycle_yield_and_caps_cleanly() {
    let ctx = make_ctx();
    let char_id = 90_000_001;
    let ship_id = 880_001;
    let mod_id = 880_002;
    let ast_id = 880_003;
    let sys_id = 30_000_142;

    ctx.feature_flags
        .write()
        .unwrap()
        .mining_yield_multiplier = 5.0;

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
                type_id: 32880,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_id,
            InventoryItemRecord {
                item_id: mod_id,
                type_id: 483, // Miner I: 60.0 m3/cycle -> 300.0 m3 (3,000 Veldspar units) at 5.0x
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(mod_id, true);
        snap.skills.entry(char_id).or_default().insert(
            3386,
            eve_db::TrainedSkillRecord {
                type_id: 3386,
                level: 5,
                skill_points: 256_000.0,
            },
        );
        snap.asteroids.insert(
            ast_id,
            AsteroidRecord {
                asteroid_id: ast_id,
                solar_system_id: sys_id,
                belt_id: 0,
                type_id: 1230, // Veldspar: 0.1 m3/unit
                quantity: 5_000,
                initial_quantity: 5_000,
                position: (2_000.0, 0.0, 0.0),
                radius: 100.0,
            },
        );
    });

    let sys = ctx.systems.get_or_spawn(sys_id);
    let _ = sys
        .spawn_ball(Ball {
            id: ast_id,
            type_id: 1230,
            position: DVec3::new(1_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1e9,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    let _ = sys
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 32880,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 200.0,
            inertia: 1.0,
            mass: 1e6,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    let _ = sys
        .set_combat_state(
            ship_id,
            CombatState {
                shield_hp: 500.0,
                max_shield_hp: 500.0,
                armor_hp: 500.0,
                max_armor_hp: 500.0,
                structure_hp: 500.0,
                max_structure_hp: 500.0,
                capacitor: 250.0,
                max_capacitor: 250.0,
                signature_radius: 40.0,
                ..Default::default()
            },
        )
        .await;
    let _ = sys
        .add_target_lock(
            ship_id,
            TargetLock {
                target_id: ast_id,
                lock_time_ms: 1_000.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: Some(20_000.0),
            },
        )
        .await;

    let mut fit = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).unwrap();
    if let Some(m) = fit.modules.get_mut(&mod_id) {
        m.state = eve_dogma::ModuleState::Online;
    }
    ctx.store_ship_fitting(ship_id, fit);

    activate(&ctx, char_id, ship_id, sys_id, mod_id, ast_id)
        .await
        .expect("activate should succeed");

    assert!(sys.set_mining_cycle_start_ms_for_test(mod_id, now_ms(&ctx).saturating_sub(60_000)));

    let outcomes = process_mining_cycles(&ctx).await;
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].units_removed, 3_000);
    assert_eq!(outcomes[0].units_delivered, 3_000);
    assert_eq!(outcomes[0].asteroid_remaining, 2_000);

    // Second cycle clamps cleanly to remaining 2,000 asteroid units instead of over-delivering.
    assert!(sys.set_mining_cycle_start_ms_for_test(mod_id, now_ms(&ctx).saturating_sub(60_000)));
    let outcomes2 = process_mining_cycles(&ctx).await;
    assert_eq!(outcomes2.len(), 1);
    assert_eq!(outcomes2[0].units_removed, 2_000);
    assert_eq!(outcomes2[0].units_delivered, 2_000);
    assert_eq!(outcomes2[0].asteroid_remaining, 0);
}

#[tokio::test]
async fn gh1144_mining_deactivate_after_tidi_anchoring_and_advancetime_avoids_24h_sleep_overflow() {
    use crate::services::serverops_cluster::{
        emit_sim_clock_rebase_on_entry_if_needed, evaluate_system_tidi_autoscaler_window,
    };

    let seed_mining_ctx = || async {
        let ctx = make_ctx();
        let char_id = 90_000_001_i64;
        let ship_id = 890_001_i64;
        let mod_id = 890_002_i64;
        let ast_id = 890_003_i64;
        let sys_id = 30_000_142_u32;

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
                    type_id: 32880,
                    owner_id: char_id,
                    location_id: i64::from(sys_id),
                    flag: InventoryFlag::Hangar,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            snap.items.insert(
                mod_id,
                InventoryItemRecord {
                    item_id: mod_id,
                    type_id: 483, // Miner I (`miningLaser`)
                    owner_id: char_id,
                    location_id: ship_id,
                    flag: InventoryFlag::HiSlot0,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            snap.module_online_states.insert(mod_id, true);
            snap.skills.entry(char_id).or_default().insert(
                3386,
                TrainedSkillRecord {
                    type_id: 3386,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
            snap.asteroids.insert(
                ast_id,
                AsteroidRecord {
                    asteroid_id: ast_id,
                    solar_system_id: sys_id,
                    belt_id: 0,
                    type_id: 1230,
                    quantity: 5_000,
                    initial_quantity: 5_000,
                    position: (2_000.0, 0.0, 0.0),
                    radius: 100.0,
                },
            );
        });

        let sys = ctx.systems.get_or_spawn(sys_id);
        let _ = sys
            .spawn_ball(Ball {
                id: ast_id,
                type_id: 1230,
                position: DVec3::new(1_000.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 1.0,
                mass: 1e9,
                radius: 50.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            })
            .await;
        let _ = sys
            .spawn_ball(Ball {
                id: ship_id,
                type_id: 32880,
                position: DVec3::ZERO,
                velocity: DVec3::ZERO,
                max_velocity: 200.0,
                inertia: 1.0,
                mass: 1e6,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            })
            .await;
        let _ = sys
            .set_combat_state(
                ship_id,
                CombatState {
                    shield_hp: 500.0,
                    max_shield_hp: 500.0,
                    armor_hp: 500.0,
                    max_armor_hp: 500.0,
                    structure_hp: 500.0,
                    max_structure_hp: 500.0,
                    capacitor: 250.0,
                    max_capacitor: 250.0,
                    signature_radius: 40.0,
                    ..Default::default()
                },
            )
            .await;
        let _ = sys
            .add_target_lock(
                ship_id,
                TargetLock {
                    target_id: ast_id,
                    lock_time_ms: 1_000.0,
                    remaining_lock_ms: 0.0,
                    locked: true,
                    max_range_m: Some(20_000.0),
                },
            )
            .await;
        let mut fit = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).unwrap();
        if let Some(m) = fit.modules.get_mut(&mod_id) {
            m.state = eve_dogma::ModuleState::Online;
        }
        ctx.store_ship_fitting(ship_id, fit);
        (ctx, char_id, ship_id, mod_id, ast_id, sys_id)
    };

    let day_ticks: i64 = 86_400 * 10_000_000;
    let max_skew_ticks: i64 = 5 * 10_000_000;
    let advancetime_secs = 1_119_223_u64; // ~12.95 days as observed in #1143 / #1144

    // Case 1: `/advancetime` (~12.95d) followed by TiDi autoscaler tighten -> relax + entry rebase.
    let (ctx, char_id, ship_id, mod_id, ast_id, sys_id) = seed_mining_ctx().await;
    ctx.advance_secs_without_sim_clock_rebase(advancetime_secs);
    let _ = evaluate_system_tidi_autoscaler_window(&ctx, sys_id, 520.0, Some(38.5), 10.0, 10);
    let _ = evaluate_system_tidi_autoscaler_window(&ctx, sys_id, 520.0, None, 12.0, 12);
    let _ = evaluate_system_tidi_autoscaler_window(&ctx, sys_id, 5.0, None, 17.0, 17);
    let _ = evaluate_system_tidi_autoscaler_window(&ctx, sys_id, 5.0, None, 18.0, 18);
    let _ = evaluate_system_tidi_autoscaler_window(&ctx, sys_id, 5.0, None, 20.0, 20);
    let _ = emit_sim_clock_rebase_on_entry_if_needed(&ctx, char_id, sys_id);

    let _ = ctx.drain_notifications_for_char(char_id);
    activate(&ctx, char_id, ship_id, sys_id, mod_id, ast_id)
        .await
        .expect("activate after /advancetime + TiDi autoscaler");
    let _ = deactivate(&ctx, char_id, Some(ship_id), mod_id)
        .await
        .expect("active mining cycle")
        .expect("deactivate mining laser");

    let client_sim_ft = crate::router::host_wall_blueos_filetime_ticks();
    let notifs = ctx.drain_notifications_for_char(char_id);
    let mut saw_stop_actual_time = false;
    for n in notifs.iter().filter(|n| n.event == "OnGodmaShipEffect") {
        let t_ft = n.args[2].as_i64().expect("OnGodmaShipEffect t");
        let start_ft = n.args[6].as_i64().expect("OnGodmaShipEffect startTime");
        assert!((t_ft - client_sim_ft).abs() < max_skew_ticks && t_ft - client_sim_ft < day_ticks);
        assert!(
            (start_ft - client_sim_ft).abs() < max_skew_ticks
                && start_ft - client_sim_ft < day_ticks
        );
        if let Some(stop_ft) = n.args.get(10).and_then(eve_proto::PyRep::as_i64) {
            saw_stop_actual_time = true;
            assert!(
                (stop_ft - client_sim_ft).abs() < max_skew_ticks
                    && stop_ft - client_sim_ft < day_ticks,
                "actualStopTime would trigger >24h SleepSim overflow in godma.ActualStopEffect: delta_ms={}",
                (stop_ft - client_sim_ft) / 10_000
            );
        }
    }
    assert!(saw_stop_actual_time, "expected deactivate OnGodmaShipEffect with actualStopTime");
    for n in notifs.iter().filter(|n| n.event == "OnSpecialFX") {
        let fx_start = n.args[11].as_i64().expect("OnSpecialFX startTime");
        assert!(
            (fx_start - client_sim_ft).abs() < max_skew_ticks && fx_start - client_sim_ft < day_ticks
        );
    }

    // Case 2: TiDi autoscaler engages BEFORE `/advancetime` (~12.95d) runs.
    let (ctx2, char_id2, ship_id2, mod_id2, ast_id2, sys_id2) = seed_mining_ctx().await;
    let _ = evaluate_system_tidi_autoscaler_window(&ctx2, sys_id2, 520.0, Some(38.5), 10.0, 10);
    let _ = evaluate_system_tidi_autoscaler_window(&ctx2, sys_id2, 520.0, None, 12.0, 12);
    ctx2.advance_secs_without_sim_clock_rebase(advancetime_secs);

    let _ = ctx2.drain_notifications_for_char(char_id2);
    activate(&ctx2, char_id2, ship_id2, sys_id2, mod_id2, ast_id2)
        .await
        .expect("activate with pre-existing TiDi anchor + /advancetime");
    let _ = deactivate(&ctx2, char_id2, Some(ship_id2), mod_id2)
        .await
        .expect("active mining cycle")
        .expect("deactivate mining laser");
    let client_sim_ft2 = crate::router::host_wall_blueos_filetime_ticks();
    let stop_notifs2: Vec<_> = ctx2
        .drain_notifications_for_char(char_id2)
        .into_iter()
        .filter(|n| n.event == "OnGodmaShipEffect")
        .collect();
    assert_eq!(stop_notifs2.len(), 2);
    for n in stop_notifs2 {
        if let Some(stop_ft) = n.args.get(10).and_then(eve_proto::PyRep::as_i64) {
            assert!(
                (stop_ft - client_sim_ft2).abs() < max_skew_ticks
                    && stop_ft - client_sim_ft2 < day_ticks,
                "actualStopTime drifted when TiDi anchor preceded /advancetime: delta_ms={}",
                (stop_ft - client_sim_ft2) / 10_000
            );
        }
    }
}

#[tokio::test]
async fn test_mining_activation_respects_active_vs_gate_cloak_and_defers_gate_break() {
    let ctx = make_ctx();
    let char_id = 90_000_001;
    let ship_id = 805_001;
    let mod_id = 805_002;
    let ast_id = 805_003;
    let unlocked_ast_id = 805_004;
    let sys_id = 30_000_142;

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
                type_id: 32880,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_id,
            InventoryItemRecord {
                item_id: mod_id,
                type_id: 483,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(mod_id, true);
        snap.skills.entry(char_id).or_default().insert(
            3386,
            TrainedSkillRecord {
                type_id: 3386,
                level: 5,
                skill_points: 256_000.0,
            },
        );
        snap.asteroids.insert(
            ast_id,
            AsteroidRecord {
                asteroid_id: ast_id,
                solar_system_id: sys_id,
                belt_id: 0,
                type_id: 1230,
                quantity: 1_000,
                initial_quantity: 1_000,
                position: (2_000.0, 0.0, 0.0),
                radius: 100.0,
            },
        );
        snap.asteroids.insert(
            unlocked_ast_id,
            AsteroidRecord {
                asteroid_id: unlocked_ast_id,
                solar_system_id: sys_id,
                belt_id: 0,
                type_id: 1230,
                quantity: 1_000,
                initial_quantity: 1_000,
                position: (2_500.0, 0.0, 0.0),
                radius: 100.0,
            },
        );
    });
    ctx.invalidate_ship_fitting(ship_id);

    let sys = ctx.systems.get_or_spawn(sys_id);
    let _ = sys
        .spawn_ball(Ball {
            id: ast_id,
            type_id: 1230,
            position: DVec3::new(2_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1e9,
            radius: 100.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    let _ = sys
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 32880,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 200.0,
            inertia: 1.0,
            mass: 1e6,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    sys.add_target_lock(
        ship_id,
        TargetLock {
            target_id: ast_id,
            lock_time_ms: 1000.0,
            remaining_lock_ms: 0.0,
            locked: true,
            max_range_m: Some(20_000.0),
        },
    )
    .await
    .unwrap();

    // Non-gate active cloak still rejects direct mining activation with CannotActivateWhileCloaked.
    sys.set_combat_state(
        ship_id,
        CombatState {
            is_cloaked: true,
            gate_cloak_remaining_ticks: 0,
            capacitor: 250.0,
            max_capacitor: 250.0,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let active_err = activate(&ctx, char_id, ship_id, sys_id, mod_id, ast_id)
        .await
        .expect_err("non-gate active cloak must reject mining activation");
    assert_eq!(active_err.code, MiningStopReason::Cloaked.code());

    // Gate cloak allows check_requirements; failed handle_module_cycles (unlocked target) preserves gate cloak.
    sys.set_combat_state(
        ship_id,
        CombatState {
            is_cloaked: true,
            gate_cloak_remaining_ticks: 30,
            undock_invulnerable_remaining_ticks: 15,
            capacitor: 250.0,
            max_capacitor: 250.0,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let _ = ctx.drain_notifications_for_char(char_id);
    let mut sess = eve_machonet::SessionState {
        user_id: Some(90_000_001),
        character_id: Some(char_id),
        solar_system_id: Some(sys_id),
        ship_id: Some(ship_id),
        ..Default::default()
    };
    let kw = HashMap::new();
    let unlocked_err = crate::services::inventory_fitting::fitting_module_cycles::handle_module_cycles(
        &ctx,
        &mut sess,
        None,
        "dogmaIM",
        "Activate",
        &[
            PyRep::Integer(mod_id),
            PyRep::String("activate".into()),
            PyRep::Integer(unlocked_ast_id),
        ],
        &kw,
    )
    .await
    .unwrap()
    .expect_err("unlocked asteroid under gate cloak must return TargetNotLocked, not ShipCloaked");
    assert_eq!(unlocked_err.code, "TargetNotLocked");
    let cs_err = sys.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!(cs_err.is_cloaked);
    assert_eq!(cs_err.gate_cloak_remaining_ticks, 30);
    assert_eq!(cs_err.undock_invulnerable_remaining_ticks, 15);
    assert!(active_cycles_for_ship(&ctx, ship_id).is_empty());
    let err_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(!err_notifs.iter().any(|n| n.event == "OnJumpCloakCancelled" || n.event == "OnInvulnCancelled"));

    // Valid gate-cloaked activation via handle_module_cycles commits cycle and breaks gate cloak on finish.
    let ok = crate::services::inventory_fitting::fitting_module_cycles::handle_module_cycles(
        &ctx,
        &mut sess,
        None,
        "dogmaIM",
        "Activate",
        &[
            PyRep::Integer(mod_id),
            PyRep::String("activate".into()),
            PyRep::Integer(ast_id),
        ],
        &kw,
    )
    .await
    .unwrap()
    .expect("gate-cloaked mining laser activation via handle_module_cycles must succeed");
    assert_eq!(ok.dict_get("moduleID").and_then(PyRep::as_i64), Some(mod_id));
    assert_eq!(active_cycles_for_ship(&ctx, ship_id).len(), 1);
    let cs_ok = sys.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!(!cs_ok.is_cloaked);
    assert_eq!(cs_ok.gate_cloak_remaining_ticks, 0);
    assert_eq!(cs_ok.undock_invulnerable_remaining_ticks, 0);
    let ok_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(ok_notifs.iter().any(|n| n.event == "OnJumpCloakCancelled"));
}

// Issue #1628: mining out-of-range activation returns typed UserError::TargetTooFar args.
#[tokio::test(flavor = "multi_thread")]
async fn test_mining_out_of_range_returns_typed_target_too_far_user_error() {
    let ctx = make_ctx();
    let char_id = 90_000_001_i64;
    let ship_id = 806_001_i64;
    let mod_id = 806_002_i64;
    let far_ast_id = 806_003_i64;
    let unknown_ast_id = 806_004_i64;
    let blank_ast_id = 806_005_i64;
    let sys_id = 30_000_142_u32;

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
                type_id: 32880,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_id,
            InventoryItemRecord {
                item_id: mod_id,
                type_id: 483, // Miner I (`maxRange` = 10_000.0 m in `make_ctx`)
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(mod_id, true);
        snap.asteroids.insert(
            far_ast_id,
            AsteroidRecord {
                asteroid_id: far_ast_id,
                solar_system_id: sys_id,
                belt_id: 0,
                type_id: 1230, // Veldspar
                quantity: 5_000,
                initial_quantity: 5_000,
                position: (778_000.0, 0.0, 0.0),
                radius: 100.0,
            },
        );
        snap.asteroids.insert(
            unknown_ast_id,
            AsteroidRecord {
                asteroid_id: unknown_ast_id,
                solar_system_id: sys_id,
                belt_id: 0,
                type_id: 999_888, // Not in SDE -> falls back cleanly to `"Target"`
                quantity: 5_000,
                initial_quantity: 5_000,
                position: (50_000.0, 0.0, 0.0),
                radius: 50.0,
            },
        );
        snap.asteroids.insert(
            blank_ast_id,
            AsteroidRecord {
                asteroid_id: blank_ast_id,
                solar_system_id: sys_id,
                belt_id: 0,
                type_id: 999_887, // Minable SDE entry with blank name -> falls back cleanly to `"Target"`
                quantity: 5_000,
                initial_quantity: 5_000,
                position: (50_000.0, 0.0, 0.0),
                radius: 50.0,
            },
        );
    });

    let sys = ctx.systems.get_or_spawn(sys_id);
    sys.spawn_ball(Ball {
        id: ship_id,
        type_id: 32880,
        position: DVec3::ZERO,
        velocity: DVec3::ZERO,
        max_velocity: 200.0,
        inertia: 1.0,
        mass: 1e6,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    })
    .await
    .unwrap();
    for (ast_id, x, radius, tid) in [
        (far_ast_id, 778_000.0, 100.0, 1230_u32),
        (unknown_ast_id, 50_000.0, 50.0, 999_888_u32),
        (blank_ast_id, 50_000.0, 50.0, 999_887_u32),
    ] {
        sys.spawn_ball(Ball {
            id: ast_id,
            type_id: tid,
            position: DVec3::new(x, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1e9,
            radius,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await
        .unwrap();
        sys.add_target_lock(
            ship_id,
            TargetLock {
                target_id: ast_id,
                lock_time_ms: 1000.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: Some(1_000_000.0),
            },
        )
        .await
        .unwrap();
    }
    sys.set_combat_state(
        ship_id,
        CombatState {
            capacitor: 250.0,
            max_capacitor: 250.0,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let _ = ctx.drain_notifications_for_char(char_id);

    // 1. Out-of-range asteroid via `dogmaIM.Activate` returns `TargetOutOfRange` + typed `TargetTooFar` (`targetname`, `module`, `distance` == `maxRange`).
    let mut sess = eve_machonet::SessionState {
        user_id: Some(90_000_001),
        character_id: Some(char_id),
        solar_system_id: Some(sys_id),
        ship_id: Some(ship_id),
        ..Default::default()
    };
    let kw = HashMap::new();
    let oor_err = crate::services::inventory_fitting::fitting_module_cycles::handle_module_cycles(
        &ctx,
        &mut sess,
        None,
        "dogmaIM",
        "Activate",
        &[
            PyRep::Integer(mod_id),
            PyRep::String("miningLaser".into()),
            PyRep::Integer(far_ast_id),
            PyRep::Integer(1000),
        ],
        &kw,
    )
    .await
    .unwrap()
    .expect_err("out-of-range mining activation must fail");
    assert_eq!(oor_err.code, MiningStopReason::OutOfRange.code());
    assert!(active_cycles_for_ship(&ctx, ship_id).is_empty());
    assert!(ctx.drain_notifications_for_char(char_id).is_empty());
    assert_eq!(
        sys.get_combat_state(ship_id).await.unwrap().unwrap().capacitor,
        250.0
    );

    let client_err = oor_err.to_client_error("dogmaIM", "Activate");
    match &client_err {
        eve_proto::ClientError::User { key, args } => {
            assert_eq!(*key, eve_proto::UserErrorKey::TargetTooFar);
            assert!(args.contains(&("targetname".to_string(), PyRep::String("Veldspar".into()))));
            assert!(args.contains(&("module".to_string(), PyRep::Integer(483))));
            assert!(args.contains(&("distance".to_string(), PyRep::Real(10_000.0))));
        }
        other => panic!("expected UserError TargetTooFar, got {other:?}"),
    }
    let PyRep::Tuple(parts) = client_err.to_macho_error_body(6) else {
        panic!("expected ErrorResponse tuple");
    };
    assert_eq!(parts[1], PyRep::Integer(eve_proto::MACHONETERR_WRAPPEDEXCEPTION));
    let PyRep::Tuple(inner) = &parts[2] else {
        panic!("expected inner payload tuple");
    };
    let PyRep::Bytes(raw) = &inner[0] else {
        panic!("expected marshaled exception bytes");
    };
    let PyRep::ObjectEx { header, .. } = eve_proto::marshal::decode(raw).unwrap() else {
        panic!("expected UserError ObjectEx");
    };
    let PyRep::Tuple(hdr) = *header else {
        panic!("expected header tuple");
    };
    assert_eq!(hdr[0], PyRep::Token("eveexceptions.UserError".into()));
    let PyRep::Tuple(u_args) = &hdr[1] else {
        panic!("expected UserError args");
    };
    assert_eq!(u_args[0].as_str(), Some("TargetTooFar"));
    let PyRep::Dict(entries) = &u_args[1] else {
        panic!("expected UserError dict");
    };
    assert!(entries.contains(&(PyRep::ascii_bytes("targetname"), PyRep::ascii_bytes("Veldspar"))));
    assert!(entries.contains(&(PyRep::ascii_bytes("module"), PyRep::Integer(483))));
    assert!(entries.contains(&(PyRep::ascii_bytes("distance"), PyRep::Real(10_000.0))));

    // 2. Unknown asteroid type falls back to `"Target"` in `check_requirements`, and blank SDE ore names fall back cleanly via `activate`.
    let fb_cycle = ActiveMiningCycle {
        char_id,
        ship_id,
        module_id: mod_id,
        target_id: unknown_ast_id,
        solar_system_id: sys_id,
        kind: MiningKind::Asteroid,
        effect_name: "miningLaser".into(),
        cycle_start_ms: 0,
        duration_ms: 60_000,
    };
    let fb_err = match check_requirements(&ctx, &fb_cycle).await {
        Err(e) => e,
        Ok(_) => panic!("out-of-range unknown-type asteroid check_requirements must fail"),
    };
    assert_eq!(fb_err.code, "TargetOutOfRange");
    match fb_err.to_client_error("dogmaIM", "Activate") {
        eve_proto::ClientError::User { key, args } => {
            assert_eq!(key, eve_proto::UserErrorKey::TargetTooFar);
            assert!(args.contains(&("targetname".to_string(), PyRep::String("Target".into()))));
            assert!(args.contains(&("module".to_string(), PyRep::Integer(483))));
            assert!(args.contains(&("distance".to_string(), PyRep::Real(10_000.0))));
        }
        other => panic!("expected UserError TargetTooFar, got {other:?}"),
    }

    let mut blank_sde = (*ctx.sde).clone();
    blank_sde.types.insert(
        999_887,
        make_inv_type(
            999_887,
            462,
            25,
            "   ",
            0.1,
            0.0,
            None,
            HashMap::from([(attr::REQUIRED_SKILL_1, 3386.0)]),
        ),
    );
    let blank_ctx = ServerContext::with_sde_and_repository(
        Arc::new(blank_sde),
        Arc::clone(&ctx.db),
    );
    let blank_sys = blank_ctx.systems.get_or_spawn(sys_id);
    blank_sys
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 32880,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 200.0,
            inertia: 1.0,
            mass: 1e6,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await
        .unwrap();
    blank_sys
        .spawn_ball(Ball {
            id: blank_ast_id,
            type_id: 999_887,
            position: DVec3::new(50_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1e9,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await
        .unwrap();
    blank_sys
        .add_target_lock(
            ship_id,
            TargetLock {
                target_id: blank_ast_id,
                lock_time_ms: 1000.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: Some(1_000_000.0),
            },
        )
        .await
        .unwrap();
    let blank_err = activate(&blank_ctx, char_id, ship_id, sys_id, mod_id, blank_ast_id)
        .await
        .expect_err("out-of-range blank-name asteroid activation must fail");
    assert_eq!(blank_err.code, "TargetOutOfRange");
    match blank_err.to_client_error("dogmaIM", "Activate") {
        eve_proto::ClientError::User { key, args } => {
            assert_eq!(key, eve_proto::UserErrorKey::TargetTooFar);
            assert!(args.contains(&("targetname".to_string(), PyRep::String("Target".into()))));
            assert!(args.contains(&("module".to_string(), PyRep::Integer(483))));
            assert!(args.contains(&("distance".to_string(), PyRep::Real(10_000.0))));
        }
        other => panic!("expected UserError TargetTooFar, got {other:?}"),
    }
}

#[tokio::test]
async fn on_special_fx_start_time_uses_anchored_sim_filetime_under_tidi() {
    use eve_db::clock::{FILETIME_TICKS_PER_MS, FILETIME_TICKS_PER_SEC, SimFileTime};

    let ctx = make_ctx();
    let char_id = 90_000_001_i64;
    let ship_id = 809_001_i64;
    let mod_id = 809_002_i64;
    let ast_id = 809_003_i64;
    let sys_id = 30_000_142_u32;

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
                type_id: 32880,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_id,
            InventoryItemRecord {
                item_id: mod_id,
                type_id: 483,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(mod_id, true);
        snap.skills.entry(char_id).or_default().insert(
            3386,
            TrainedSkillRecord {
                type_id: 3386,
                level: 5,
                skill_points: 256_000.0,
            },
        );
        snap.asteroids.insert(
            ast_id,
            AsteroidRecord {
                asteroid_id: ast_id,
                solar_system_id: sys_id,
                belt_id: 0,
                type_id: 1230,
                quantity: 5_000,
                initial_quantity: 5_000,
                position: (2_000.0, 0.0, 0.0),
                radius: 100.0,
            },
        );
    });

    let sys = ctx.systems.get_or_spawn(sys_id);
    sys.spawn_ball(Ball {
        id: ast_id,
        type_id: 1230,
        position: DVec3::new(1_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 0.0,
        inertia: 1.0,
        mass: 1e9,
        radius: 50.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    })
    .await
    .unwrap();
    sys.spawn_ball(Ball {
        id: ship_id,
        type_id: 32880,
        position: DVec3::ZERO,
        velocity: DVec3::ZERO,
        max_velocity: 200.0,
        inertia: 1.0,
        mass: 1e6,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    })
    .await
    .unwrap();
    sys.set_combat_state(
        ship_id,
        CombatState {
            shield_hp: 500.0,
            max_shield_hp: 500.0,
            armor_hp: 500.0,
            max_armor_hp: 500.0,
            structure_hp: 500.0,
            max_structure_hp: 500.0,
            capacitor: 250.0,
            max_capacitor: 250.0,
            signature_radius: 40.0,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    sys.add_target_lock(
        ship_id,
        TargetLock {
            target_id: ast_id,
            lock_time_ms: 1_000.0,
            remaining_lock_ms: 0.0,
            locked: true,
            max_range_m: Some(20_000.0),
        },
    )
    .await
    .unwrap();
    let mut fit = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).unwrap();
    if let Some(m) = fit.modules.get_mut(&mod_id) {
        m.state = eve_dogma::ModuleState::Online;
    }
    ctx.store_ship_fitting(ship_id, fit);

    // Freeze virtual wall clock and anchor system sim clock -300s behind it at TiDi = 0.25.
    ctx.set_clock(Arc::new(eve_db::clock::VirtualServerClock::with_fixed_base(
        1_775_400_000,
    )));
    let _ = ctx.anchor_system_sim_clock_with_offset_ms(sys_id, -300_000, 0.25);
    let wall_0 = ctx.now_machonet_wall_filetime();
    let sim_0 = ctx.peek_system_sim_filetime(sys_id).expect("anchored sim clock");
    assert_eq!(sim_0.as_ticks() - wall_0.as_ticks(), -300_000 * FILETIME_TICKS_PER_MS);
    let _ = ctx.drain_notifications_for_char(char_id);

    activate(&ctx, char_id, ship_id, sys_id, mod_id, ast_id)
        .await
        .expect("activate mining laser under TiDi + offset");
    let start_notifs = ctx.drain_notifications_for_char(char_id);
    let sfx_start = start_notifs
        .iter()
        .find(|n| n.event == "OnSpecialFX")
        .expect("activate must emit OnSpecialFX");
    let fx_start_ft = SimFileTime::from_ticks(
        sfx_start.args[11]
            .as_i64()
            .expect("OnSpecialFX start_time integer"),
    );
    assert!(
        (0..=5).contains(&(fx_start_ft.as_ticks() - sim_0.as_ticks())),
        "OnSpecialFX start_time ({}) must align with anchored SimFileTime ({}), not WallFileTime ({})",
        fx_start_ft.as_ticks(),
        sim_0.as_ticks(),
        wall_0.as_ticks(),
    );

    // Advance 12 wall seconds at TiDi = 0.25 -> sim clock advances +3s (wall - sim = 309s).
    ctx.advance_secs(12);
    let wall_1 = ctx.now_machonet_wall_filetime();
    let sim_1 = ctx.peek_system_sim_filetime(sys_id).expect("anchored sim clock after advance");
    assert_eq!(wall_1, wall_0.saturating_add_secs(12));
    assert_eq!(sim_1, sim_0.saturating_add_secs(3));

    let _ = deactivate(&ctx, char_id, Some(ship_id), mod_id)
        .await
        .expect("active mining cycle")
        .expect("deactivate mining laser");
    let stop_notifs = ctx.drain_notifications_for_char(char_id);
    let sfx_stop = stop_notifs
        .iter()
        .find(|n| n.event == "OnSpecialFX")
        .expect("deactivate must emit OnSpecialFX");
    let fx_stop_ft = SimFileTime::from_ticks(
        sfx_stop.args[11]
            .as_i64()
            .expect("OnSpecialFX stop start_time integer"),
    );
    assert!(
        (0..=5).contains(&(fx_stop_ft.as_ticks() - sim_1.as_ticks())),
        "OnSpecialFX deactivation start_time ({}) must track dilated SimFileTime ({})",
        fx_stop_ft.as_ticks(),
        sim_1.as_ticks(),
    );
    assert!(
        ((3 * FILETIME_TICKS_PER_SEC - 5)..=(3 * FILETIME_TICKS_PER_SEC + 5))
            .contains(&(fx_stop_ft.as_ticks() - fx_start_ft.as_ticks())),
        "OnSpecialFX delta ({}) must equal +3 sim seconds under TiDi = 0.25",
        fx_stop_ft.as_ticks() - fx_start_ft.as_ticks(),
    );
}

#[tokio::test]
async fn ball_removal_and_destruction_prune_mining_cycles_and_prevent_resurrection() {
    let ctx = make_ctx();
    let base_char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    let ast_id = 895_001_i64;

    let ship_remove = 895_101_i64;
    let mod_remove = 895_102_i64;
    let char_remove = 90_000_001_i64;

    let ship_destroy = 895_201_i64;
    let mod_destroy = 895_202_i64;
    let char_destroy = 90_895_201_i64;

    let ship_dock = 895_301_i64;
    let mod_dock = 895_302_i64;
    let char_dock = 90_895_301_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let template = snap
            .characters
            .get(&base_char_id)
            .cloned()
            .expect("seed character");
        for (cid, sid, mid) in [
            (char_remove, ship_remove, mod_remove),
            (char_destroy, ship_destroy, mod_destroy),
            (char_dock, ship_dock, mod_dock),
        ] {
            let mut ch = template.clone();
            ch.character_id = cid;
            ch.user_id = cid as u64;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = sid;
            snap.characters.insert(cid, ch);
            snap.items.insert(
                sid,
                InventoryItemRecord {
                    item_id: sid,
                    type_id: 32880,
                    owner_id: cid,
                    location_id: i64::from(sys_id),
                    flag: InventoryFlag::Hangar,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            snap.items.insert(
                mid,
                InventoryItemRecord {
                    item_id: mid,
                    type_id: 483,
                    owner_id: cid,
                    location_id: sid,
                    flag: InventoryFlag::HiSlot0,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            snap.module_online_states.insert(mid, true);
            snap.skills.entry(cid).or_default().insert(
                3386,
                TrainedSkillRecord {
                    type_id: 3386,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }
        snap.asteroids.insert(
            ast_id,
            AsteroidRecord {
                asteroid_id: ast_id,
                solar_system_id: sys_id,
                belt_id: 0,
                type_id: 1230,
                quantity: 10_000,
                initial_quantity: 10_000,
                position: (1_000.0, 0.0, 0.0),
                radius: 50.0,
            },
        );
    });

    let sys = ctx.systems.get_or_spawn(sys_id);
    sys.spawn_ball(Ball {
        id: ast_id,
        type_id: 1230,
        position: DVec3::new(1_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 0.0,
        inertia: 1.0,
        mass: 1e9,
        radius: 50.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    })
    .await
    .unwrap();

    for (cid, sid, mid) in [
        (char_remove, ship_remove, mod_remove),
        (char_destroy, ship_destroy, mod_destroy),
        (char_dock, ship_dock, mod_dock),
    ] {
        sys.spawn_ball_with_combat(
            Ball {
                id: sid,
                type_id: 32880,
                position: DVec3::ZERO,
                velocity: DVec3::ZERO,
                max_velocity: 200.0,
                inertia: 1.0,
                mass: 1e6,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState {
                shield_hp: 0.0,
                max_shield_hp: 0.0,
                armor_hp: 0.0,
                max_armor_hp: 0.0,
                structure_hp: 10.0,
                max_structure_hp: 10.0,
                capacitor: 250.0,
                max_capacitor: 250.0,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        sys.add_target_lock(
            sid,
            TargetLock {
                target_id: ast_id,
                lock_time_ms: 1_000.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: Some(20_000.0),
            },
        )
        .await
        .unwrap();
        activate(&ctx, cid, sid, sys_id, mid, ast_id)
            .await
            .expect("mining laser activate should succeed");
    }

    assert_eq!(sys.view().mining_cycles.len(), 3);

    // 1. Removing a ship ball removes only that ship's mining cycles from SystemView.
    let removed_cycle = sys
        .view()
        .mining_cycles
        .get(&mod_remove)
        .cloned()
        .expect("mod_remove cycle must be active before remove_ball");
    assert!(sys.remove_ball(ship_remove).await.is_some());
    assert!(!sys.view().mining_cycles.contains_key(&mod_remove));
    assert!(active_cycles_for_ship(&ctx, ship_remove).is_empty());
    assert!(sys.view().mining_cycles.contains_key(&mod_destroy));
    assert!(sys.view().mining_cycles.contains_key(&mod_dock));

    // Race-safe cycle update must not resurrect a removed/stopped mining cycle.
    assert_eq!(
        sys.update_mining_cycle_if_present_sync(removed_cycle),
        Ok(false)
    );
    assert!(!sys.view().mining_cycles.contains_key(&mod_remove));

    // 2. Destroying a ship ball via lethal damage automatically prunes its mining cycles.
    let (_, destroyed, _) = sys
        .apply_damage(
            ship_destroy,
            eve_destiny::DamageVector {
                em: 100_000.0,
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .expect("ship_destroy must exist");
    assert!(destroyed);
    assert!(!sys.view().mining_cycles.contains_key(&mod_destroy));
    assert!(active_cycles_for_ship(&ctx, ship_destroy).is_empty());
    assert!(sys.view().mining_cycles.contains_key(&mod_dock));

    // 3. Accepting docking removes the remaining ship's mining cycles too.
    assert!(sys
        .accept_docking(ship_dock, 60_003_760, DVec3::new(10_000.0, 0.0, 0.0))
        .await
        .is_some());
    assert!(sys.view().mining_cycles.is_empty());
    assert!(active_cycles_for_ship(&ctx, ship_dock).is_empty());
}

#[tokio::test]
async fn activate_on_cold_solar_system_fails_closed_without_waking() {
    let ctx = make_ctx();
    let char_id = 90_000_001_i64;
    let ship_id = 896_001_i64;
    let mod_id = 896_002_i64;
    let ast_id = 896_003_i64;
    let cold_sys_id = 30_000_144_u32;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = cold_sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 32880,
                owner_id: char_id,
                location_id: i64::from(cold_sys_id),
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_id,
            InventoryItemRecord {
                item_id: mod_id,
                type_id: 483,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(mod_id, true);
        snap.asteroids.insert(
            ast_id,
            AsteroidRecord {
                asteroid_id: ast_id,
                solar_system_id: cold_sys_id,
                belt_id: 0,
                type_id: 1230,
                quantity: 1_000,
                initial_quantity: 1_000,
                position: (1_000.0, 0.0, 0.0),
                radius: 50.0,
            },
        );
    });

    assert!(ctx.systems.get_handle(cold_sys_id).is_none());
    assert_eq!(
        ctx.systems.system_lifecycle_state(cold_sys_id),
        crate::system_actor::SystemLifecycleState::Cold
    );

    let err = activate(&ctx, char_id, ship_id, cold_sys_id, mod_id, ast_id)
        .await
        .expect_err("activating mining module in Cold solar system must fail closed");
    assert_eq!(err.code, "NotInSpace");
    assert!(ctx.systems.get_handle(cold_sys_id).is_none());
    assert_eq!(
        ctx.systems.system_lifecycle_state(cold_sys_id),
        crate::system_actor::SystemLifecycleState::Cold
    );
    assert!(ctx.systems.all_mining_cycles().is_empty());
    assert!(active_cycles_for_ship(&ctx, ship_id).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turret_depletion_belt_and_ice_respawn_on_timer_and_downtime_while_non_belt_evicts() {
    use crate::system_actor::{
        AsteroidState, SessionArrivalWakeReason, SystemCommand, DEFAULT_DOWNTIME_UTC_SECS_OF_DAY,
    };
    use eve_db::ServerClock;
    use eve_sde::{SolarSystem, StargateJump, StationInfo};

    fn make_belt_inv_type(
        type_id: u32,
        group_id: u32,
        category_id: u32,
        radius: f64,
        mass: f64,
        volume: f64,
    ) -> InvType {
        InvType {
            type_id,
            group_id,
            category_id,
            name: format!("Type-{type_id}"),
            mass,
            volume,
            capacity: 0.0,
            portion_size: 1,
            radius,
            base_price: 100.0,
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
            default_attributes: HashMap::new(),
        }
    }

    fn make_test_belt_sde() -> Arc<SdeRegistry> {
        let mut sde = SdeRegistry::with_canonical_seed();
        sde.types.insert(6, make_belt_inv_type(6, 6, 2, 50_000.0, 1.0e20, 1.0e12));
        sde.types.insert(15, make_belt_inv_type(15, 9, 3, 1_500.0, 1.0e12, 1.0e9));
        sde.types.insert(16, make_belt_inv_type(16, 10, 2, 12_000.0, 1.0e12, 1.0e9));
        sde.types.insert(1529, make_belt_inv_type(1529, 15, 3, 25_000.0, 1.0e15, 1.0e12));
        sde.types.insert(1230, make_belt_inv_type(1230, 462, 25, 250.0, 1.0e6, 0.1));
        sde.types.insert(16264, make_belt_inv_type(16264, 465, 25, 450.0, 1.0e6, 1_000.0));

        let station_info = StationInfo {
            station_id: 60_999_001,
            solar_system_id: 30_009_999,
            constellation_id: 20_009_999,
            region_id: 10_009_999,
            station_type_id: 1529,
            name: "TestSystem IV - Caldari Navy Assembly Plant".into(),
            position: DVec3::new(3.0e9, 1.0e8, -2.0e9),
            owner_corporation_id: 1_000_009,
            owner_faction_id: Some(500_001),
            operation_id: 1,
            reprocessing_efficiency: 0.5,
            reprocessing_stations_take: 0.05,
            is_conquerable: false,
            orbit_id: None,
            has_clone_bay: true,
        };
        sde.stations.insert(60_999_001, station_info.clone());
        sde.solar_systems.insert(
            30_009_999,
            SolarSystem {
                solar_system_id: 30_009_999,
                constellation_id: 20_009_999,
                region_id: 10_009_999,
                name: "TestSystem".into(),
                security_status: 0.75,
                radius: 1.0e12,
                galactic_pos_ly: [0.0, 0.0, 0.0],
                planet_ids: vec![40_999_001],
                stations: vec![station_info],
                wormhole_class_id: None,
            },
        );
        sde.jumps.insert(
            50_999_001,
            StargateJump {
                stargate_id: 50_999_001,
                from_solar_system_id: 30_009_999,
                to_solar_system_id: 30_000_142,
                destination_stargate_id: 50_000_001,
                position: DVec3::new(-2.0e9, 0.0, 1.0e9),
            },
        );
        Arc::new(sde)
    }

    const ATTR_CAPACITOR_NEED: u16 = 6;
    const ATTR_CAPACITY: u16 = 38;
    const ATTR_MAX_RANGE: u16 = 54;
    const ATTR_DURATION: u16 = 73;
    const ATTR_MINING_AMOUNT: u16 = 77;
    const ATTR_REQUIRED_SKILL_1: u16 = 182;
    const ATTR_GENERAL_MINING_HOLD: u16 = 1556;

    let mut sde = make_test_belt_sde();
    {
        let sde_mut = Arc::get_mut(&mut sde).expect("unique SDE Arc");
        sde_mut.effects.insert(
            101,
            DogmaEffectType {
                effect_id: 101,
                name: "miningLaser".into(),
                effect_category: 1,
                is_offensive: false,
                is_assistance: false,
                ..Default::default()
            },
        );
        sde_mut.types.insert(3386, make_belt_inv_type(3386, 255, 16, 0.0, 0.0, 0.01));
        sde_mut.types.insert(16281, make_belt_inv_type(16281, 255, 16, 0.0, 0.0, 0.01));
        sde_mut
            .types
            .get_mut(&1230)
            .unwrap()
            .default_attributes
            .insert(ATTR_REQUIRED_SKILL_1, 3386.0);
        sde_mut
            .types
            .get_mut(&16_264)
            .unwrap()
            .default_attributes
            .insert(ATTR_REQUIRED_SKILL_1, 16281.0);

        let mut miner = make_belt_inv_type(483, 54, 7, 1.0, 1.0, 5.0);
        miner.default_effect_id = Some(101);
        miner.effect_ids = vec![101, 12, 16];
        miner.default_attributes = HashMap::from([
            (ATTR_CAPACITOR_NEED, 10.0),
            (ATTR_MAX_RANGE, 10_000.0),
            (ATTR_DURATION, 10_000.0),
            (ATTR_MINING_AMOUNT, 100.0),
            (ATTR_REQUIRED_SKILL_1, 3386.0),
        ]);
        sde_mut.types.insert(483, miner);

        let mut ice_harvester = make_belt_inv_type(16_278, 54, 7, 1.0, 1.0, 5.0);
        ice_harvester.default_effect_id = Some(101);
        ice_harvester.effect_ids = vec![101, 12, 16];
        ice_harvester.default_attributes = HashMap::from([
            (ATTR_CAPACITOR_NEED, 10.0),
            (ATTR_MAX_RANGE, 10_000.0),
            (ATTR_DURATION, 10_000.0),
            (ATTR_MINING_AMOUNT, 2_000.0),
            (ATTR_REQUIRED_SKILL_1, 16281.0),
        ]);
        sde_mut.types.insert(16_278, ice_harvester);

        let mut venture = make_belt_inv_type(32_880, 1283, 6, 40.0, 1.0e6, 2_900.0);
        venture.capacity = 500.0;
        venture.default_attributes = HashMap::from([
            (ATTR_CAPACITY, 500.0),
            (ATTR_GENERAL_MINING_HOLD, 50_000.0),
            (12, 3.0),
            (13, 3.0),
            (14, 3.0),
            (482, 500.0),
        ]);
        sde_mut.types.insert(32_880, venture);
    }

    let sys_id = 30_009_999u32;
    let char_id = 91_000_001i64;
    let mod_ore_id = 910_101i64;
    let mod_ice_id = 910_102i64;
    let ast_ore_id = 910_001i64;
    let ast_ice_id = 910_002i64;
    let ast_dungeon_id = 910_003i64;

    let repo = Arc::new(WorldRepository::new_empty());
    repo.provision_gm_account("belt_miner", "pw", char_id, "belt_miner");
    let (uid, ship_id) = repo.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.solar_system_id = sys_id;
        ch.station_id = None;
        ch.structure_id = None;
        let sid = ch.active_ship_id;
        let uid = ch.user_id;
        if let Some(it) = snap.items.get_mut(&sid) {
            it.type_id = 32_880;
            it.location_id = i64::from(sys_id);
            it.flag = InventoryFlag::None;
        }
        snap.items.insert(
            mod_ore_id,
            InventoryItemRecord {
                item_id: mod_ore_id,
                type_id: 483,
                owner_id: char_id,
                location_id: sid,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_ice_id,
            InventoryItemRecord {
                item_id: mod_ice_id,
                type_id: 16_278,
                owner_id: char_id,
                location_id: sid,
                flag: InventoryFlag::HiSlot1,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(mod_ore_id, true);
        snap.module_online_states.insert(mod_ice_id, true);
        for skill_id in [3386u32, 16_281u32] {
            snap.skills.entry(char_id).or_default().insert(
                skill_id,
                TrainedSkillRecord {
                    type_id: skill_id,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }
        (uid, sid)
    });
    let _ = repo.acquire_online_lock_with_computer_hash(
        uid,
        char_id as u64,
        Some(char_id),
        None,
        true,
        1_800_000_000,
    );

    let clock = Arc::new(eve_db::clock::VirtualServerClock::with_fixed_base(1_800_000_000));
    let ctx = ServerContext::with_sde_and_repository(sde, repo);
    ctx.set_clock(Arc::clone(&clock) as Arc<dyn ServerClock>);
    ctx.systems.set_belt_respawn_interval_secs(3_600);
    ctx.systems
        .set_downtime_utc_secs_of_day(DEFAULT_DOWNTIME_UTC_SECS_OF_DAY);
    ctx.invalidate_and_push_fit(ship_id);

    let sys_h = ctx
        .systems
        .wake_for_session_arrival(sys_id, SessionArrivalWakeReason::LoginInSpace)
        .expect("wake test solar system");
    sys_h
        .spawn_ball_with_combat(
            Ball {
                id: ship_id,
                type_id: 32_880,
                position: DVec3::ZERO,
                velocity: DVec3::ZERO,
                max_velocity: 200.0,
                inertia: 1.0,
                mass: 1.0e6,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState {
                shield_hp: 500.0,
                max_shield_hp: 500.0,
                armor_hp: 500.0,
                max_armor_hp: 500.0,
                structure_hp: 500.0,
                max_structure_hp: 500.0,
                capacitor: 500.0,
                max_capacitor: 500.0,
                signature_radius: 40.0,
                ..Default::default()
            },
        )
        .await
        .expect("spawn mining ship ball");

    let rock_specs = [
        (ast_ore_id, 40_999_002i64, 1230u32, 500u64, 0.1_f64, 1_000.0_f64),
        (ast_ice_id, 40_999_003i64, 16_264u32, 2u64, 1_000.0_f64, 1_050.0_f64),
        (ast_dungeon_id, 0i64, 1230u32, 500u64, 0.1_f64, 1_100.0_f64),
    ];
    for (aid, belt_id, type_id, units, unit_vol, x) in rock_specs {
        ctx.db.with_mut_snapshot(|snap| {
            snap.asteroids.insert(
                aid,
                AsteroidRecord {
                    asteroid_id: aid,
                    solar_system_id: sys_id,
                    belt_id,
                    type_id,
                    quantity: units as i64,
                    initial_quantity: units as i64,
                    position: (x, 0.0, 0.0),
                    radius: 100.0,
                },
            );
        });
        sys_h
            .spawn_asteroid(
                AsteroidState {
                    asteroid_id: aid,
                    belt_id,
                    type_id,
                    initial_units: units,
                    remaining_units: units,
                    unit_volume: unit_vol,
                    depleted: false,
                    respawn_at_tick: None,
                },
                Ball {
                    id: aid,
                    type_id,
                    position: DVec3::new(x, 0.0, 0.0),
                    velocity: DVec3::ZERO,
                    max_velocity: 0.0,
                    inertia: 1.0,
                    mass: 1.0e8,
                    radius: 100.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                },
            )
            .await
            .expect("spawn test asteroid");
    }

    for target_id in [ast_ore_id, ast_ice_id, ast_dungeon_id] {
        sys_h
            .add_target_lock(
                ship_id,
                TargetLock {
                    target_id,
                    lock_time_ms: 1_000.0,
                    remaining_lock_ms: 0.0,
                    locked: true,
                    max_range_m: Some(20_000.0),
                },
            )
            .await
            .expect("lock test asteroid");
    }

    // Phase 1: Turret-deplete belt_id > 0 ore + ice and belt_id == 0 dungeon ore.
    activate(&ctx, char_id, ship_id, sys_id, mod_ore_id, ast_ore_id)
        .await
        .expect("activate Miner I on belt ore");
    activate(&ctx, char_id, ship_id, sys_id, mod_ice_id, ast_ice_id)
        .await
        .expect("activate Ice Harvester I on belt ice");
    clock.advance_secs(11);
    let outs = process_mining_cycles(&ctx).await;
    assert_eq!(outs.len(), 2);
    assert!(outs
        .iter()
        .all(|o| o.stop == Some(MiningStopReason::AsteroidDepleted) && o.asteroid_remaining == 0));

    // Deplete belt_id == 0 dungeon ore rock via turret mining too.
    activate(&ctx, char_id, ship_id, sys_id, mod_ore_id, ast_dungeon_id)
        .await
        .expect("activate Miner I on dungeon ore");
    clock.advance_secs(11);
    let outs_d = process_mining_cycles(&ctx).await;
    assert_eq!(outs_d.len(), 1);
    assert_eq!(outs_d[0].stop, Some(MiningStopReason::AsteroidDepleted));

    // Balls were removed for all 3, belt_id > 0 rocks stay tracked for respawn, while belt_id == 0 evicted.
    for aid in [ast_ore_id, ast_ice_id, ast_dungeon_id] {
        assert!(
            sys_h.get_ball_snapshot(aid).await.unwrap().is_none(),
            "depleted ball {aid} must be removed from ballpark"
        );
    }
    let ore_st = sys_h
        .get_asteroid_state(ast_ore_id)
        .await
        .unwrap()
        .expect("belt ore AsteroidState must stay tracked after turret try_remove_ball");
    assert!(ore_st.depleted && ore_st.remaining_units == 0 && ore_st.respawn_at_tick.is_some());
    let ice_st = sys_h
        .get_asteroid_state(ast_ice_id)
        .await
        .unwrap()
        .expect("belt ice AsteroidState must stay tracked after turret try_remove_ball");
    assert!(ice_st.depleted && ice_st.remaining_units == 0 && ice_st.respawn_at_tick.is_some());
    assert!(
        sys_h.get_asteroid_state(ast_dungeon_id).await.unwrap().is_none(),
        "belt_id == 0 dungeon rock must be evicted from actor_st.asteroids"
    );

    // Phase 2: Timed respawn (StepFullTick -> respawn_due_asteroids_collecting) restores both belt rocks.
    clock.advance_secs(4_000);
    let (step_tx, step_rx) = tokio::sync::oneshot::channel();
    sys_h
        .cmd_sender()
        .send(SystemCommand::StepFullTick {
            dt: 0.1,
            wait_for_post_unlock: true,
            reply: step_tx,
        })
        .await
        .expect("send StepFullTick");
    step_rx.await.expect("StepFullTick completed");
    assert!(sys_h.wait_for_post_unlock_barrier().await);

    let ore_timer = sys_h
        .get_asteroid_state(ast_ore_id)
        .await
        .unwrap()
        .expect("belt ore respawned on timer");
    assert!(!ore_timer.depleted && ore_timer.remaining_units == 500 && ore_timer.respawn_at_tick.is_none());
    assert!(sys_h.get_ball_snapshot(ast_ore_id).await.unwrap().is_some());
    assert_eq!(ctx.db.get_asteroid(ast_ore_id).unwrap().quantity, 500);

    let ice_timer = sys_h
        .get_asteroid_state(ast_ice_id)
        .await
        .unwrap()
        .expect("belt ice respawned on timer");
    assert!(!ice_timer.depleted && ice_timer.remaining_units == 2 && ice_timer.respawn_at_tick.is_none());
    assert!(sys_h.get_ball_snapshot(ast_ice_id).await.unwrap().is_some());
    assert_eq!(ctx.db.get_asteroid(ast_ice_id).unwrap().quantity, 2);
    assert!(sys_h.get_asteroid_state(ast_dungeon_id).await.unwrap().is_none());

    // Phase 3: Deplete both again via turret mining and verify 11:00 UTC downtime respawn restores both.
    for target_id in [ast_ore_id, ast_ice_id] {
        sys_h
            .add_target_lock(
                ship_id,
                TargetLock {
                    target_id,
                    lock_time_ms: 1_000.0,
                    remaining_lock_ms: 0.0,
                    locked: true,
                    max_range_m: Some(20_000.0),
                },
            )
            .await
            .expect("re-lock respawned belt rock");
    }
    activate(&ctx, char_id, ship_id, sys_id, mod_ore_id, ast_ore_id)
        .await
        .expect("re-activate Miner I");
    activate(&ctx, char_id, ship_id, sys_id, mod_ice_id, ast_ice_id)
        .await
        .expect("re-activate Ice Harvester I");
    clock.advance_secs(11);
    let outs2 = process_mining_cycles(&ctx).await;
    assert_eq!(outs2.len(), 2);
    assert!(outs2
        .iter()
        .all(|o| o.stop == Some(MiningStopReason::AsteroidDepleted) && o.asteroid_remaining == 0));

    let dt_restored = sys_h.respawn_depleted_belts_on_downtime();
    assert!(dt_restored >= 2);
    assert!(sys_h.wait_for_post_unlock_barrier().await);

    let ore_dt = sys_h
        .get_asteroid_state(ast_ore_id)
        .await
        .unwrap()
        .expect("belt ore restored at downtime");
    assert!(!ore_dt.depleted && ore_dt.remaining_units == 500);
    assert!(sys_h.get_ball_snapshot(ast_ore_id).await.unwrap().is_some());
    assert_eq!(ctx.db.get_asteroid(ast_ore_id).unwrap().quantity, 500);

    let ice_dt = sys_h
        .get_asteroid_state(ast_ice_id)
        .await
        .unwrap()
        .expect("belt ice restored at downtime");
    assert!(!ice_dt.depleted && ice_dt.remaining_units == 2);
    assert!(sys_h.get_ball_snapshot(ast_ice_id).await.unwrap().is_some());
    assert_eq!(ctx.db.get_asteroid(ast_ice_id).unwrap().quantity, 2);
    assert!(sys_h.get_asteroid_state(ast_dungeon_id).await.unwrap().is_none());
}

#[cfg(test)]
#[path = "mining_cycle_extra_unit_tests.rs"]
mod extra_unit_tests;
