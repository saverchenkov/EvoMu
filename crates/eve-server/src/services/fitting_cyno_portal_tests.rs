#![forbid(unsafe_code)]

use super::*;
use eve_db::{
    FleetRecord, InventoryFlag, InventoryItemRecord, TrainedSkillRecord, VirtualServerClock,
    WorldRepository,
};
use eve_destiny::{Ball, CombatState, MovementMode, SlimItemMeta};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::{InvType, SdeRegistry, SolarSystem};
use glam::DVec3;
use std::sync::{Arc, OnceLock};

#[cfg(test)]
#[path = "fitting_cyno_portal_extra_unit_tests.rs"]
mod extra_unit_tests;

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn custom_inv_type(sde: &SdeRegistry, type_id: u32, group_id: u32, category_id: u32, radius: f64, name: &str, attrs: &[(u16, f64)]) -> InvType {
    let mut t = sde.types.get(&587).expect("seed type").clone();
    t.type_id = type_id;
    t.group_id = group_id;
    t.category_id = category_id;
    t.radius = radius;
    t.name = name.into();
    t.default_attributes.clear();
    for &(k, v) in attrs {
        t.default_attributes.insert(k, v);
    }
    t
}

fn custom_system(sde: &SdeRegistry, solar_system_id: u32, region_id: u32, security_status: f64, galactic_pos_ly: [f64; 3]) -> SolarSystem {
    let mut s = sde.solar_systems.get(&30_002_505).expect("seed system").clone();
    s.solar_system_id = solar_system_id;
    s.region_id = region_id;
    s.security_status = security_status;
    s.galactic_pos_ly = galactic_pos_ly;
    s
}

fn test_ctx_with_custom<F: FnOnce(&mut SdeRegistry)>(mutate_sde: F) -> ServerContext {
    let mut sde = (*shared_sde()).clone();
    mutate_sde(&mut sde);
    let db = Arc::new(WorldRepository::with_demo_seed());
    let ctx = ServerContext::with_sde_and_repository(Arc::new(sde), db);
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    ctx
}

fn ensure_char(ctx: &ServerContext, char_id: i64, corp_id: i64, sys_id: u32, ship_id: i64, fleet_id: Option<i64>) {
    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("demo seed character");
        ch.character_id = char_id;
        ch.user_id = char_id as u64;
        ch.name = format!("Pilot {char_id}");
        ch.corporation_id = corp_id;
        ch.station_id = None;
        ch.structure_id = None;
        ch.solar_system_id = sys_id;
        ch.active_ship_id = ship_id;
        ch.security_status = 5.0;
        ch.fleet_id = fleet_id;
        ch.clone_grade = 1;
        snap.characters.entry(char_id).or_insert(ch);
        snap.accounts.insert(
            format!("user_{char_id}"),
            eve_db::AccountRecord {
                user_id: char_id as u64,
                username: format!("user_{char_id}"),
                password_token: String::new(),
                role: 0,
                banned_until_unix: None,
                ban_reason: None,
            },
        );
    });
    let _ = ctx
        .db
        .acquire_online_lock(char_id as u64, char_id as u64, Some(char_id), true, ctx.now_unix_secs());
}

fn grant_skill(ctx: &ServerContext, char_id: i64, skill_tid: u32, level: u8) {
    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(char_id).or_default().insert(
            skill_tid,
            TrainedSkillRecord {
                type_id: skill_tid,
                level,
                skill_points: 256_000.0,
            },
        );
    });
}

fn insert_item(
    ctx: &ServerContext,
    item_id: i64,
    type_id: u32,
    owner_id: i64,
    location_id: i64,
    flag: InventoryFlag,
    quantity: i32,
    singleton: bool,
) {
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            item_id,
            InventoryItemRecord {
                item_id,
                type_id,
                owner_id,
                location_id,
                flag,
                quantity,
                singleton,
                ..Default::default()
            },
        );
    });
}

async fn spawn_ship(ctx: &ServerContext, sys_id: u32, ship_id: i64, type_id: u32, owner_id: i64, pos: DVec3, speed: f64, cap: f64) {
    let sys = ctx.systems.get_or_spawn(sys_id);
    let ball = Ball {
        id: ship_id,
        type_id,
        position: pos,
        velocity: DVec3::new(speed, 0.0, 0.0),
        max_velocity: 2_000.0,
        inertia: 1.0,
        mass: 5_000_000.0,
        radius: 600.0,
        speed_fraction: 0.0,
        mode: if speed > 0.0 {
            MovementMode::GotoDirection { direction: DVec3::X }
        } else {
            MovementMode::Stop
        },
    };
    let mut cs = CombatState::default();
    cs.capacitor = cap;
    cs.max_capacitor = cap;
    let meta = SlimItemMeta {
        group_id: 27,
        category_id: 6,
        owner_id,
        char_id: Some(owner_id),
        corp_id: 98_000_001,
        alliance_id: 0,
        security_status: 5.0,
        is_cloaked: false,
        ..Default::default()
    };
    sys.spawn_ball_with_meta(ball, cs, meta)
        .await
        .expect("spawn ship");
}

#[test]
fn beacon_types_cyno_jammers_and_jump_fuel_consumption_math() {
    let ctx = test_ctx_with_custom(|sde| {
        let s1 = custom_system(sde, 30_100_000, 10_000_001, -1.0, [0.0, 0.0, 0.0]);
        let s2 = custom_system(sde, 30_100_001, 10_000_070, -1.0, [0.0, 0.0, 0.0]);
        let t1 = custom_inv_type(sde, 999_301, 1299, 7, 10.0, "Jump Drive Economizer I", &[(1296, -15.0)]);
        sde.solar_systems.insert(30_100_000, s1);
        sde.solar_systems.insert(30_100_001, s2);
        sde.types.insert(999_301, t1);
    });

    assert!(is_covert_beacon_type(59630));
    assert!(!is_covert_beacon_type(57425));
    assert_eq!(effective_beacon_field_type(&ctx, 56488), 59631);
    assert_eq!(effective_beacon_field_type(&ctx, 56099), 57425);

    // Jammer checks: Zarzakh, Pochven, deployed item jammer (33700), vs clean system
    assert!(active_cyno_jammer(&ctx, 30_100_000).is_some());
    assert!(active_cyno_jammer(&ctx, 30_100_001).is_some());
    let clean_lowsec = 30_002_505;
    assert!(active_cyno_jammer(&ctx, clean_lowsec).is_none());
    ensure_char(&ctx, 95_000_001, 98_000_001, clean_lowsec, 1_000_500_000, None);
    insert_item(&ctx, 1_000_500_001, 33700, 95_000_001, clean_lowsec as i64, InventoryFlag::None, 1, true);
    assert!(active_cyno_jammer(&ctx, clean_lowsec).is_some());

    // Jump Fuel Conservation + Jump Freighter skill + Economizer stacking
    let char_id = 95_000_002;
    let jf_ship_id = 1_000_500_002;
    ensure_char(&ctx, char_id, 98_000_001, clean_lowsec, jf_ship_id, None);
    grant_skill(&ctx, char_id, 21610, 5); // -50%
    grant_skill(&ctx, char_id, 29029, 5); // -50% on group 902
    insert_item(&ctx, jf_ship_id, 28850, char_id, clean_lowsec as i64, InventoryFlag::None, 1, true);
    insert_item(&ctx, 1_000_500_003, 999_301, char_id, jf_ship_id, InventoryFlag::LoSlot0, 1, true);
    let jf_type = custom_inv_type(&ctx.sde, 28850, 902, 6, 800.0, "Rhea", &[(868, 1_000.0)]);
    let per_ly = effective_jump_drive_consumption_per_ly(&ctx, char_id, jf_ship_id, &jf_type);
    // 1000 * 0.5 (JFC V) * 0.5 (JF V) * 0.85 (Economizer) = 212.5
    assert!((per_ly - 212.5).abs() < 1e-6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn light_cyno_validation_guards_active_beacon_count_and_destroyed_fallback() {
    let ctx = test_ctx_with_custom(|sde| {
        sde.solar_systems.insert(30_002_505, custom_system(sde, 30_002_505, 10_000_001, -0.5, [0.0, 0.0, 0.0]));
        let t1 = custom_inv_type(sde, 999_310, 27, 6, 500.0, "Test Cyno Battleship", &[]);
        let t2 = custom_inv_type(
            sde,
            21096,
            658,
            7,
            20.0,
            "Cynosural Field Generator I",
            &[(713, 16273.0), (714, 500.0), (73, 600_000.0), (6, 500.0)],
        );
        sde.types.insert(999_310, t1);
        sde.types.insert(21096, t2);
    });

    let char_id = 95_000_010;
    let fleet_mate_id = 95_000_011;
    let fleet_id = 700_020;
    let lowsec_sys = 30_002_505;
    let ship_id = 1_000_500_101;
    let cyno_mod_id = 1_000_500_102;
    let ozone_id = 1_000_500_103;

    ensure_char(&ctx, char_id, 98_000_010, lowsec_sys, ship_id, None);
    ensure_char(&ctx, fleet_mate_id, 98_000_010, lowsec_sys, 1_000_500_109, Some(fleet_id));
    insert_item(&ctx, ship_id, 999_310, char_id, lowsec_sys as i64, InventoryFlag::None, 1, true);
    insert_item(&ctx, cyno_mod_id, 21096, char_id, ship_id, InventoryFlag::HiSlot0, 1, true);
    spawn_ship(&ctx, lowsec_sys, ship_id, 999_310, char_id, DVec3::new(50_000.0, 0.0, 0.0), 600.0, 5_000.0).await;

    let sys = ctx.systems.get_or_spawn(lowsec_sys);
    let cyno_type = ctx.sde.types.get(&21096).unwrap().clone();

    // 1. Zarzakh guard
    assert_eq!(
        light_cyno(&ctx, &sys, char_id, ship_id, 30_100_000, cyno_mod_id, &cyno_type)
            .await
            .unwrap_err()
            .code,
        "CynoDisallowedInZarzakh"
    );

    // 2. Highsec guard (Jita 30_000_142)
    assert_eq!(
        light_cyno(&ctx, &sys, char_id, ship_id, 30_000_142, cyno_mod_id, &cyno_type)
            .await
            .unwrap_err()
            .code,
        "CannotLightCynoInSystem"
    );

    // 3. Must be in fleet
    assert_eq!(
        light_cyno(&ctx, &sys, char_id, ship_id, lowsec_sys, cyno_mod_id, &cyno_type)
            .await
            .unwrap_err()
            .code,
        "MustBeInFleet"
    );

    // Join fleet, fail speed check (>= 500 m/s), slow ship down, fail NotEnoughFuel
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().fleet_id = Some(fleet_id);
        snap.fleets.insert(
            fleet_id,
            FleetRecord {
                fleet_id,
                boss_id: char_id,
                members: vec![char_id, fleet_mate_id],
                ..Default::default()
            },
        );
    });
    assert_eq!(
        light_cyno(&ctx, &sys, char_id, ship_id, lowsec_sys, cyno_mod_id, &cyno_type)
            .await
            .unwrap_err()
            .code,
        "ShipMovingTooFast"
    );

    sys.try_stop_ball(ship_id);
    assert_eq!(
        light_cyno(&ctx, &sys, char_id, ship_id, lowsec_sys, cyno_mod_id, &cyno_type)
            .await
            .unwrap_err()
            .code,
        "NotEnoughFuel"
    );

    // 4. Load Liquid Ozone (16273) and light cyno!
    insert_item(&ctx, ozone_id, 16273, char_id, ship_id, InventoryFlag::Cargo, 1_000, false);
    let cyno_rep = handle_cyno_generator_activation(&ctx, &sys, char_id, ship_id, lowsec_sys, cyno_mod_id, &cyno_type)
        .await
        .expect("matched")
        .expect("cyno lit");
    let beacon_id = cyno_rep.dict_get("beaconID").and_then(|v| v.as_i64()).unwrap();
    assert!(is_ship_cyno_active(&ctx, ship_id));
    assert_eq!(active_cyno_beacon_counts(&ctx).get(&i64::from(lowsec_sys)), Some(&1));

    // Destroy cyno ship -> beacon moves to destroyed_beacons grace cache
    on_cyno_ship_destroyed(&ctx, ship_id);
    assert!(!is_ship_cyno_active(&ctx, ship_id));
    let (_, was_destroyed) = resolve_fleet_beacon_or_destroyed(&ctx, fleet_mate_id, char_id, beacon_id, lowsec_sys, false)
        .await
        .expect("destroyed beacon fallback");
    assert!(was_destroyed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jump_to_fleet_beacon_relocates_capital_ship_with_fuel_cap_and_fatigue() {
    let origin_sys = 30_002_505u32;
    let dest_sys = 30_002_506u32;
    let ctx = test_ctx_with_custom(|sde| {
        sde.solar_systems.insert(origin_sys, custom_system(sde, origin_sys, 10_000_001, -0.5, [0.0, 0.0, 0.0]));
        sde.solar_systems.insert(dest_sys, custom_system(sde, dest_sys, 10_000_001, -0.5, [2.0, 0.0, 0.0]));
        sde.type_lists.insert(
            99_317,
            eve_sde::TypeListInfo {
                type_list_id: 99_317,
                name: "Standard Cyno Beacons".into(),
                included_type_ids: vec![21096, 57425],
                ..Default::default()
            },
        );
        sde.types.insert(
            999_320,
            custom_inv_type(
                sde,
                999_320,
                547,
                6,
                800.0,
                "Test Jump Carrier",
                &[(861, 1.0), (866, 17888.0), (867, 6.0), (868, 1_000.0), (898, 0.25), (3317, 99_317.0)],
            ),
        );
    });

    let jumper_id = 95_000_020;
    let cyno_pilot_id = 95_000_021;
    let fleet_id = 700_030;
    let carrier_id = 1_000_500_201;
    let cyno_ship_id = 1_000_500_202;
    let beacon_id = 1_000_500_203;
    let fuel_id = 1_000_500_204;

    ensure_char(&ctx, jumper_id, 98_000_020, origin_sys, carrier_id, Some(fleet_id));
    ensure_char(&ctx, cyno_pilot_id, 98_000_020, dest_sys, cyno_ship_id, Some(fleet_id));
    grant_skill(&ctx, jumper_id, 21611, 5); // Jump Drive Calibration V
    grant_skill(&ctx, jumper_id, 21610, 4); // Jump Fuel Conservation IV (-40% fuel)
    grant_skill(&ctx, jumper_id, 3456, 4); // Jump Drive Operation IV (-20% cap)

    ctx.db.with_mut_snapshot(|snap| {
        snap.fleets.insert(
            fleet_id,
            FleetRecord {
                fleet_id,
                boss_id: cyno_pilot_id,
                members: vec![cyno_pilot_id, jumper_id],
                ..Default::default()
            },
        );
    });
    insert_item(&ctx, carrier_id, 999_320, jumper_id, origin_sys as i64, InventoryFlag::None, 1, true);
    insert_item(&ctx, fuel_id, 17888, jumper_id, carrier_id, InventoryFlag::Cargo, 5_000, false);
    spawn_ship(&ctx, origin_sys, carrier_id, 999_320, jumper_id, DVec3::ZERO, 0.0, 20_000.0).await;

    // Seed active fleet beacon in dest_sys
    cyno_state(&ctx).state.write().unwrap().beacons.insert(
        cyno_ship_id,
        FleetModuleBeacon {
            beacon_id,
            char_id: cyno_pilot_id,
            ship_id: cyno_ship_id,
            beacon_type_id: 57425,
            solar_system_id: dest_sys,
            position: DVec3::new(1_000_000.0, 0.0, 0.0),
            expires_at_unix: ctx.now_unix_secs() + 600,
        },
    );

    let mut sess = SessionState {
        user_id: Some(jumper_id as u64),
        character_id: Some(jumper_id),
        corporation_id: Some(98_000_020),
        solar_system_id: Some(origin_sys),
        ship_id: Some(carrier_id),
        ..Default::default()
    };

    let outcome = jump_to_fleet_beacon(
        &ctx,
        &mut sess,
        &[
            PyRep::Integer(cyno_pilot_id),
            PyRep::Integer(i64::from(dest_sys)),
            PyRep::Integer(beacon_id),
        ],
        false,
    )
    .await
    .expect("jump to fleet beacon");
    assert_eq!(outcome.fuel_type, 17888);
    assert_eq!(outcome.fuel_qty, 1_200); // 2 LY * 1000 * (1 - 0.40) = 1200
    assert_eq!(sess.solar_system_id, Some(dest_sys));
    assert!(outcome.fatigue_min > 0.0);
    assert!(ctx
        .drain_notifications_for_char(jumper_id)
        .iter()
        .any(|n| n.event == "OnJumpTimersUpdated"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cyno_arrival_near_structure_ejects_at_250_ms_and_keeps_ballpark_protection() {
    let origin_sys = 30_002_505u32;
    let dest_sys = 30_002_506u32;
    let ctx = test_ctx_with_custom(|sde| {
        sde.solar_systems.insert(origin_sys, custom_system(sde, origin_sys, 10_000_001, -0.5, [0.0, 0.0, 0.0]));
        sde.solar_systems.insert(dest_sys, custom_system(sde, dest_sys, 10_000_001, -0.5, [2.0, 0.0, 0.0]));
        sde.type_lists.insert(
            99_317,
            eve_sde::TypeListInfo {
                type_list_id: 99_317,
                name: "Standard Cyno Beacons".into(),
                included_type_ids: vec![21096, 57425],
                ..Default::default()
            },
        );
        sde.types.insert(
            999_320,
            custom_inv_type(
                sde,
                999_320,
                547,
                6,
                800.0,
                "Test Jump Carrier",
                &[
                    (861, 1.0),
                    (866, 17888.0),
                    (867, 6.0),
                    (868, 1_000.0),
                    (898, 0.25),
                    (3317, 99_317.0),
                    (eve_sde::attr_ids::MAX_LOCKED_TARGETS, 7.0),
                    (eve_sde::attr_ids::MAX_TARGET_RANGE, 100_000.0),
                    (eve_sde::attr_ids::SCAN_RESOLUTION, 500.0),
                    (eve_sde::attr_ids::CAPACITOR_CAPACITY, 20_000.0),
                    (eve_sde::attr_ids::HI_SLOTS, 4.0),
                    (eve_sde::attr_ids::MED_SLOTS, 4.0),
                    (eve_sde::attr_ids::CPU_OUTPUT, 10_000.0),
                    (eve_sde::attr_ids::POWER_OUTPUT, 100_000.0),
                ],
            ),
        );
    });

    let jumper_id = 95_000_120_i64;
    let wingman_id = 95_000_122_i64;
    let cyno_pilot_id = 95_000_121_i64;
    let attacker_id = 95_000_123_i64;
    let fleet_id = 700_130_i64;
    let carrier_id = 1_000_501_201_i64;
    let wingman_ship_id = 1_000_501_202_i64;
    let cyno_ship_id = 1_000_501_203_i64;
    let attacker_ship_id = 1_000_501_204_i64;
    let beacon_id = 1_000_501_205_i64;
    let fuel_id = 1_000_501_206_i64;
    let struct_id = 1_000_501_207_i64;
    let struct_pos = DVec3::new(1_000_000.0, 0.0, 0.0);

    ensure_char(&ctx, jumper_id, 98_000_120, origin_sys, carrier_id, Some(fleet_id));
    ensure_char(&ctx, wingman_id, 98_000_120, origin_sys, wingman_ship_id, Some(fleet_id));
    ensure_char(&ctx, cyno_pilot_id, 98_000_120, dest_sys, cyno_ship_id, Some(fleet_id));
    ensure_char(&ctx, attacker_id, 98_000_129, dest_sys, attacker_ship_id, None);
    grant_skill(&ctx, jumper_id, 21611, 5);
    grant_skill(&ctx, jumper_id, 21610, 4);
    grant_skill(&ctx, jumper_id, 3456, 4);

    ctx.db.with_mut_snapshot(|snap| {
        snap.fleets.insert(
            fleet_id,
            FleetRecord {
                fleet_id,
                boss_id: cyno_pilot_id,
                members: vec![cyno_pilot_id, jumper_id, wingman_id],
                ..Default::default()
            },
        );
        snap.structures.insert(
            struct_id,
            eve_db::UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35_832,
                owner_corp_id: 98_000_120,
                solar_system_id: dest_sys,
                name: "Arrival Structure".into(),
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 500,
                position: struct_pos.to_array(),
                ..Default::default()
            },
        );
    });
    insert_item(&ctx, carrier_id, 999_320, jumper_id, i64::from(origin_sys), InventoryFlag::None, 1, true);
    insert_item(&ctx, wingman_ship_id, 999_320, wingman_id, i64::from(origin_sys), InventoryFlag::None, 1, true);
    insert_item(&ctx, attacker_ship_id, 999_320, attacker_id, i64::from(dest_sys), InventoryFlag::None, 1, true);
    insert_item(&ctx, fuel_id, 17888, jumper_id, carrier_id, InventoryFlag::Cargo, 5_000, false);
    spawn_ship(&ctx, origin_sys, carrier_id, 999_320, jumper_id, DVec3::ZERO, 0.0, 20_000.0).await;
    spawn_ship(&ctx, origin_sys, wingman_ship_id, 999_320, wingman_id, DVec3::new(2_000.0, 0.0, 0.0), 0.0, 20_000.0).await;
    spawn_ship(&ctx, dest_sys, attacker_ship_id, 999_320, attacker_id, struct_pos + DVec3::new(30_000.0, 0.0, 0.0), 0.0, 20_000.0).await;

    let dest_handle = ctx.systems.get_or_spawn(dest_sys);
    let _ = dest_handle
        .spawn_ball_with_meta(
            Ball {
                id: struct_id,
                type_id: 35_832,
                position: struct_pos,
                velocity: DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 1.0,
                mass: 1e12,
                radius: 5_000.0,
                speed_fraction: 0.0,
                mode: MovementMode::Rigid,
            },
            CombatState::default(),
            SlimItemMeta {
                group_id: 1657,
                category_id: 65,
                owner_id: 98_000_120,
                corp_id: 98_000_120,
                ..Default::default()
            },
        )
        .await;

    cyno_state(&ctx).state.write().unwrap().beacons.insert(
        cyno_ship_id,
        FleetModuleBeacon {
            beacon_id,
            char_id: cyno_pilot_id,
            ship_id: cyno_ship_id,
            beacon_type_id: 57425,
            solar_system_id: dest_sys,
            position: struct_pos,
            expires_at_unix: ctx.now_unix_secs() + 600,
        },
    );

    let mut jumper_sess = SessionState {
        user_id: Some(jumper_id as u64),
        character_id: Some(jumper_id),
        corporation_id: Some(98_000_120),
        solar_system_id: Some(origin_sys),
        ship_id: Some(carrier_id),
        ..Default::default()
    };
    let mut wingman_sess = SessionState {
        user_id: Some(wingman_id as u64),
        character_id: Some(wingman_id),
        corporation_id: Some(98_000_120),
        solar_system_id: Some(origin_sys),
        ship_id: Some(wingman_ship_id),
        ..Default::default()
    };
    let mut attacker_sess = SessionState {
        user_id: Some(attacker_id as u64),
        character_id: Some(attacker_id),
        corporation_id: Some(98_000_129),
        solar_system_id: Some(dest_sys),
        ship_id: Some(attacker_ship_id),
        ..Default::default()
    };

    jump_to_fleet_beacon(
        &ctx,
        &mut jumper_sess,
        &[PyRep::Integer(cyno_pilot_id), PyRep::Integer(i64::from(dest_sys)), PyRep::Integer(beacon_id)],
        false,
    )
    .await
    .expect("cyno jump near structure succeeds");

    relocate_caller(&ctx, &mut wingman_sess, wingman_id, wingman_ship_id, origin_sys, dest_sys, struct_pos, 2.0, 0.25)
        .await
        .expect("cyno bridge near structure succeeds");

    for arrived_id in [carrier_id, wingman_ship_id] {
        let (_, b) = dest_handle.get_ball_snapshot(arrived_id).await.unwrap().unwrap();
        let radial_dir = (b.position - struct_pos).normalize();
        assert!(
            (b.velocity.length() - 250.0).abs() < 1e-3
                && b.velocity.dot(radial_dir) >= 200.0,
            "arrived ship {arrived_id} must be ejected outward at 250 m/s (got {:?})",
            b.velocity
        );
        assert_eq!(b.speed_fraction, 0.0);
        assert!(matches!(b.mode, MovementMode::Stop));
        assert!(b.position.distance(struct_pos) >= 5_000.0 + b.radius + 100.0 - 1e-6);

        let cs = dest_handle.get_combat_state(arrived_id).await.unwrap().unwrap();
        assert!(cs.is_cloaked && cs.is_protected(), "arrived ship {arrived_id} must start cloaked + protected");
        assert!(
            dest_handle.view().slim_meta(arrived_id).is_some_and(|m| m.is_cloaked),
            "arrived ship {arrived_id} slim meta must mark is_cloaked"
        );
        assert_eq!(cs.gate_cloak_remaining_ticks, 60);
        assert_eq!(cs.undock_invulnerable_remaining_ticks, 60);
    }

    // Ballpark cloak/invuln timers protect arrived ships from AddTarget.
    let kw = std::collections::HashMap::new();
    for target_id in [carrier_id, wingman_ship_id] {
        let lock_err = crate::services::inventory_fitting::fitting_dogma_im::handle_dogma_im(
            &ctx,
            &mut attacker_sess,
            None,
            "dogmaIM",
            "AddTarget",
            &[PyRep::Integer(target_id)],
            &kw,
        )
        .await
        .unwrap()
        .expect_err("protected cyno arrival must reject AddTarget");
        assert!(matches!(lock_err.code.as_str(), "TargetInvulnerable" | "TargetingFailed"));
        assert!(dest_handle.get_target_locks(attacker_ship_id).await.unwrap().is_empty());
    }

    // Advance 59 physics ticks: 250 m/s arrival ejection coast must keep both gate cloak and invuln intact!
    for _ in 0..59 {
        dest_handle.step_manual(1.0).await.unwrap();
    }
    for arrived_id in [carrier_id, wingman_ship_id] {
        let (_, b) = dest_handle.get_ball_snapshot(arrived_id).await.unwrap().unwrap();
        assert!(b.position.distance(struct_pos) >= 5_000.0 + b.radius + 100.0 - 1e-6);
        let cs = dest_handle.get_combat_state(arrived_id).await.unwrap().unwrap();
        assert!(cs.is_cloaked && cs.is_protected(), "must remain protected at tick 59");
        assert_eq!(cs.gate_cloak_remaining_ticks, 1);
        assert_eq!(cs.undock_invulnerable_remaining_ticks, 1);
    }
    assert!(
        crate::services::inventory_fitting::fitting_dogma_im::handle_dogma_im(
            &ctx,
            &mut attacker_sess,
            None,
            "dogmaIM",
            "AddTarget",
            &[PyRep::Integer(wingman_ship_id)],
            &kw,
        )
        .await
        .unwrap()
        .is_err(),
        "still untargetable at tick 59"
    );

    // Tick 60 expires gate cloak and undock invulnerability.
    dest_handle.step_manual(1.0).await.unwrap();
    for arrived_id in [carrier_id, wingman_ship_id] {
        let cs = dest_handle.get_combat_state(arrived_id).await.unwrap().unwrap();
        assert!(!cs.is_cloaked && !cs.is_protected(), "protection must expire at tick 60");
        assert_eq!(cs.gate_cloak_remaining_ticks, 0);
        assert_eq!(cs.undock_invulnerable_remaining_ticks, 0);
    }
    crate::services::inventory_fitting::fitting_dogma_im::handle_dogma_im(
        &ctx,
        &mut attacker_sess,
        None,
        "dogmaIM",
        "AddTarget",
        &[PyRep::Integer(wingman_ship_id)],
        &kw,
    )
    .await
    .unwrap()
    .expect("targetable after tick 60 expiry");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_action_breaks_cyno_protection_once_while_other_pilot_keeps_protection() {
    let origin_sys = 30_002_505u32;
    let dest_sys = 30_002_506u32;
    let hull_tid = 999_321_u32;
    let tsb_tid = 999_322_u32;
    let ctx = test_ctx_with_custom(|sde| {
        sde.solar_systems.insert(origin_sys, custom_system(sde, origin_sys, 10_000_001, -0.5, [0.0, 0.0, 0.0]));
        sde.solar_systems.insert(dest_sys, custom_system(sde, dest_sys, 10_000_001, -0.5, [2.0, 0.0, 0.0]));
        sde.types.insert(
            hull_tid,
            custom_inv_type(
                sde,
                hull_tid,
                27,
                6,
                100.0,
                "Test Cyno Action Ship",
                &[
                    (eve_sde::attr_ids::HI_SLOTS, 8.0),
                    (eve_sde::attr_ids::MED_SLOTS, 8.0),
                    (eve_sde::attr_ids::CPU_OUTPUT, 10_000.0),
                    (eve_sde::attr_ids::POWER_OUTPUT, 100_000.0),
                    (eve_sde::attr_ids::CAPACITOR_CAPACITY, 20_000.0),
                    (482, 100_000.0),
                    (eve_sde::attr_ids::MAX_LOCKED_TARGETS, 7.0),
                    (eve_sde::attr_ids::MAX_TARGET_RANGE, 100_000.0),
                    (eve_sde::attr_ids::SCAN_RESOLUTION, 500.0),
                    (153, 1.0e-7),
                    (600, 3.0),
                    (1281, 3.0),
                ],
            ),
        );
        let mut tsb_t = custom_inv_type(
            sde,
            tsb_tid,
            1154,
            7,
            5.0,
            "Test Target Spectrum Breaker",
            &[(6, 10.0), (73, 10_000.0)],
        );
        tsb_t.effect_ids = vec![13, 16];
        sde.types.insert(tsb_tid, tsb_t);
    });

    let dest_handle = ctx.systems.get_or_spawn(dest_sys);
    let arrival_pos = DVec3::new(1_000_000.0, 0.0, 0.0);
    let npc_target_id = 1_000_599_001_i64;
    let warp_rigid_id = 1_000_599_002_i64;
    spawn_ship(&ctx, dest_sys, npc_target_id, hull_tid, 95_999_001, arrival_pos + DVec3::new(5_000.0, 0.0, 0.0), 0.0, 5_000.0).await;
    let _ = dest_handle
        .spawn_ball_with_meta(
            Ball {
                id: warp_rigid_id,
                type_id: 16,
                position: DVec3::new(500_000_000.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 1.0,
                mass: 1e12,
                radius: 100.0,
                speed_fraction: 0.0,
                mode: MovementMode::Rigid,
            },
            CombatState::default(),
            SlimItemMeta::default(),
        )
        .await;

    let kw = std::collections::HashMap::new();
    for (idx, action) in ["module_activation", "lock", "movement_command", "speed_change", "warp"]
        .into_iter()
        .enumerate()
    {
        let i = idx as i64;
        let pilot_a = 95_200_000 + i * 10;
        let pilot_b = pilot_a + 1;
        let ship_a = 1_095_200_000 + i * 10;
        let ship_b = ship_a + 1;
        let mod_a = 1_095_300_000 + i * 10;
        let pos_offset = DVec3::new(0.0, (idx as f64) * 5_000.0, 0.0);

        ensure_char(&ctx, pilot_a, 98_200_001, origin_sys, ship_a, None);
        ensure_char(&ctx, pilot_b, 98_200_002, origin_sys, ship_b, None);
        insert_item(&ctx, ship_a, hull_tid, pilot_a, i64::from(origin_sys), InventoryFlag::None, 1, true);
        insert_item(&ctx, ship_b, hull_tid, pilot_b, i64::from(origin_sys), InventoryFlag::None, 1, true);
        insert_item(&ctx, mod_a, tsb_tid, pilot_a, ship_a, InventoryFlag::MedSlot0, 1, true);
        ctx.db.with_mut_snapshot(|snap| {
            snap.module_online_states.insert(mod_a, true);
        });
        ctx.invalidate_ship_fitting(ship_a);
        spawn_ship(&ctx, origin_sys, ship_a, hull_tid, pilot_a, DVec3::ZERO, 0.0, 20_000.0).await;
        spawn_ship(&ctx, origin_sys, ship_b, hull_tid, pilot_b, DVec3::new(1_000.0, 0.0, 0.0), 0.0, 20_000.0).await;

        let mut sess_a = SessionState {
            session_id: (9_000 + idx) as u64,
            user_id: Some(pilot_a as u64),
            character_id: Some(pilot_a),
            corporation_id: Some(98_200_001),
            solar_system_id: Some(origin_sys),
            ship_id: Some(ship_a),
            ..Default::default()
        };
        let mut sess_b = SessionState {
            session_id: (9_100 + idx) as u64,
            user_id: Some(pilot_b as u64),
            character_id: Some(pilot_b),
            corporation_id: Some(98_200_002),
            solar_system_id: Some(origin_sys),
            ship_id: Some(ship_b),
            ..Default::default()
        };

        relocate_caller(&ctx, &mut sess_a, pilot_a, ship_a, origin_sys, dest_sys, arrival_pos + pos_offset, 2.0, 0.25)
            .await
            .expect("pilot_a arrival");
        relocate_caller(&ctx, &mut sess_b, pilot_b, ship_b, origin_sys, dest_sys, arrival_pos + pos_offset + DVec3::new(1_500.0, 0.0, 0.0), 2.0, 0.25)
            .await
            .expect("pilot_b arrival");
        let _ = ctx.drain_notifications_for_char(pilot_a);
        let _ = ctx.drain_notifications_for_char(pilot_b);

        let bound_a = crate::router::BoundObjectEntry {
            bound_id: 1,
            session_id: sess_a.session_id,
            user_id: pilot_a as u64,
            character_id: pilot_a,
            service: "beyonce".to_string(),
            object_id: i64::from(dest_sys),
            oid_str: format!("N=1:{dest_sys}"),
            ref_id: 1,
            is_simulated_stub: false,
        };

        match action {
            "module_activation" => {
                crate::services::inventory_fitting::fitting_module_cycles::handle_module_cycles(
                    &ctx,
                    &mut sess_a,
                    None,
                    "dogmaIM",
                    "Activate",
                    &[PyRep::Integer(mod_a)],
                    &kw,
                )
                .await
                .unwrap()
                .expect("module activation breaks protection");
            }
            "lock" => {
                crate::services::inventory_fitting::fitting_dogma_im::handle_dogma_im(
                    &ctx,
                    &mut sess_a,
                    None,
                    "dogmaIM",
                    "AddTarget",
                    &[PyRep::Integer(npc_target_id)],
                    &kw,
                )
                .await
                .unwrap()
                .expect("lock breaks protection");
            }
            "movement_command" => {
                crate::services::space_destiny::handle(
                    &ctx,
                    &mut sess_a,
                    Some(&bound_a),
                    "beyonce",
                    "CmdGotoPoint",
                    &[PyRep::Real(1_010_000.0), PyRep::Real(0.0), PyRep::Real(0.0)],
                    &kw,
                )
                .await
                .unwrap()
                .expect("movement command breaks protection");
            }
            "speed_change" => {
                crate::services::space_destiny::handle(
                    &ctx,
                    &mut sess_a,
                    Some(&bound_a),
                    "beyonce",
                    "CmdSetSpeedFraction",
                    &[PyRep::Real(0.5)],
                    &kw,
                )
                .await
                .unwrap()
                .expect("speed change breaks protection");
            }
            "warp" => {
                crate::services::space_warp_jump::handle(
                    &ctx,
                    &mut sess_a,
                    Some(&bound_a),
                    "beyonce",
                    "CmdWarpToStuff",
                    &[PyRep::String("item".into()), PyRep::Integer(warp_rigid_id), PyRep::Real(0.0)],
                    &kw,
                )
                .await
                .unwrap()
                .expect("warp breaks protection");
            }
            _ => unreachable!(),
        }

        let cs_a = dest_handle.get_combat_state(ship_a).await.unwrap().unwrap();
        assert!(!cs_a.is_protected() && !cs_a.is_cloaked, "{action}: ship_a must lose all protection");
        let notes_a = ctx.drain_notifications_for_char(pilot_a);
        let invuln_a: Vec<_> = notes_a.iter().filter(|n| n.event == "OnInvulnCancelled").collect();
        assert_eq!(invuln_a.len(), 1, "{action}: must emit OnInvulnCancelled once, got {invuln_a:?}");
        assert_eq!(invuln_a[0].args, vec![PyRep::Integer(ship_a)], "{action}: must emit OnInvulnCancelled(shipID)");

        let cs_b = dest_handle.get_combat_state(ship_b).await.unwrap().unwrap();
        assert!(cs_b.is_cloaked && cs_b.is_protected(), "{action}: pilot_b must keep protection");
        assert!(
            !ctx.drain_notifications_for_char(pilot_b).iter().any(|n| n.event == "OnInvulnCancelled"),
            "{action}: pilot_b must not receive OnInvulnCancelled"
        );
        let _ = dest_handle.remove_ball(ship_a).await;
        let _ = dest_handle.remove_ball(ship_b).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relocate_ship_wakes_cold_dest_with_jump_reason_and_rolls_back_on_wake_failure() {
    struct FailCynoDestWakeProvider {
        target_sys: u32,
    }
    impl crate::system_actor::SystemContentProvider for FailCynoDestWakeProvider {
        fn name(&self) -> &'static str {
            "test_cyno_fail_dest_wake"
        }

        fn seed(
            &self,
            seed_ctx: &mut crate::system_actor::SystemContentSeedContext<'_>,
        ) -> Result<(), String> {
            if seed_ctx.solar_system_id == self.target_sys {
                return Err(format!("injected cyno wake failure for {}", self.target_sys));
            }
            Ok(())
        }
    }

    let origin_sys = 30_002_505_u32;
    let dest_sys = 30_002_506_u32;
    let char_id = 95_421_001_i64;
    let ship_id = 1_000_542_001_i64;
    let ctx = test_ctx_with_custom(|sde| {
        sde.solar_systems.insert(
            origin_sys,
            custom_system(sde, origin_sys, 10_000_001, -0.5, [0.0, 0.0, 0.0]),
        );
        sde.solar_systems.insert(
            dest_sys,
            custom_system(sde, dest_sys, 10_000_001, -0.5, [2.0, 0.0, 0.0]),
        );
    });
    ensure_char(&ctx, char_id, 98_000_020, origin_sys, ship_id, None);
    insert_item(
        &ctx,
        ship_id,
        587,
        char_id,
        i64::from(origin_sys),
        InventoryFlag::None,
        1,
        true,
    );
    spawn_ship(&ctx, origin_sys, ship_id, 587, char_id, DVec3::ZERO, 0.0, 1_000.0).await;
    assert!(ctx.systems.get_handle(dest_sys).is_none());

    let (cd_min, fat_min) = relocate_ship(
        &ctx,
        char_id,
        ship_id,
        origin_sys,
        dest_sys,
        DVec3::new(10_000.0, 0.0, 0.0),
        2.0,
        0.5,
    )
    .await
    .expect("relocate_ship wakes cold dest");
    assert!(cd_min > 0.0 && fat_min > 0.0);
    assert_eq!(
        ctx.systems.last_wake_reason(dest_sys),
        Some(crate::system_actor::SystemWakeReason::SessionArrival(
            crate::system_actor::SessionArrivalWakeReason::Jump,
        ))
    );

    // Wake failure leaves origin ball & DB intact and destination Cold.
    let ctx_fail = test_ctx_with_custom(|sde| {
        sde.solar_systems.insert(
            origin_sys,
            custom_system(sde, origin_sys, 10_000_001, -0.5, [0.0, 0.0, 0.0]),
        );
        sde.solar_systems.insert(
            dest_sys,
            custom_system(sde, dest_sys, 10_000_001, -0.5, [2.0, 0.0, 0.0]),
        );
    });
    ctx_fail
        .systems
        .register_content_provider(Arc::new(FailCynoDestWakeProvider { target_sys: dest_sys }))
        .expect("register fail provider");
    ensure_char(&ctx_fail, char_id, 98_000_020, origin_sys, ship_id, None);
    insert_item(
        &ctx_fail,
        ship_id,
        587,
        char_id,
        i64::from(origin_sys),
        InventoryFlag::None,
        1,
        true,
    );
    spawn_ship(&ctx_fail, origin_sys, ship_id, 587, char_id, DVec3::ZERO, 0.0, 1_000.0).await;

    let err = relocate_ship(
        &ctx_fail,
        char_id,
        ship_id,
        origin_sys,
        dest_sys,
        DVec3::new(10_000.0, 0.0, 0.0),
        2.0,
        0.5,
    )
    .await
    .expect_err("wake failure must fail relocate_ship with SystemTransitionFailed");
    assert_eq!(err.code, "SystemTransitionFailed");
    assert!(ctx_fail.systems.get_handle(dest_sys).is_none());
    assert!(ctx_fail
        .systems
        .get_handle(origin_sys)
        .unwrap()
        .get_ball_snapshot(ship_id)
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        ctx_fail.db.with_snapshot(|s| s.characters[&char_id].solar_system_id),
        origin_sys
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rpc_cyno_conduit_and_portal_jumps_atomic_on_wake_failure() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct ToggleDestWakeProvider {
        target_sys: u32,
        should_fail: Arc<AtomicBool>,
    }
    impl crate::system_actor::SystemContentProvider for ToggleDestWakeProvider {
        fn name(&self) -> &'static str {
            "test_rpc_cyno_conduit_fail_wake"
        }

        fn seed(
            &self,
            seed_ctx: &mut crate::system_actor::SystemContentSeedContext<'_>,
        ) -> Result<(), String> {
            if seed_ctx.solar_system_id == self.target_sys && self.should_fail.load(Ordering::Acquire) {
                return Err(format!("injected destination wake failure for {}", self.target_sys));
            }
            Ok(())
        }
    }

    let origin_sys = 30_002_505_u32;
    let dest_sys = 30_002_506_u32;
    let anchor_id = 95_542_001_i64;
    let pass_id = 95_542_002_i64;
    let cyno_pilot_id = 95_542_003_i64;
    let fleet_id = 700_542_i64;

    let anchor_ship = 1_000_542_101_i64;
    let pass_ship = 1_000_542_102_i64;
    let cyno_ship = 1_000_542_103_i64;
    let anchor_fuel = 1_000_542_110_i64;
    let portal_mod_id = 1_000_542_111_i64;
    let portal_mod_type = 999_321_u32;
    let beacon_id = 1_000_542_120_i64;
    let ship_tid = 999_320_u32;

    let ctx = test_ctx_with_custom(|sde| {
        sde.solar_systems.insert(
            origin_sys,
            custom_system(sde, origin_sys, 10_000_001, -0.5, [0.0, 0.0, 0.0]),
        );
        sde.solar_systems.insert(
            dest_sys,
            custom_system(sde, dest_sys, 10_000_001, -0.5, [2.0, 0.0, 0.0]),
        );
        sde.type_lists.insert(
            99_317,
            eve_sde::TypeListInfo {
                type_list_id: 99_317,
                name: "Standard Cyno Beacons".into(),
                included_type_ids: vec![21096, 57425],
                ..Default::default()
            },
        );
        sde.types.insert(
            ship_tid,
            custom_inv_type(
                sde,
                ship_tid,
                547,
                6,
                800.0,
                "Test Conduit Carrier",
                &[
                    (861, 1.0),
                    (866, 17888.0),
                    (867, 6.0),
                    (868, 1_000.0),
                    (898, 0.25),
                    (3131, 500.0),
                    (3317, 99_317.0),
                    (eve_sde::attr_ids::SHIELD_CAPACITY, 5_000.0),
                    (eve_sde::attr_ids::ARMOR_HP, 4_000.0),
                    (eve_sde::attr_ids::HP_STRUCT, 3_000.0),
                    (eve_sde::attr_ids::CAPACITOR_CAPACITY, 20_000.0),
                ],
            ),
        );
        sde.types.insert(
            portal_mod_type,
            custom_inv_type(
                sde,
                portal_mod_type,
                707,
                7,
                10.0,
                "Test Jump Portal Generator",
                &[(1001, 0.000_001), (3318, 0.0)],
            ),
        );
        if let Some(rifter) = sde.types.get_mut(&587) {
            rifter.default_attributes.insert(1252, 1.0);
        }
        if let Some(portal_t) = sde.types.get_mut(&portal_mod_type) {
            portal_t.default_attributes.insert(3318, 1252.0);
        }
    });

    let should_fail = Arc::new(AtomicBool::new(true));
    ctx.systems
        .register_content_provider(Arc::new(ToggleDestWakeProvider {
            target_sys: dest_sys,
            should_fail: Arc::clone(&should_fail),
        }))
        .expect("register toggle fail provider");

    ensure_char(&ctx, anchor_id, 98_000_542, origin_sys, anchor_ship, Some(fleet_id));
    ensure_char(&ctx, pass_id, 98_000_542, origin_sys, pass_ship, Some(fleet_id));
    ensure_char(&ctx, cyno_pilot_id, 98_000_542, dest_sys, cyno_ship, Some(fleet_id));
    grant_skill(&ctx, anchor_id, 21611, 5);
    grant_skill(&ctx, anchor_id, 21610, 4);
    grant_skill(&ctx, anchor_id, 3456, 4);
    grant_skill(&ctx, anchor_id, 83094, 5);

    ctx.db.with_mut_snapshot(|snap| {
        let mut fleet = FleetRecord {
            fleet_id,
            boss_id: anchor_id,
            members: vec![anchor_id, pass_id, cyno_pilot_id],
            ..Default::default()
        };
        fleet.member_details.insert(
            pass_id,
            eve_db::FleetMemberRecord {
                character_id: pass_id,
                role: eve_db::FleetRole::SquadMember,
                wing_id: None,
                squad_id: None,
                takes_fleet_warp: false,
                accepts_regroup: true,
                accepts_conduit_jumps: true,
                job: 0,
                role_name: String::new(),
                join_time_unix: 0,
            },
        );
        snap.fleets.insert(fleet_id, fleet);
    });

    insert_item(&ctx, anchor_ship, ship_tid, anchor_id, i64::from(origin_sys), InventoryFlag::None, 1, true);
    insert_item(&ctx, pass_ship, 587, pass_id, i64::from(origin_sys), InventoryFlag::None, 1, true);
    insert_item(&ctx, anchor_fuel, 17888, anchor_id, anchor_ship, InventoryFlag::Cargo, 10_000, false);

    spawn_ship(&ctx, origin_sys, anchor_ship, ship_tid, anchor_id, DVec3::ZERO, 0.0, 20_000.0).await;
    spawn_ship(&ctx, origin_sys, pass_ship, 587, pass_id, DVec3::new(1_000.0, 0.0, 0.0), 0.0, 1_000.0).await;

    let beacon = FleetModuleBeacon {
        beacon_id,
        char_id: cyno_pilot_id,
        ship_id: cyno_ship,
        beacon_type_id: 57425,
        solar_system_id: dest_sys,
        position: DVec3::new(10_000.0, 0.0, 0.0),
        expires_at_unix: ctx.now_unix_secs() + 600,
    };
    cyno_state(&ctx)
        .state
        .write()
        .unwrap()
        .beacons
        .insert(cyno_ship, beacon.clone());

    let mut anchor_sess = SessionState {
        user_id: Some(anchor_id as u64),
        character_id: Some(anchor_id),
        corporation_id: Some(98_000_542),
        solar_system_id: Some(origin_sys),
        ship_id: Some(anchor_ship),
        ..Default::default()
    };
    let mut pass_sess = SessionState {
        user_id: Some(pass_id as u64),
        character_id: Some(pass_id),
        corporation_id: Some(98_000_542),
        solar_system_id: Some(origin_sys),
        ship_id: Some(pass_ship),
        ..Default::default()
    };
    let _ = ctx.drain_notifications_for_char(anchor_id);
    let _ = ctx.drain_notifications_for_char(pass_id);
    let origin_h = ctx.systems.get_handle(origin_sys).expect("origin live");

    // 1. CmdJumpToFleetModuleBeacon wake failure preserves isotopes, capacitor, ship ball, and Cold dest.
    let err_single = handle_cyno_portal(
        &ctx,
        &mut anchor_sess,
        "beyonce",
        "CmdJumpToFleetModuleBeacon",
        &[PyRep::Integer(cyno_pilot_id), PyRep::Integer(i64::from(dest_sys)), PyRep::Integer(beacon_id)],
    )
    .await
    .expect("handled")
    .expect_err("CmdJumpToFleetModuleBeacon must fail closed when destination wake fails");
    assert_eq!(err_single.code, "SystemTransitionFailed");
    assert!(ctx.systems.get_handle(dest_sys).is_none());
    assert_eq!(ctx.db.with_snapshot(|s| s.items[&anchor_fuel].quantity), 10_000);
    let cap_after_single = origin_h.get_combat_state(anchor_ship).await.unwrap().unwrap().capacitor;
    assert!((cap_after_single - 20_000.0).abs() < 1e-6);
    assert_eq!(anchor_sess.solar_system_id, Some(origin_sys));
    assert!(origin_h.get_ball_snapshot(anchor_ship).await.unwrap().is_some());

    // 2. CmdGroupJumpToFleetModuleBeacon wake failure skips passenger jumps, preserves fuel/cap, and emits no GroupJump notifications.
    let err_group = handle_cyno_portal(
        &ctx,
        &mut anchor_sess,
        "beyonce",
        "CmdGroupJumpToFleetModuleBeacon",
        &[PyRep::Integer(cyno_pilot_id), PyRep::Integer(i64::from(dest_sys)), PyRep::Integer(beacon_id)],
    )
    .await
    .expect("handled")
    .expect_err("CmdGroupJumpToFleetModuleBeacon must fail closed when destination wake fails");
    assert_eq!(err_group.code, "SystemTransitionFailed");
    assert!(ctx.systems.get_handle(dest_sys).is_none());
    assert_eq!(ctx.db.with_snapshot(|s| s.items[&anchor_fuel].quantity), 10_000);
    let cap_after_group = origin_h.get_combat_state(anchor_ship).await.unwrap().unwrap().capacitor;
    assert!((cap_after_group - 20_000.0).abs() < 1e-6);
    assert_eq!(ctx.db.with_snapshot(|s| s.characters[&pass_id].solar_system_id), origin_sys);
    assert!(origin_h.get_ball_snapshot(pass_ship).await.unwrap().is_some());
    assert!(
        ctx.drain_notifications_for_char(anchor_id)
            .iter()
            .all(|n| n.event != "OnGroupJumpAnchorActivated")
    );
    assert!(
        ctx.drain_notifications_for_char(pass_id)
            .iter()
            .all(|n| n.event != "OnGroupJumpedPassenger")
    );

    // 3. CmdJumpThroughFleet wake failure preserves bridger fuel, passenger origin state, and Cold dest.
    cyno_state(&ctx).state.write().unwrap().bridges.insert(
        anchor_ship,
        ActiveJumpBridge {
            bridger_char_id: anchor_id,
            bridger_ship_id: anchor_ship,
            portal_module_id: portal_mod_id,
            portal_module_type_id: portal_mod_type,
            origin_system_id: origin_sys,
            beacon: beacon.clone(),
            distance_ly: 2.0,
            expires_at_unix: ctx.now_unix_secs() + 600,
            portal_ball_id: anchor_ship,
        },
    );
    let err_portal = handle_cyno_portal(
        &ctx,
        &mut pass_sess,
        "beyonce",
        "CmdJumpThroughFleet",
        &[PyRep::Integer(anchor_id), PyRep::Integer(anchor_ship)],
    )
    .await
    .expect("handled")
    .expect_err("CmdJumpThroughFleet must fail closed when destination wake fails");
    assert_eq!(err_portal.code, "SystemTransitionFailed");
    assert!(ctx.systems.get_handle(dest_sys).is_none());
    assert_eq!(ctx.db.with_snapshot(|s| s.items[&anchor_fuel].quantity), 10_000);
    assert_eq!(pass_sess.solar_system_id, Some(origin_sys));
    assert!(origin_h.get_ball_snapshot(pass_ship).await.unwrap().is_some());

    // 4. Clearing wake failure allows RPC jump to wake dest_sys cleanly.
    should_fail.store(false, Ordering::Release);
    handle_cyno_portal(
        &ctx,
        &mut pass_sess,
        "beyonce",
        "CmdJumpThroughFleet",
        &[PyRep::Integer(anchor_id), PyRep::Integer(anchor_ship)],
    )
    .await
    .expect("handled")
    .expect("CmdJumpThroughFleet succeeds once dest wake succeeds");
    assert_eq!(pass_sess.solar_system_id, Some(dest_sys));
    assert_eq!(
        ctx.systems.last_wake_reason(dest_sys),
        Some(crate::system_actor::SystemWakeReason::SessionArrival(
            crate::system_actor::SessionArrivalWakeReason::Jump,
        ))
    );

    // 5. CmdJumpToFleetModuleBeacon wakes Cold dest_sys and preserves non-capacitor CombatState (shield/armor/hull damage).
    cyno_state(&ctx).state.write().unwrap().bridges.remove(&anchor_ship);
    assert!(ctx.systems.stop_system(dest_sys).await);
    assert!(ctx.systems.get_handle(dest_sys).is_none());
    let mut damaged_cs = ctx.build_ship_combat_state(anchor_id, anchor_ship, ship_tid);
    assert!(damaged_cs.max_shield_hp > 0.0 && damaged_cs.max_armor_hp > 0.0 && damaged_cs.max_structure_hp > 0.0);
    let expected_shield_frac = 0.25_f64;
    let expected_armor = damaged_cs.max_armor_hp * 0.50;
    let expected_struct = damaged_cs.max_structure_hp * 0.75;
    damaged_cs.shield_hp = damaged_cs.max_shield_hp * expected_shield_frac;
    damaged_cs.armor_hp = expected_armor;
    damaged_cs.structure_hp = expected_struct;
    damaged_cs.capacitor = 20_000.0;
    damaged_cs.max_capacitor = 20_000.0;
    origin_h
        .set_combat_state(anchor_ship, damaged_cs)
        .await
        .expect("set damaged combat state");

    handle_cyno_portal(
        &ctx,
        &mut anchor_sess,
        "beyonce",
        "CmdJumpToFleetModuleBeacon",
        &[
            PyRep::Integer(cyno_pilot_id),
            PyRep::Integer(i64::from(dest_sys)),
            PyRep::Integer(beacon_id),
        ],
    )
    .await
    .expect("handled")
    .expect("CmdJumpToFleetModuleBeacon wakes dest_sys cleanly");
    assert_eq!(anchor_sess.solar_system_id, Some(dest_sys));
    assert_eq!(
        ctx.systems.last_wake_reason(dest_sys),
        Some(crate::system_actor::SystemWakeReason::SessionArrival(
            crate::system_actor::SessionArrivalWakeReason::Jump,
        ))
    );
    let dest_h = ctx.systems.get_handle(dest_sys).expect("dest live after jump");
    let after_cs = dest_h
        .get_combat_state(anchor_ship)
        .await
        .unwrap()
        .expect("anchor ship combat state in dest");
    assert!((after_cs.shield_hp / after_cs.max_shield_hp - expected_shield_frac).abs() < 0.01);
    assert!((after_cs.armor_hp - expected_armor).abs() < 1e-6);
    assert!((after_cs.structure_hp - expected_struct).abs() < 1e-6);
    assert!(after_cs.capacitor < 20_000.0);

    // 6. Low-capacitor and missing-fuel rejections leave Cold dest_sys Cold across beacon, conduit, and bridge paths (T4A-R3-01).
    let _ = dest_h.remove_ball(anchor_ship).await;
    let _ = dest_h.remove_ball(pass_ship).await;
    assert!(ctx.systems.stop_system(dest_sys).await);
    assert!(ctx.systems.get_handle(dest_sys).is_none());
    ctx.db.with_mut_snapshot(|snap| {
        for (cid, sid) in [(anchor_id, anchor_ship), (pass_id, pass_ship)] {
            if let Some(ch) = snap.characters.get_mut(&cid) {
                ch.solar_system_id = origin_sys;
                ch.jump_cooldown_until_unix = 0;
                ch.jump_fatigue_until_unix = 0;
            }
            if let Some(it) = snap.items.get_mut(&sid) {
                it.location_id = i64::from(origin_sys);
            }
            snap.sp6_lifecycle.session_change_timers.remove(&cid);
        }
        if let Some(fuel_it) = snap.items.get_mut(&anchor_fuel) {
            fuel_it.quantity = 10_000;
        }
    });
    spawn_ship(&ctx, origin_sys, anchor_ship, ship_tid, anchor_id, DVec3::ZERO, 0.0, 20_000.0).await;
    spawn_ship(&ctx, origin_sys, pass_ship, 587, pass_id, DVec3::new(1_000.0, 0.0, 0.0), 0.0, 1_000.0).await;
    anchor_sess.solar_system_id = Some(origin_sys);
    pass_sess.solar_system_id = Some(origin_sys);

    let mut low_cap_cs = origin_h
        .get_combat_state(anchor_ship)
        .await
        .unwrap()
        .expect("anchor combat state");
    low_cap_cs.capacitor = 1.0;
    low_cap_cs.max_capacitor = 20_000.0;
    origin_h.set_combat_state(anchor_ship, low_cap_cs).await.unwrap();
    let err_cap = handle_cyno_portal(
        &ctx,
        &mut anchor_sess,
        "beyonce",
        "CmdJumpToFleetModuleBeacon",
        &[
            PyRep::Integer(cyno_pilot_id),
            PyRep::Integer(i64::from(dest_sys)),
            PyRep::Integer(beacon_id),
        ],
    )
    .await
    .expect("handled")
    .expect_err("low capacitor must reject before waking dest_sys");
    assert_eq!(err_cap.code, "NotEnoughCapacitor");
    assert!(ctx.systems.get_handle(dest_sys).is_none());

    let mut full_cap_cs = origin_h
        .get_combat_state(anchor_ship)
        .await
        .unwrap()
        .expect("anchor combat state");
    full_cap_cs.capacitor = 20_000.0;
    full_cap_cs.max_capacitor = 20_000.0;
    origin_h.set_combat_state(anchor_ship, full_cap_cs).await.unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(fuel_it) = snap.items.get_mut(&anchor_fuel) {
            fuel_it.quantity = 0;
        }
    });

    let err_single_fuel = handle_cyno_portal(
        &ctx,
        &mut anchor_sess,
        "beyonce",
        "CmdJumpToFleetModuleBeacon",
        &[
            PyRep::Integer(cyno_pilot_id),
            PyRep::Integer(i64::from(dest_sys)),
            PyRep::Integer(beacon_id),
        ],
    )
    .await
    .expect("handled")
    .expect_err("missing fuel must reject solo jump without waking dest_sys");
    assert_eq!(err_single_fuel.code, "NotEnoughFuel");
    assert!(ctx.systems.get_handle(dest_sys).is_none());

    let err_group_fuel = handle_cyno_portal(
        &ctx,
        &mut anchor_sess,
        "beyonce",
        "CmdGroupJumpToFleetModuleBeacon",
        &[
            PyRep::Integer(cyno_pilot_id),
            PyRep::Integer(i64::from(dest_sys)),
            PyRep::Integer(beacon_id),
        ],
    )
    .await
    .expect("handled")
    .expect_err("missing fuel must reject conduit jump without waking dest_sys");
    assert_eq!(err_group_fuel.code, "NotEnoughFuel");
    assert!(ctx.systems.get_handle(dest_sys).is_none());

    cyno_state(&ctx).state.write().unwrap().bridges.insert(
        anchor_ship,
        ActiveJumpBridge {
            bridger_char_id: anchor_id,
            bridger_ship_id: anchor_ship,
            portal_module_id: portal_mod_id,
            portal_module_type_id: portal_mod_type,
            origin_system_id: origin_sys,
            beacon,
            distance_ly: 2.0,
            expires_at_unix: ctx.now_unix_secs() + 600,
            portal_ball_id: anchor_ship,
        },
    );
    let err_bridge_fuel = handle_cyno_portal(
        &ctx,
        &mut pass_sess,
        "beyonce",
        "CmdJumpThroughFleet",
        &[PyRep::Integer(anchor_id), PyRep::Integer(anchor_ship)],
    )
    .await
    .expect("handled")
    .expect_err("missing fuel must reject bridge passenger jump without waking dest_sys");
    assert_eq!(err_bridge_fuel.code, "NotEnoughFuel");
    assert!(ctx.systems.get_handle(dest_sys).is_none());
}
