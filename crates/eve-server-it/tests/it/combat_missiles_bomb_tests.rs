use crate::service_test_fixtures::{make_fighter_ctx_and_session, make_fighter_item, make_fighter_type};
use eve_destiny::CombatState;
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use eve_server::services::combat_crimewatch::combat_missiles_aoe::*;
use eve_server::services::combat_crimewatch::SafetyLevel;
use eve_server::system_actor::InFlightMissileState;
use std::sync::Arc;
use eve_db::InventoryFlag;
use eve_destiny::{Ball, DamageVector, MovementMode, TargetLock};
use glam::DVec3;
use std::collections::HashMap;

fn make_missile_and_aoe_ctx() -> (ServerContext, SessionState, i64, i64, u32) {
    let (mut ctx, session, char_id, ship_id, sys_id) = make_fighter_ctx_and_session();
    let mut sde = (*ctx.sde).clone();

    // Frigate/cruiser 587
    sde.types.insert(
        587,
        make_fighter_type(587, 25, 6, 10_000.0, vec![(263, 500.0), (265, 500.0), (9, 500.0)]),
    );
    // Capsule pod 670
    sde.types.insert(
        670,
        make_fighter_type(670, 29, 6, 500.0, vec![(9, 400.0)]),
    );
    // Wreck / container 26470 (non-ship cat 2)
    sde.types.insert(
        26_470,
        make_fighter_type(26_470, 186, 2, 100.0, vec![]),
    );
    // Light Missile Launcher 2410 (cat 7, group 509)
    sde.types.insert(
        2_410,
        make_fighter_type(2_410, 509, 7, 5.0, vec![(51, 3_000.0)]),
    );
    // Scourge Light Missile 209 (cat 8, group 384: vel 3750, flight 6000ms, hp 75, expVel 170, expRad 40, drf 0.604)
    sde.types.insert(
        209,
        make_fighter_type(
            209,
            384,
            8,
            0.015,
            vec![
                (37, 3_750.0),
                (281, 6_000.0),
                (9, 75.0),
                (653, 170.0),
                (654, 40.0),
                (1353, 0.604),
            ],
        ),
    );
    // Breacher Pod charge 85001 (cat 8, group 4070: dur 12000ms, flat 150, pct 2.0%)
    sde.types.insert(
        85_001,
        make_fighter_type(
            85_001,
            4070,
            8,
            0.1,
            vec![
                (37, 5_000.0),
                (281, 6_000.0),
                (5735, 30_000.0),
                (5736, 150.0),
                (5737, 5.0),
            ],
        ),
    );
    // Smartbomb 12219 (cat 7, group 72: range 5000, dmg 250 all, cap 30)
    sde.types.insert(
        12_219,
        make_fighter_type(
            12_219,
            72,
            7,
            5.0,
            vec![(99, 5_000.0), (114, 250.0), (116, 250.0), (117, 250.0), (118, 250.0), (6, 30.0)],
        ),
    );
    // Bomb Launcher 27912 (cat 7, group 862: flight 3000ms, vel 2000)
    sde.types.insert(
        27_912,
        make_fighter_type(27_912, 862, 7, 10.0, vec![(281, 3_000.0), (37, 2_000.0)]),
    );
    // Damage Bomb 27916 (group 90, flight 3000ms, vel 2000, blast 15_000, expRad 400, 6400 therm)
    sde.types.insert(
        27_916,
        make_fighter_type(
            27_916,
            90,
            8,
            75.0,
            vec![(281, 3_000.0), (37, 2_000.0), (99, 15_000.0), (654, 400.0), (118, 6_400.0)],
        ),
    );
    // Focused Void Bomb 27920 (group 864, flight 3000ms, vel 2000, neut 2500)
    sde.types.insert(
        27_920,
        make_fighter_type(
            27_920,
            864,
            8,
            75.0,
            vec![(281, 3_000.0), (37, 2_000.0), (99, 15_000.0), (654, 400.0), (97, 2_500.0)],
        ),
    );
    // Lockbreaker Bomb 27924 (group 863, flight 3000ms, vel 2000)
    sde.types.insert(
        27_924,
        make_fighter_type(27_924, 863, 8, 75.0, vec![(281, 3_000.0), (37, 2_000.0), (99, 15_000.0), (654, 400.0)]),
    );
    // Defender Launcher 1599 (cat 7, group 512) + Defender Missile 267 (group 88)
    sde.types.insert(1_599, make_fighter_type(1_599, 512, 7, 5.0, vec![]));
    sde.types.insert(267, make_fighter_type(267, 88, 8, 0.015, vec![]));
    // Scanner probe 30013 (cat 8, group 479)
    sde.types.insert(30_013, make_fighter_type(30_013, 479, 8, 1.0, vec![]));

    ctx.sde = Arc::new(sde);
    (ctx, session, char_id, ship_id, sys_id)
}

fn py_val<'a>(rep: &'a PyRep, key: &str) -> Option<&'a PyRep> {
    match rep {
        PyRep::Dict(entries) => entries
            .iter()
            .find(|(k, _)| matches!(k, PyRep::String(s) if s == key))
            .map(|(_, v)| v),
        PyRep::KeyVal(entries) => entries.get(key),
        _ => None,
    }
}

async fn spawn_missile_target_ball(
    ctx: &ServerContext,
    sys_id: u32,
    id: i64,
    type_id: u32,
    pos: DVec3,
    shield: f64,
    armor: f64,
    hull: f64,
    cap: f64,
) {
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    sys_handle
        .spawn_ball_with_combat(
            Ball {
                id,
                type_id,
                position: pos,
                velocity: DVec3::ZERO,
                max_velocity: 250.0,
                inertia: 1.0,
                mass: 1_000_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState {
                shield_hp: shield,
                max_shield_hp: shield.max(100.0),
                armor_hp: armor,
                max_armor_hp: armor.max(100.0),
                structure_hp: hull,
                max_structure_hp: hull.max(100.0),
                capacitor: cap,
                max_capacitor: cap.max(100.0),
                signature_radius: 120.0,
                base_signature_radius: Some(120.0),
                ..CombatState::default()
            },
        )
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn smartbomb_hits_missiles_probes_drones_ships_and_triggers_concord() {
    let (ctx, _, char_id, ship_id, sys_id) = make_missile_and_aoe_ctx();
    let kwargs = HashMap::new();
    let sys_handle = ctx.systems.get_or_spawn(sys_id);

    spawn_missile_target_ball(&ctx, sys_id, ship_id, 587, DVec3::ZERO, 500.0, 500.0, 500.0, 20.0).await;
    let (_, attacker_ball) = sys_handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(720_001, make_fighter_item(720_001, 12_219, char_id, ship_id, InventoryFlag::HiSlot0, 1));
    });
    let sb_mod = eve_dogma::FittedModule {
        item_id: 720_001,
        type_id: 12_219,
        flag_id: 27,
        state: eve_dogma::ModuleState::Active,
        damage_hp: 0.0,
        max_hp: 40.0,
        charge_type_id: None,
        charge_quantity: 0,
        dynamic_attribute_overrides: HashMap::new(),
    };
    let sb_type = ctx.sde.types.get(&12_219).unwrap();
    let now_unix = ctx.now_unix();

    // 1. Highsec Green safety blocks smartbomb -> CantDoInCurrentSafetyLevel
    eve_server::services::combat_crimewatch::set_char_safety_level(&ctx, char_id, SafetyLevel::Green);
    let err_safety = activate_aoe_or_defender_module_with_cap(
        &ctx, char_id, ship_id, sys_id, 0.9, now_unix, 720_001, &sb_mod, sb_type, &attacker_ball, None, &kwargs, true,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err_safety.code, "CantDoInCurrentSafetyLevel");

    // 2. Red safety with only 20 GJ cap vs 30 GJ cost -> NotEnoughCapacitor
    eve_server::services::combat_crimewatch::set_char_safety_level(&ctx, char_id, SafetyLevel::Red);
    let err_cap = activate_aoe_or_defender_module(
        &ctx, char_id, ship_id, sys_id, 0.9, now_unix, 720_001, &sb_mod, sb_type, &attacker_ball, None, &kwargs,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err_cap.code, "NotEnoughCapacitor");

    // Give ship 200 GJ capacitor and place missile, probe, and enemy ship inside 5 km smartbomb range
    let mut ship_cs = sys_handle.get_combat_state(ship_id).await.unwrap().unwrap();
    ship_cs.capacitor = 200.0;
    sys_handle.set_combat_state(ship_id, ship_cs).await.unwrap();

    let missile_id = 880_000_001i64;
    let probe_id = 880_000_002i64;
    let victim_char = 90_000_002i64;
    let victim_ship = 200_000_222i64;

    spawn_missile_target_ball(&ctx, sys_id, missile_id, 209, DVec3::new(1_000.0, 0.0, 0.0), 0.0, 0.0, 50.0, 0.0).await;
    spawn_missile_target_ball(&ctx, sys_id, probe_id, 30_013, DVec3::new(1_500.0, 0.0, 0.0), 0.0, 0.0, 40.0, 0.0).await;
    spawn_missile_target_ball(&ctx, sys_id, victim_ship, 587, DVec3::new(2_000.0, 0.0, 0.0), 2_000.0, 500.0, 500.0, 500.0).await;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(victim_ship, make_fighter_item(victim_ship, 587, victim_char, sys_id as i64, InventoryFlag::None, 1));
        if let Some(vc) = snap.characters.get_mut(&victim_char) {
            vc.active_ship_id = victim_ship;
        }
    });
    sys_handle
        .upsert_in_flight_missile(InFlightMissileState {
            missile_ball_id: missile_id,
            solar_system_id: sys_id,
            attacker_char_id: victim_char,
            attacker_ship_id: victim_ship,
            launcher_module_id: 900_001,
            launcher_type_id: 2_410,
            missile_type_id: 209,
            target_ball_id: ship_id,
            max_velocity: 3_750.0,
            flight_time_s: 6.0,
            remaining_flight_s: 5.0,
            hp: 50.0,
            max_hp: 50.0,
            base_damage: DamageVector::new(0.0, 0.0, 100.0, 0.0),
            explosion_radius: 40.0,
            explosion_velocity: 170.0,
            drf: 0.604,
            is_fof: false,
            is_breacher_pod: false,
            breacher_dot_duration_s: 0.0,
            breacher_flat_cap: 0.0,
            breacher_pct_cap: 0.0,
            destroyed: false,
            expired: false,
            impacted: false,
            applied_damage: 0.0,
        })
        .await
        .unwrap();

    let res = activate_aoe_or_defender_module(
        &ctx, char_id, ship_id, sys_id, 0.9, now_unix, 720_001, &sb_mod, sb_type, &attacker_ball, None, &kwargs,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(py_val(&res, "concordTriggered").and_then(|v| v.as_bool()), Some(true));
    assert!(sys_handle.get_ball_snapshot(missile_id).await.unwrap().is_none(), "smartbomb destroys missile");
    assert!(sys_handle.get_ball_snapshot(probe_id).await.unwrap().is_none(), "smartbomb destroys probe");
    assert!(sys_handle.get_combat_state(victim_ship).await.unwrap().unwrap().shield_hp < 2_000.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bomb_launcher_damage_void_lockbreaker_and_defender_interception() {
    let (ctx, _, char_id, ship_id, sys_id) = make_missile_and_aoe_ctx();
    let kwargs = HashMap::new();
    let low_sys = 30_000_200u32;
    let _ = ctx.systems.get_or_spawn(sys_id);
    let sys_handle = ctx.systems.get_or_spawn(low_sys);

    spawn_missile_target_ball(&ctx, low_sys, ship_id, 587, DVec3::ZERO, 500.0, 500.0, 500.0, 500.0).await;
    let attacker_ball = Ball {
        id: ship_id,
        type_id: 587,
        position: DVec3::ZERO,
        velocity: DVec3::X,
        max_velocity: 250.0,
        inertia: 1.0,
        mass: 1_000_000.0,
        radius: 40.0,
        speed_fraction: 1.0,
        mode: MovementMode::Stop,
    };

    let bomb_mod = eve_dogma::FittedModule {
        item_id: 730_001,
        type_id: 27_912,
        flag_id: 27,
        state: eve_dogma::ModuleState::Active,
        damage_hp: 0.0,
        max_hp: 40.0,
        charge_type_id: None,
        charge_quantity: 0,
        dynamic_attribute_overrides: HashMap::new(),
    };
    let def_mod = eve_dogma::FittedModule {
        item_id: 730_010,
        type_id: 1_599,
        flag_id: 28,
        state: eve_dogma::ModuleState::Active,
        damage_hp: 0.0,
        max_hp: 40.0,
        charge_type_id: None,
        charge_quantity: 0,
        dynamic_attribute_overrides: HashMap::new(),
    };
    let bomb_mod_t = ctx.sde.types.get(&27_912).unwrap();
    let def_mod_t = ctx.sde.types.get(&1_599).unwrap();
    let now_unix = ctx.now_unix();

    // 1. Highsec check -> BombDisallowedInHighSec
    let err_hi = activate_aoe_or_defender_module(
        &ctx, char_id, ship_id, sys_id, 0.9, now_unix, 730_001, &bomb_mod, bomb_mod_t, &attacker_ball, None, &kwargs,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err_hi.code, "BombDisallowedInHighSec");

    // 2. Empty bomb launcher & empty defender launcher -> NoAmmoLoaded
    eve_server::services::combat_crimewatch::set_char_safety_level(&ctx, char_id, SafetyLevel::Red);
    assert_eq!(
        activate_aoe_or_defender_module(
            &ctx, char_id, ship_id, low_sys, 0.2, now_unix, 730_001, &bomb_mod, bomb_mod_t, &attacker_ball, None, &kwargs,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "NoAmmoLoaded"
    );
    assert_eq!(
        activate_aoe_or_defender_module(
            &ctx, char_id, ship_id, low_sys, 0.2, now_unix, 730_010, &def_mod, def_mod_t, &attacker_ball, None, &kwargs,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "NoAmmoLoaded"
    );

    // Spawn target at predicted detonation point (6_000 m along +X) with target locks & full capacitor
    let target_ship = 300_000_555i64;
    spawn_missile_target_ball(&ctx, low_sys, target_ship, 587, DVec3::new(6_000.0, 0.0, 0.0), 5_000.0, 500.0, 500.0, 3_000.0).await;
    sys_handle
        .add_target_lock(
            target_ship,
            TargetLock {
                target_id: ship_id,
                lock_time_ms: 1_000.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: None,
            },
        )
        .await
        .unwrap();

    // 3. Fire Lockbreaker Bomb (27924) -> breaks target_ship's locks
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(730_002, make_fighter_item(730_002, 27_924, char_id, ship_id, InventoryFlag::HiSlot0, 1));
    });
    let lb_res = activate_aoe_or_defender_module(
        &ctx, char_id, ship_id, low_sys, 0.2, now_unix, 730_001, &bomb_mod, bomb_mod_t, &attacker_ball, None, &kwargs,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(py_val(&lb_res, "bombTypeID").and_then(|v| v.as_i64()), Some(27_924));
    assert!(sys_handle.get_target_locks(target_ship).await.unwrap().is_empty());

    // 4. Fire Void Bomb (27920) -> drains target_ship capacitor
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(730_003, make_fighter_item(730_003, 27_920, char_id, ship_id, InventoryFlag::HiSlot0, 1));
    });
    let void_res = activate_aoe_or_defender_module(
        &ctx, char_id, ship_id, low_sys, 0.2, now_unix, 730_001, &bomb_mod, bomb_mod_t, &attacker_ball, None, &kwargs,
    )
    .await
    .unwrap()
    .unwrap();
    assert!(py_val(&void_res, "totalCapNeutralized").and_then(|v| v.as_f64()).unwrap() > 100.0);

    // 5. Fire Damage Bomb (27916) -> damages target_ship
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(730_004, make_fighter_item(730_004, 27_916, char_id, ship_id, InventoryFlag::HiSlot0, 1));
    });
    let dmg_res = activate_aoe_or_defender_module(
        &ctx, char_id, ship_id, low_sys, 0.2, now_unix, 730_001, &bomb_mod, bomb_mod_t, &attacker_ball, None, &kwargs,
    )
    .await
    .unwrap()
    .unwrap();
    assert!(py_val(&dmg_res, "totalDamageApplied").and_then(|v| v.as_f64()).unwrap() > 100.0);

    // 6. Defender Launcher intercepts active missile
    let mid = 880_000_009i64;
    spawn_missile_target_ball(&ctx, low_sys, mid, 209, DVec3::new(2_000.0, 0.0, 0.0), 0.0, 0.0, 50.0, 0.0).await;
    sys_handle
        .upsert_in_flight_missile(InFlightMissileState {
            missile_ball_id: mid,
            solar_system_id: low_sys,
            attacker_char_id: 90_000_002,
            attacker_ship_id: target_ship,
            launcher_module_id: 900_001,
            launcher_type_id: 2_410,
            missile_type_id: 209,
            target_ball_id: ship_id,
            max_velocity: 3_750.0,
            flight_time_s: 6.0,
            remaining_flight_s: 5.0,
            hp: 50.0,
            max_hp: 50.0,
            base_damage: DamageVector::new(0.0, 0.0, 100.0, 0.0),
            explosion_radius: 40.0,
            explosion_velocity: 170.0,
            drf: 0.604,
            is_fof: false,
            is_breacher_pod: false,
            breacher_dot_duration_s: 0.0,
            breacher_flat_cap: 0.0,
            breacher_pct_cap: 0.0,
            destroyed: false,
            expired: false,
            impacted: false,
            applied_damage: 0.0,
        })
        .await
        .unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(730_011, make_fighter_item(730_011, 267, char_id, ship_id, InventoryFlag::HiSlot1, 2));
    });
    let def_res = activate_aoe_or_defender_module(
        &ctx, char_id, ship_id, low_sys, 0.2, now_unix, 730_010, &def_mod, def_mod_t, &attacker_ball, Some(mid), &kwargs,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(py_val(&def_res, "interceptedMissileID").and_then(|v| v.as_i64()), Some(mid));
}

#[tokio::test]
async fn smartbomb_and_damage_bomb_protect_invuln_ship_only_not_pilot_drone_or_corp_ship() {
    let (mut ctx, _session, char_id, ship_id, sys_id) = make_missile_and_aoe_ctx();
    let mut sde = (*ctx.sde).clone();
    if let Some(sys) = sde.solar_systems.get_mut(&sys_id) {
        sys.security_status = -0.5;
    }
    sde.groups.entry(100).or_insert_with(|| eve_sde::GroupInfo {
        group_id: 100,
        category_id: 18,
        name: "Combat Drone".into(),
        anchorable: false,
        anchored: false,
        fittable_non_singleton: false,
        use_base_price: false,
        published: true,
    });
    sde.types.entry(2454).or_insert_with(|| make_fighter_type(2454, 100, 18, 5.0, vec![]));
    ctx.sde = std::sync::Arc::new(sde);

    let victim_char = 90_730_001i64;
    let unledgered_char = 90_730_002i64;
    let corp_id = 98_730_001i64;
    let protected_ship_ledger = 740_001i64;
    let protected_ship_no_ledger = 740_002i64;
    let pilot_drone = 740_003i64;
    let corp_ship = 740_004i64;
    let module_cloaked_ship = 740_005i64;
    let broken_jump_cloak_ship = 740_006i64;
    let sb_id = 740_010i64;
    let bomb_launcher_id = 740_011i64;
    let bomb_charge_id = 740_012i64;
    let now_unix = ctx.now_unix();

    ctx.db.with_mut_snapshot(|snap| {
        let base_ch = snap.characters.get(&char_id).cloned().unwrap();
        let mut vc1 = base_ch.clone();
        vc1.character_id = victim_char;
        vc1.corporation_id = corp_id;
        vc1.active_ship_id = protected_ship_ledger;
        vc1.solar_system_id = sys_id;
        snap.characters.insert(victim_char, vc1);

        let mut vc2 = base_ch;
        vc2.character_id = unledgered_char;
        vc2.corporation_id = corp_id + 1;
        vc2.active_ship_id = protected_ship_no_ledger;
        vc2.solar_system_id = sys_id;
        snap.characters.insert(unledgered_char, vc2);

        snap.corporations.insert(
            corp_id,
            eve_db::CorporationRecord::new(corp_id, "Shielded CEO Corp", "SHDC", victim_char),
        );
        snap.items.insert(
            protected_ship_ledger,
            make_fighter_item(protected_ship_ledger, 587, victim_char, sys_id as i64, eve_db::InventoryFlag::None, 1),
        );
        snap.items.insert(
            protected_ship_no_ledger,
            make_fighter_item(protected_ship_no_ledger, 587, unledgered_char, sys_id as i64, eve_db::InventoryFlag::None, 1),
        );
        snap.items.insert(
            pilot_drone,
            make_fighter_item(pilot_drone, 2454, victim_char, sys_id as i64, eve_db::InventoryFlag::None, 1),
        );
        snap.items.insert(
            corp_ship,
            make_fighter_item(corp_ship, 587, corp_id, sys_id as i64, eve_db::InventoryFlag::None, 1),
        );
        snap.items.insert(
            module_cloaked_ship,
            make_fighter_item(module_cloaked_ship, 587, unledgered_char, sys_id as i64, eve_db::InventoryFlag::None, 1),
        );
        snap.items.insert(
            broken_jump_cloak_ship,
            make_fighter_item(broken_jump_cloak_ship, 587, unledgered_char, sys_id as i64, eve_db::InventoryFlag::None, 1),
        );
        snap.items.insert(
            sb_id,
            make_fighter_item(sb_id, 12_219, char_id, ship_id, eve_db::InventoryFlag::HiSlot1, 1),
        );
        snap.items.insert(
            bomb_launcher_id,
            make_fighter_item(bomb_launcher_id, 27_912, char_id, ship_id, eve_db::InventoryFlag::HiSlot0, 1),
        );
        snap.items.insert(
            bomb_charge_id,
            make_fighter_item(bomb_charge_id, 27_916, char_id, ship_id, eve_db::InventoryFlag::HiSlot0, 4),
        );
    });

    eve_server::services::combat_crimewatch::set_char_safety_level(
        &ctx,
        char_id,
        eve_server::services::combat_crimewatch::SafetyLevel::Red,
    );
    // Both protected ships are shielded by ballpark CombatState timers (`blocks_area_effect()`),
    // while victim_char's drone, CEO corp ship, module-cloaked ship, and broken-jump-cloak ship take damage.
    spawn_missile_target_ball(&ctx, sys_id, ship_id, 587, DVec3::ZERO, 5_000.0, 5_000.0, 5_000.0, 2_000.0).await;
    spawn_missile_target_ball(&ctx, sys_id, protected_ship_ledger, 587, DVec3::new(2_000.0, 0.0, 0.0), 5_000.0, 5_000.0, 5_000.0, 500.0).await;
    spawn_missile_target_ball(&ctx, sys_id, protected_ship_no_ledger, 587, DVec3::new(2_100.0, 0.0, 0.0), 5_000.0, 5_000.0, 5_000.0, 500.0).await;
    spawn_missile_target_ball(&ctx, sys_id, pilot_drone, 2454, DVec3::new(2_200.0, 0.0, 0.0), 5_000.0, 5_000.0, 5_000.0, 0.0).await;
    spawn_missile_target_ball(&ctx, sys_id, corp_ship, 587, DVec3::new(2_300.0, 0.0, 0.0), 5_000.0, 5_000.0, 5_000.0, 500.0).await;
    spawn_missile_target_ball(&ctx, sys_id, module_cloaked_ship, 587, DVec3::new(2_400.0, 0.0, 0.0), 5_000.0, 5_000.0, 5_000.0, 500.0).await;
    spawn_missile_target_ball(&ctx, sys_id, broken_jump_cloak_ship, 587, DVec3::new(2_500.0, 0.0, 0.0), 5_000.0, 5_000.0, 5_000.0, 500.0).await;

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    for bid in [protected_ship_ledger, protected_ship_no_ledger] {
        let _ = sys_handle.modify_combat_state(bid, |cs| {
            cs.apply_jump_cloak_and_invuln_timers(60);
            cs.is_cloaked = false;
        }).await;
    }
    let _ = sys_handle.modify_combat_state(module_cloaked_ship, |cs| {
        cs.is_cloaked = true;
        cs.gate_cloak_remaining_ticks = 0;
        cs.undock_invulnerable_remaining_ticks = 0;
        cs.sync_invuln_with_undock_timer = false;
    }).await;
    let _ = sys_handle.modify_combat_state(broken_jump_cloak_ship, |cs| {
        cs.apply_jump_cloak_and_invuln_timers(60);
        cs.undock_invulnerable_remaining_ticks = 0;
    }).await;

    let attacker_ball = Ball {
        id: ship_id,
        type_id: 587,
        position: DVec3::ZERO,
        velocity: DVec3::X,
        max_velocity: 250.0,
        inertia: 1.0,
        mass: 1_000_000.0,
        radius: 40.0,
        speed_fraction: 1.0,
        mode: MovementMode::Stop,
    };
    let sb_mod = eve_dogma::FittedModule {
        item_id: sb_id,
        type_id: 12_219,
        flag_id: eve_db::InventoryFlag::HiSlot1 as u16,
        state: eve_dogma::ModuleState::Active,
        damage_hp: 0.0,
        max_hp: 40.0,
        charge_type_id: None,
        charge_quantity: 0,
        dynamic_attribute_overrides: HashMap::new(),
    };
    let bomb_mod = eve_dogma::FittedModule {
        item_id: bomb_launcher_id,
        type_id: 27_912,
        flag_id: eve_db::InventoryFlag::HiSlot0 as u16,
        state: eve_dogma::ModuleState::Active,
        damage_hp: 0.0,
        max_hp: 40.0,
        charge_type_id: None,
        charge_quantity: 0,
        dynamic_attribute_overrides: HashMap::new(),
    };
    let sb_mod_t = ctx.sde.types.get(&12_219).unwrap();
    let bomb_mod_t = ctx.sde.types.get(&27_912).unwrap();
    let kwargs = HashMap::new();

    // 1. Smartbomb deals 0 damage to both protected ships (including unledgered ship),
    //    while damaging pilot_drone, corp_ship (CEO = victim_char), genuine module-cloaked ship
    //    without decloaking it (per Cloaking.md), and broken-jump-cloak ship (raw is_cloaked left
    //    stale after undock timer cleared).
    activate_aoe_or_defender_module(
        &ctx, char_id, ship_id, sys_id, -0.5, now_unix, sb_id, &sb_mod, sb_mod_t, &attacker_ball, None, &kwargs,
    )
    .await
    .unwrap()
    .expect("smartbomb succeeds");

    assert_eq!(sys_handle.get_combat_state(protected_ship_ledger).await.unwrap().unwrap().shield_hp, 5_000.0);
    assert_eq!(sys_handle.get_combat_state(protected_ship_no_ledger).await.unwrap().unwrap().shield_hp, 5_000.0);
    let module_cloaked_after_sb = sys_handle.get_combat_state(module_cloaked_ship).await.unwrap().unwrap();
    assert!(module_cloaked_after_sb.shield_hp < 5_000.0);
    assert!(module_cloaked_after_sb.is_cloaked);
    assert!(sys_handle.get_combat_state(pilot_drone).await.unwrap().unwrap().shield_hp < 5_000.0);
    assert!(sys_handle.get_combat_state(corp_ship).await.unwrap().unwrap().shield_hp < 5_000.0);
    assert!(sys_handle.get_combat_state(broken_jump_cloak_ship).await.unwrap().unwrap().shield_hp < 5_000.0);

    // 2. Damage Bomb deals 0 damage to protected ships, while damaging drone, corp ship,
    //    module-cloaked ship without decloaking it (per Cloaking.md bombs hit cloaked ships),
    //    and broken jump cloak.
    for bid in [pilot_drone, corp_ship, module_cloaked_ship, broken_jump_cloak_ship] {
        let _ = sys_handle.modify_combat_state(bid, |cs| cs.shield_hp = 5_000.0).await;
    }
    ctx.clear_all_reactivation_delays();

    activate_aoe_or_defender_module(
        &ctx, char_id, ship_id, sys_id, -0.5, now_unix, bomb_launcher_id, &bomb_mod, bomb_mod_t, &attacker_ball, None, &kwargs,
    )
    .await
    .unwrap()
    .expect("damage bomb succeeds");

    assert_eq!(sys_handle.get_combat_state(protected_ship_ledger).await.unwrap().unwrap().shield_hp, 5_000.0);
    assert_eq!(sys_handle.get_combat_state(protected_ship_no_ledger).await.unwrap().unwrap().shield_hp, 5_000.0);
    assert!(sys_handle.get_combat_state(pilot_drone).await.unwrap().unwrap().shield_hp < 5_000.0);
    assert!(sys_handle.get_combat_state(corp_ship).await.unwrap().unwrap().shield_hp < 5_000.0);
    let module_cloaked_after_bomb = sys_handle.get_combat_state(module_cloaked_ship).await.unwrap().unwrap();
    assert!(module_cloaked_after_bomb.shield_hp < 5_000.0);
    assert!(module_cloaked_after_bomb.is_cloaked);
    assert!(sys_handle.get_combat_state(broken_jump_cloak_ship).await.unwrap().unwrap().shield_hp < 5_000.0);
}
