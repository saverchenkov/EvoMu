#![forbid(unsafe_code)]

use super::*;
use eve_db::{InventoryFlag, InventoryItemRecord, WorldRepository};
use eve_destiny::{Ball, Ballpark, CombatState, MovementMode, SlimItemMeta};
use eve_sde::{InvType, SdeRegistry};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn custom_inv_type(
    sde: &SdeRegistry,
    type_id: u32,
    group_id: u32,
    category_id: u32,
    capacity: f64,
    name: &str,
    attrs: &[(u16, f64)],
) -> InvType {
    let mut t = sde.types.get(&587).expect("seed type").clone();
    t.type_id = type_id;
    t.group_id = group_id;
    t.category_id = category_id;
    t.capacity = capacity;
    t.name = name.into();
    t.default_attributes.clear();
    for &(k, v) in attrs {
        t.default_attributes.insert(k, v);
    }
    t
}

fn test_ctx_with_custom<F: FnOnce(&mut SdeRegistry)>(mutate_sde: F) -> ServerContext {
    let mut sde = (*shared_sde()).clone();
    mutate_sde(&mut sde);
    let db = Arc::new(WorldRepository::with_demo_seed());
    ServerContext::with_sde_and_repository(Arc::new(sde), db)
}

#[test]
fn validate_module_fitting_constraints_grappler_and_max_group() {
    let ctx = test_ctx_with_custom(|sde| {
        sde.types.insert(
            999_801,
            custom_inv_type(sde, 999_801, 1672, 7, 0.0, "Heavy Stasis Grappler II", &[]),
        );
    });

    let char_id = 99_000_001;
    let frigate_id = 1_000_900_001;
    let bs_id = 1_000_900_002;
    let grappler_mod = ctx.sde.types.get(&999_801).unwrap().clone();

    let frigate_type = custom_inv_type(&ctx.sde, 587, 25, 6, 100.0, "Rifter", &[]);
    let bs_type = custom_inv_type(&ctx.sde, 641, 27, 6, 500.0, "Megathron", &[]);

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            bs_id,
            InventoryItemRecord {
                item_id: bs_id,
                type_id: 641,
                owner_id: char_id,
                location_id: 60_003_760,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            1_000_900_010,
            InventoryItemRecord {
                item_id: 1_000_900_010,
                type_id: 999_801,
                owner_id: char_id,
                location_id: bs_id,
                flag: InventoryFlag::MedSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });

    ctx.db.with_snapshot(|snap| {
        // Frigate cannot fit Heavy Stasis Grappler
        let err_hull = validate_module_fitting_constraints(&ctx, snap, frigate_id, 1_000_900_011, &grappler_mod, &frigate_type)
            .unwrap_err();
        assert_eq!(err_hull.code, "CanNotFitModuleToShip");

        // Second Heavy Stasis Grappler on Battleship hits MaxGroupFitted (1)
        let err_max = validate_module_fitting_constraints(&ctx, snap, bs_id, 1_000_900_012, &grappler_mod, &bs_type)
            .unwrap_err();
        assert_eq!(err_max.code, "MaxGroupFitted");
    });
}

#[test]
fn nanite_repair_paste_deduct_free_cargo_and_capped_refund() {
    let ctx = test_ctx_with_custom(|sde| {
        sde.types.insert(
            999_810,
            custom_inv_type(sde, 999_810, 25, 6, 5.0, "Small Cargo Test Hull", &[]),
        );
    });

    let char_id = 99_000_010;
    let ship_id = 1_000_900_101;
    let paste_id = 1_000_900_102;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("demo seed character");
        ch.character_id = char_id;
        ch.user_id = char_id as u64;
        ch.name = "Repair Pilot".into();
        snap.characters.insert(char_id, ch);
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 999_810,
                owner_id: char_id,
                location_id: 60_003_760,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            paste_id,
            InventoryItemRecord {
                item_id: paste_id,
                type_id: 28668, // Nanite Repair Paste (0.01 m3)
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 120,
                singleton: false,
                ..Default::default()
            },
        );

        let taken = deduct_paste_from_cargo_in_snap(snap, char_id, ship_id, 50);
        assert_eq!(taken, 50);
        assert_eq!(snap.items.get(&paste_id).unwrap().quantity, 70);

        let free_m3 = ship_free_cargo_m3_in_snap(snap, &ctx.sde, ship_id);
        assert!((free_m3 - 4.30).abs() < 1e-4);

        // Refunding 1,000 units (10.0 m3) caps cleanly at 430 units so cargo volume never exceeds 5.0 m3
        let refunded = refund_paste_to_cargo_capped_in_snap(snap, &ctx.sde, char_id, ship_id, 1_000);
        assert_eq!(refunded, 430);
        assert_eq!(snap.items.get(&paste_id).unwrap().quantity, 500);
    });
}

#[test]
fn thermodynamics_rack_heat_stepping_propagation_and_module_burnout() {
    let ctx = test_ctx_with_custom(|sde| {
        sde.types.insert(
            999_820,
            custom_inv_type(
                sde,
                999_820,
                55,
                7,
                0.0,
                "Hot Overloaded Autocannon",
                &[(1180, 0.25), (1211, 20.0), (40, 40.0)],
            ),
        );
    });

    let char_id = 99_000_020;
    let ship_id = 1_000_900_201;
    let mod1_id = 1_000_900_202;
    let mod2_id = 1_000_900_203;

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: 30_002_505,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        for (mid, flag, dmg) in [(mod1_id, InventoryFlag::HiSlot0, 39.0), (mod2_id, InventoryFlag::HiSlot1, 39.0)] {
            let mut rec = InventoryItemRecord {
                item_id: mid,
                type_id: 999_820,
                owner_id: char_id,
                location_id: ship_id,
                flag,
                quantity: 1,
                singleton: true,
                ..Default::default()
            };
            rec.dynamic_attributes.insert(40, 40.0);
            rec.dynamic_attributes.insert(3, dmg); // already at 39/40 damage
            snap.items.insert(mid, rec);
        }
    });

    let db_opt = Some(Arc::clone(&ctx.db));
    let sde_opt = Some(Arc::clone(&ctx.sde));
    let eval = evaluate_ship_thermodynamics(ship_id, &sde_opt, &db_opt);
    assert!(eval.heat_gen_mult > 0.0);

    let mut cyc = ActiveModuleCycle {
        module_id: mod1_id,
        ship_id,
        owner_char_id: Some(char_id),
        module_type_id: 999_820,
        is_overloaded: true,
        rack_idx: 0,
        heat_damage_per_cycle: 20.0,
        duration_s: 5.0,
        ..Default::default()
    };

    let mut ship_rack_heat = HashMap::new();
    for _ in 0..10 {
        step_rack_heat_per_tick(&mut ship_rack_heat, &[cyc.clone()], &sde_opt, &db_opt, 1.0);
    }
    let hot_val = ship_rack_heat.get(&ship_id).map(|r| r[0]).unwrap_or(0.0);
    assert!(hot_val > 0.25);

    // Apply overheat damage with guaranteed-hit seeded RNG -> burns out high-slot modules!
    let rng = Some(Arc::new(crate::rng::MechanicRng::seeded(7)));
    let mut burned_out = false;
    let mut burned_others = Vec::new();
    for _ in 0..5 {
        apply_overheat_rack_and_damage_on_cycle(
            &cyc,
            &mut ship_rack_heat,
            &sde_opt,
            &db_opt,
            &rng,
            &mut burned_out,
            &mut burned_others,
        );
    }
    assert!(burned_out || !burned_others.is_empty());

    // Stop overloading -> rack heat dissipates on idle ticks
    cyc.is_overloaded = false;
    for _ in 0..15 {
        step_rack_heat_per_tick(&mut ship_rack_heat, &[], &sde_opt, &db_opt, 2.0);
    }
    let cooled_val = ship_rack_heat.get(&ship_id).map(|r| r[0]).unwrap_or(0.0);
    assert!(cooled_val < hot_val);
}

#[tokio::test]
async fn interdiction_probe_untargetable_check_and_ballpark_lifetime_despawn() {
    let ctx = test_ctx_with_custom(|_| {});
    let sys_id = 30_002_505;
    let probe_id = 1_000_900_301;
    let probe_tid = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 548)
        .map(|t| t.type_id)
        .unwrap_or(22778);

    let sys = ctx.systems.get_or_spawn(sys_id);
    let pball = Ball {
        id: probe_id,
        type_id: probe_tid,
        position: DVec3::new(10_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 100.0,
        inertia: 1.0,
        mass: 10_000.0,
        radius: 100.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    let meta = SlimItemMeta {
        group_id: 548,
        category_id: 8,
        owner_id: 99_000_030,
        char_id: Some(99_000_030),
        corp_id: 98_000_001,
        alliance_id: 0,
        security_status: 0.0,
        is_cloaked: false,
        ..Default::default()
    };
    sys.spawn_ball_with_meta(pball, CombatState::default(), meta)
        .await
        .expect("spawn probe");

    if ctx.sde.types.get(&probe_tid).is_some_and(|t| matches!(t.group_id, 548 | 4088)) {
        assert!(is_untargetable_interdiction_probe(&ctx, &sys, probe_id).await);
    }

    // Track probe lifetime in Ballpark and verify expiration despawns ball & bubble
    let mut tactical = tactical_modules::TacticalSystemRuntime::default();
    tactical.active_interdiction_probes.insert(
        probe_id,
        ActiveInterdictionProbe {
            probe_id,
            probe_type_id: probe_tid,
            solar_system_id: sys_id,
            remaining_s: 10.0,
            is_wubble: true,
        },
    );
    let mut bp = Ballpark::new(sys_id);
    bp.balls.insert(
        probe_id,
        Ball {
            id: probe_id,
            type_id: probe_tid,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 100.0,
            inertia: 1.0,
            mass: 10_000.0,
            radius: 100.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
    );
    bp.add_warp_bubble(probe_id, DVec3::ZERO, 20_000.0);
    step_interdiction_probes_lifetime(&mut bp, &mut tactical, 5.0);
    assert!(bp.balls.contains_key(&probe_id));
    assert!(tactical.active_interdiction_probes.contains_key(&probe_id));
    step_interdiction_probes_lifetime(&mut bp, &mut tactical, 6.0);
    assert!(!bp.balls.contains_key(&probe_id));
    assert!(!tactical.active_interdiction_probes.contains_key(&probe_id));
}

#[tokio::test]
async fn interdiction_launcher_cadence_probe_expiry_and_rewake_sim_clock_continuity() {
    let null_sys = 30_004_759_u32;
    let dictor_ship_tid = 22_456_u32;
    let launcher_tid = 22_782_u32;
    let disrupt_probe_tid = 22_778_u32;

    let ctx = test_ctx_with_custom(|sde| {
        sde.solar_systems.insert(
            null_sys,
            eve_sde::SolarSystem {
                solar_system_id: null_sys,
                region_id: 10_000_060,
                constellation_id: 20_000_700,
                name: "Delve Actor Test".into(),
                security_status: -0.5,
                radius: 1e12,
                galactic_pos_ly: [0.0; 3],
                planet_ids: vec![],
                stations: vec![],
                wormhole_class_id: None,
            },
        );
        sde.types.insert(
            dictor_ship_tid,
            custom_inv_type(sde, dictor_ship_tid, 541, 6, 100.0, "Sabre", &[]),
        );
        sde.types.insert(
            launcher_tid,
            custom_inv_type(
                sde,
                launcher_tid,
                589,
                7,
                15.0,
                "Interdiction Sphere Launcher I",
                &[(51, 5_000.0), (1795, 60_000.0)],
            ),
        );
        let mut probe_t = custom_inv_type(
            sde,
            disrupt_probe_tid,
            548,
            8,
            0.0,
            "Warp Disrupt Probe",
            &[(281, 10_000.0), (103, 20_000.0), (9, 800.0)],
        );
        probe_t.volume = 5.0;
        sde.types.insert(disrupt_probe_tid, probe_t);
    });
    // Freeze wallclock so firing cadence is exercised strictly by actor `sim_elapsed_secs` advances.
    ctx.set_clock(Arc::new(eve_db::VirtualServerClock::with_fixed_base(
        1_800_000_000,
    )));

    let char_id = 90_000_001_i64;
    let ship_id = 1_900_001_i64;
    let mod_id = 1_900_002_i64;
    let charge_id = 1_900_003_i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = null_sys;
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: dictor_ship_tid,
                owner_id: char_id,
                location_id: null_sys as i64,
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
                type_id: launcher_tid,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            charge_id,
            InventoryItemRecord {
                item_id: charge_id,
                type_id: disrupt_probe_tid,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 3,
                singleton: false,
                ..Default::default()
            },
        );
    });

    let mod_type = ctx.sde.types.get(&launcher_tid).expect("launcher SDE").clone();
    let fitted_mod = eve_dogma::FittedModule {
        item_id: mod_id,
        type_id: launcher_tid,
        flag_id: InventoryFlag::HiSlot0 as u16,
        state: eve_dogma::ModuleState::Online,
        charge_type_id: Some(disrupt_probe_tid),
        charge_quantity: 3,
        damage_hp: 0.0,
        max_hp: 40.0,
        dynamic_attribute_overrides: HashMap::new(),
    };

    let sys = ctx.systems.get_or_spawn(null_sys);
    sys.spawn_ball_with_meta(
        Ball {
            id: ship_id,
            type_id: dictor_ship_tid,
            position: DVec3::new(1_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1_500_000.0,
            radius: 60.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
        CombatState::default(),
        SlimItemMeta::default(),
    )
    .await
    .expect("spawn interdictor");

    // 1. First launch succeeds at sim_elapsed_secs = 0.0.
    let res1 = activate_interdiction_sphere_launcher(
        &ctx,
        &sys,
        null_sys,
        char_id,
        ship_id,
        dictor_ship_tid,
        mod_id,
        &fitted_mod,
        &mod_type,
        "useMissiles",
        None,
    )
    .await
    .expect("first probe launch");
    let probe1_id = res1
        .dict_get("probeID")
        .and_then(|v| v.as_i64())
        .expect("probe1 id");
    {
        let view = sys.view();
        assert!(view.balls.contains_key(&probe1_id));
        assert!(view.tactical.active_interdiction_probes.contains_key(&probe1_id));
        assert!(view.tactical.launcher_last_fire.contains_key(&mod_id));
        assert!(view.warp_bubble_mgr.bubbles.contains_key(&probe1_id));
    }

    // 2. Step +2.0s (< 5.0s cadence): launch rejects with ModuleReactivationDelay while probe1 remains active.
    sys.step_manual(2.0).await.expect("step 2s");
    assert!((sys.sim_elapsed_secs() - 2.0).abs() < 1e-6);
    let err = activate_interdiction_sphere_launcher(
        &ctx,
        &sys,
        null_sys,
        char_id,
        ship_id,
        dictor_ship_tid,
        mod_id,
        &fitted_mod,
        &mod_type,
        "useMissiles",
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "ModuleReactivationDelay");
    assert!(sys
        .view()
        .tactical
        .active_interdiction_probes
        .contains_key(&probe1_id));

    // 3. Step +4.0s (total 6.0s >= 5.0s cadence): second launch succeeds cleanly.
    sys.step_manual(4.0).await.expect("step 4s");
    assert!((sys.sim_elapsed_secs() - 6.0).abs() < 1e-6);
    let res2 = activate_interdiction_sphere_launcher(
        &ctx,
        &sys,
        null_sys,
        char_id,
        ship_id,
        dictor_ship_tid,
        mod_id,
        &fitted_mod,
        &mod_type,
        "useMissiles",
        None,
    )
    .await
    .expect("second probe launch after 6s sim advance");
    let probe2_id = res2
        .dict_get("probeID")
        .and_then(|v| v.as_i64())
        .expect("probe2 id");
    assert_ne!(probe1_id, probe2_id);
    {
        let view = sys.view();
        assert!(view.tactical.active_interdiction_probes.contains_key(&probe1_id));
        assert!(view.tactical.active_interdiction_probes.contains_key(&probe2_id));
        let stamp = view
            .tactical
            .launcher_last_fire
            .get(&mod_id)
            .expect("updated launcher stamp");
        assert!((stamp.fired_sim_s - 6.0).abs() < 1e-6);
    }

    // 4. Step +5.0s (total 11.0s > 10.0s lifetime for probe1, 5.0s remaining for probe2):
    //    probe1 expires and despawns its ball & warp bubble, while probe2 stays live.
    sys.step_manual(5.0).await.expect("step 5s");
    assert!((sys.sim_elapsed_secs() - 11.0).abs() < 1e-6);
    {
        let view = sys.view();
        assert!(!view.balls.contains_key(&probe1_id));
        assert!(!view.warp_bubble_mgr.bubbles.contains_key(&probe1_id));
        assert!(!view.tactical.active_interdiction_probes.contains_key(&probe1_id));
        assert!(view.balls.contains_key(&probe2_id));
        assert!(view.warp_bubble_mgr.bubbles.contains_key(&probe2_id));
        assert!(view.tactical.active_interdiction_probes.contains_key(&probe2_id));
    }

    // 5. Stop system actor and re-wake: sim_elapsed_secs continues cleanly from 11.0s while crash-lost tactical runtime resets.
    drop(sys);
    assert!(ctx.systems.stop_system(null_sys).await);
    assert!((ctx.systems.persisted_system_sim_time_s(null_sys) - 11.0).abs() < 1e-6);

    let sys_rewoken = ctx.systems.get_or_spawn(null_sys);
    assert!((sys_rewoken.sim_elapsed_secs() - 11.0).abs() < 1e-6);
    assert!((sys_rewoken.view().sim_elapsed_secs - 11.0).abs() < 1e-6);
    assert!(sys_rewoken.view().tactical.is_empty());

    sys_rewoken.step_manual(2.0).await.expect("step rewoken 2s");
    assert!((sys_rewoken.sim_elapsed_secs() - 13.0).abs() < 1e-6);
    assert!((ctx.systems.persisted_system_sim_time_s(null_sys) - 13.0).abs() < 1e-6);
}

#[tokio::test]
async fn wubble_debuff_clears_on_dock_and_remove_ball_without_leaking_or_reapplying() {
    let ctx = test_ctx_with_custom(|_| {});
    let sys_id = 30_000_142_u32;
    let sys = ctx.systems.get_or_spawn(sys_id);
    let ship_dock = 1_910_001_i64;
    let ship_jump = 1_910_002_i64;
    let station_id = 60_003_760_i64;

    let spawn_ship = |ship_id: i64, pos: glam::DVec3| Ball {
        id: ship_id,
        type_id: 587,
        position: pos,
        velocity: glam::DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 1.0,
        mass: 1_000_000.0,
        radius: 50.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    sys.spawn_ball_with_meta(
        spawn_ship(ship_dock, glam::DVec3::ZERO),
        CombatState::default(),
        SlimItemMeta::default(),
    )
    .await
    .expect("spawn dock ship");
    sys.spawn_ball_with_meta(
        spawn_ship(ship_jump, glam::DVec3::new(1_000.0, 0.0, 0.0)),
        CombatState::default(),
        SlimItemMeta::default(),
    )
    .await
    .expect("spawn jump ship");

    let debuff = crate::system_actor::npc_tactical_state_types::ActiveWubbleDebuff {
        remaining_s: 15.0,
        velocity_multiplier: 0.70,
    };
    sys.insert_active_wubble_debuff_sync(ship_dock, debuff)
        .expect("seed dock ship debuff");
    sys.insert_active_wubble_debuff_sync(ship_jump, debuff)
        .expect("seed jump ship debuff");
    sys.step_manual(1.0).await.expect("step 1s");

    assert!(ctx.systems.active_wubble_debuff_for_ship(ship_dock).is_some());
    assert!(ctx.systems.active_wubble_debuff_for_ship(ship_jump).is_some());
    assert!(
        sys.test_with_ballpark_async(move |bp| {
            bp.active_wubble_multipliers.contains_key(&ship_dock)
                && bp.active_wubble_multipliers.contains_key(&ship_jump)
        })
        .await
    );

    assert!(
        sys.accept_docking(ship_dock, station_id, glam::DVec3::ZERO)
            .await
            .is_some(),
        "accept_docking must remove ship_dock"
    );
    assert!(
        sys.remove_ball(ship_jump).await.is_some(),
        "remove_ball must remove ship_jump"
    );

    assert!(ctx.systems.active_wubble_debuff_for_ship(ship_dock).is_none());
    assert!(ctx.systems.active_wubble_debuff_for_ship(ship_jump).is_none());
    assert!(sys.view().tactical.active_wubble_debuffs.is_empty());
    assert!(
        sys.test_with_ballpark_async(|bp| bp.active_wubble_multipliers.is_empty())
            .await
    );

    // Re-entering space ("undock") must not resurrect a stale debuff.
    sys.spawn_ball_with_meta(
        spawn_ship(ship_dock, glam::DVec3::new(500.0, 0.0, 0.0)),
        CombatState::default(),
        SlimItemMeta::default(),
    )
    .await
    .expect("respawn undocked ship");
    sys.step_manual(1.0).await.expect("step after undock");
    assert!(ctx.systems.active_wubble_debuff_for_ship(ship_dock).is_none());
    assert!(
        !sys.test_with_ballpark_async(move |bp| bp.active_wubble_multipliers.contains_key(&ship_dock))
            .await
    );

    // Defense in depth: any orphan off-grid entry still expires via step_wubble_probes_and_debuffs.
    sys.insert_active_wubble_debuff_sync(
        1_910_003,
        crate::system_actor::npc_tactical_state_types::ActiveWubbleDebuff {
            remaining_s: 2.0,
            velocity_multiplier: 0.70,
        },
    )
    .expect("seed orphan debuff");
    sys.step_manual(3.0).await.expect("expire orphan debuff");
    assert!(sys.view().tactical.active_wubble_debuffs.is_empty());
}

#[tokio::test]
async fn wubble_debuff_clears_on_take_ball_dock_jump_and_combat_destruction() {
    let ctx = test_ctx_with_custom(|_| {});
    let sys_id = 30_000_142_u32;
    let sys = ctx.systems.get_or_spawn(sys_id);
    let ship_take_dock = 1_910_101_i64;
    let ship_take_jump = 1_910_102_i64;
    let ship_killed = 1_910_103_i64;
    let ship_cleared = 1_910_104_i64;
    let orphan_absent = 1_910_105_i64;
    let ship_zero_cycle = 1_910_106_i64;
    let station_id = 60_003_760_i64;

    let spawn_ship = |ship_id: i64, pos: glam::DVec3| Ball {
        id: ship_id,
        type_id: 587,
        position: pos,
        velocity: glam::DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 1.0,
        mass: 1_000_000.0,
        radius: 50.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    let live_cs = CombatState {
        base_max_velocity: Some(300.0),
        base_mass: Some(1_000_000.0),
        base_inertia: Some(1.0),
        base_signature_radius: Some(50.0),
        shield_hp: 100.0,
        armor_hp: 100.0,
        structure_hp: 100.0,
        ..Default::default()
    };
    for (sid, pos) in [
        (ship_take_dock, glam::DVec3::ZERO),
        (ship_take_jump, glam::DVec3::new(1_000.0, 0.0, 0.0)),
        (ship_killed, glam::DVec3::new(2_000.0, 0.0, 0.0)),
        (ship_cleared, glam::DVec3::new(3_000.0, 0.0, 0.0)),
        (ship_zero_cycle, glam::DVec3::new(4_000.0, 0.0, 0.0)),
    ] {
        sys.spawn_ball_with_meta(spawn_ship(sid, pos), live_cs.clone(), SlimItemMeta::default())
            .await
            .expect("spawn test ship");
    }

    // Active MWD cycle on `ship_take_jump` (+500% -> 6.0x) and active cycle on `ship_cleared`
    // (to exercise spawn_ball_with_combat reconcile when `ship_zero_cycle` has zero own cycles).
    for (sid, mid, boost) in [
        (ship_take_jump, 9_900_001_i64, 5.0),
        (ship_cleared, 9_900_002_i64, 1.0),
    ] {
        sys.add_module_cycle(crate::system_actor::ActiveModuleCycle {
            ship_id: sid,
            module_id: mid,
            duration_s: 10.0,
            repeat: 1,
            speed_boost_factor: boost,
            ..Default::default()
        })
        .await
        .expect("add active propulsion cycle");
    }

    let debuff = crate::system_actor::npc_tactical_state_types::ActiveWubbleDebuff {
        remaining_s: 15.0,
        velocity_multiplier: 0.70,
    };
    for sid in [
        ship_take_dock,
        ship_take_jump,
        ship_killed,
        ship_cleared,
        orphan_absent,
        ship_zero_cycle,
    ] {
        sys.insert_active_wubble_debuff_sync(sid, debuff)
            .expect("seed active wubble debuff");
    }
    sys.step_manual(1.0).await.expect("populate active_wubble_multipliers");

    // 1. Production docking (`take_ball_for_docking` -> SystemCommand::TakeBall).
    assert!(
        sys.take_ball_for_docking(ship_take_dock, station_id, glam::DVec3::ZERO)
            .await
            .is_some()
    );
    assert!(ctx.systems.active_wubble_debuff_for_ship(ship_take_dock).is_none());
    assert!(!sys.view().tactical.active_wubble_debuffs.contains_key(&ship_take_dock));
    assert!(
        !sys.test_with_ballpark_async(move |bp| {
            bp.active_wubble_multipliers.contains_key(&ship_take_dock)
        })
        .await
    );

    // 2a. Production stargate jump (`take_ball_preserving_db`) with own active MWD cycle:
    //     snapshot preserves webbed multiplier (`0.70`), and `RestoreBallIfAbsent` restores MWD + web
    //     kinematics (`300 * 6.0 * 0.70 = 1260.0`) plus `SetMaxSpeed`.
    let taken_jump = sys
        .take_ball_preserving_db(ship_take_jump)
        .await
        .expect("take_ball_preserving_db must return TakenBall");
    assert!(taken_jump.active_wubble_debuff.is_some());
    assert!(
        (taken_jump
            .combat_state
            .as_ref()
            .expect("taken combat state")
            .web_velocity_multiplier
            - 0.70)
            .abs()
            < 1e-6
    );
    assert!((taken_jump.ball.max_velocity - 210.0).abs() < 1e-3);
    assert_eq!(taken_jump.removed_own_cycles.len(), 1);
    assert!(ctx.systems.active_wubble_debuff_for_ship(ship_take_jump).is_none());
    assert!(!sys.view().tactical.active_wubble_debuffs.contains_key(&ship_take_jump));
    assert!(
        !sys.test_with_ballpark_async(move |bp| {
            bp.active_wubble_multipliers.contains_key(&ship_take_jump)
        })
        .await
    );

    sys.test_with_ballpark_mut_async(|bp| bp.pending_events.clear())
        .await;
    sys.restore_ball_if_absent(taken_jump.clone())
        .await
        .expect("restore_ball_if_absent must restore ship");
    assert!(ctx.systems.active_wubble_debuff_for_ship(ship_take_jump).is_some());
    let (restored_wubble_mult, restored_web_cs, restored_max_v, set_speed_count) = sys
        .test_with_ballpark_async(move |bp| {
            let wm = bp.active_wubble_multipliers.get(&ship_take_jump).copied();
            let cs_web = bp.combat_states[&ship_take_jump].web_velocity_multiplier;
            let max_v = bp.balls[&ship_take_jump].max_velocity;
            let set_speed = bp
                .pending_events
                .iter()
                .filter(|ev| {
                    matches!(
                        ev,
                        eve_destiny::DestinyEvent::SetMaxSpeed { ball_id, max_speed }
                            if *ball_id == ship_take_jump && (*max_speed - 1260.0).abs() < 1e-3
                    )
                })
                .count();
            (wm, cs_web, max_v, set_speed)
        })
        .await;
    assert_eq!(restored_wubble_mult, Some(0.70));
    assert!((restored_web_cs - 0.70).abs() < 1e-6);
    assert!((restored_max_v - 1260.0).abs() < 1e-3);
    assert_eq!(set_speed_count, 1, "rollback must emit SetMaxSpeed once for restored webbed MWD speed");

    // 2b. Zero own cycles on taken ship while another ship (`ship_cleared`) has active cycles:
    //     `RestoreBallIfAbsent` keeps `web_velocity_multiplier = 0.70` and `max_velocity = 210.0`
    //     both for intact snapshots and drifted unwebbed snapshots.
    let mut taken_zero = sys
        .take_ball_preserving_db(ship_zero_cycle)
        .await
        .expect("take_ball_preserving_db zero-cycle ship");
    assert!(taken_zero.removed_own_cycles.is_empty());
    taken_zero.ball.max_velocity = 300.0;
    taken_zero
        .combat_state
        .as_mut()
        .expect("cs")
        .web_velocity_multiplier = 1.0;
    sys.test_with_ballpark_mut_async(|bp| bp.pending_events.clear())
        .await;
    sys.restore_ball_if_absent(taken_zero)
        .await
        .expect("restore_ball_if_absent zero-cycle ship");
    let (zero_web, zero_max_v, zero_set_speed) = sys
        .test_with_ballpark_async(move |bp| {
            let cs_web = bp.combat_states[&ship_zero_cycle].web_velocity_multiplier;
            let max_v = bp.balls[&ship_zero_cycle].max_velocity;
            let set_speed = bp
                .pending_events
                .iter()
                .filter(|ev| {
                    matches!(
                        ev,
                        eve_destiny::DestinyEvent::SetMaxSpeed { ball_id, max_speed }
                            if *ball_id == ship_zero_cycle && (*max_speed - 210.0).abs() < 1e-3
                    )
                })
                .count();
            (cs_web, max_v, set_speed)
        })
        .await;
    assert!((zero_web - 0.70).abs() < 1e-6);
    assert!((zero_max_v - 210.0).abs() < 1e-3);
    assert_eq!(zero_set_speed, 1);

    // Finalize jump out: subsequent stale `restore_ball_if_absent` on already-present ship must not resurrect debuff.
    let taken_jump2 = sys
        .take_ball_preserving_db(ship_take_jump)
        .await
        .expect("second take_ball_preserving_db");
    assert!(ctx.systems.active_wubble_debuff_for_ship(ship_take_jump).is_none());
    sys.spawn_ball_with_meta(
        spawn_ship(ship_take_jump, glam::DVec3::new(1_200.0, 0.0, 0.0)),
        live_cs.clone(),
        SlimItemMeta::default(),
    )
    .await
    .expect("respawn ship before stale restore_ball_if_absent");
    sys.restore_ball_if_absent(taken_jump2)
        .await
        .expect("stale restore_ball_if_absent no-op");
    assert!(ctx.systems.active_wubble_debuff_for_ship(ship_take_jump).is_none());
    assert!(
        !sys.test_with_ballpark_async(move |bp| {
            bp.active_wubble_multipliers.contains_key(&ship_take_jump)
        })
        .await
    );

    // 3. `TakeBall` absent-ball early return must still clear any orphaned wubble debuff.
    assert!(sys.take_ball(orphan_absent).await.is_none());
    assert!(ctx.systems.active_wubble_debuff_for_ship(orphan_absent).is_none());
    assert!(!sys.view().tactical.active_wubble_debuffs.contains_key(&orphan_absent));

    // 4. Combat destruction (`ApplyDamage` -> `finish_ball_damage_command`).
    let dmg_res = sys
        .apply_damage_with_attacker(
            ship_killed,
            eve_destiny::DamageVector::new(100_000.0, 0.0, 0.0, 0.0),
            None,
        )
        .await
        .expect("apply lethal damage");
    assert!(matches!(dmg_res, Some((_, true, _))));
    assert!(ctx.systems.active_wubble_debuff_for_ship(ship_killed).is_none());
    assert!(!sys.view().tactical.active_wubble_debuffs.contains_key(&ship_killed));
    assert!(
        !sys.test_with_ballpark_async(move |bp| {
            bp.active_wubble_multipliers.contains_key(&ship_killed)
        })
        .await
    );

    // Respawning previously docked/jumped ship and stepping must not resurrect stale debuffs.
    sys.spawn_ball_with_meta(
        spawn_ship(ship_take_dock, glam::DVec3::new(500.0, 0.0, 0.0)),
        live_cs,
        SlimItemMeta::default(),
    )
    .await
    .expect("respawn undocked ship");
    sys.step_manual(1.0).await.expect("step after respawn");
    assert!(ctx.systems.active_wubble_debuff_for_ship(ship_take_dock).is_none());
    assert!(
        !sys.test_with_ballpark_async(move |bp| {
            bp.active_wubble_multipliers.contains_key(&ship_take_dock)
        })
        .await
    );

    // 5. ClearTacticalRuntime clears both `tactical` and `ballpark.active_wubble_multipliers` immediately.
    assert!(
        sys.test_with_ballpark_async(move |bp| {
            bp.active_wubble_multipliers.contains_key(&ship_cleared)
        })
        .await
    );
    sys.clear_tactical_runtime()
        .await
        .expect("clear tactical runtime");
    assert!(sys.view().tactical.is_empty());
    assert!(
        sys.test_with_ballpark_async(|bp| bp.active_wubble_multipliers.is_empty())
            .await
    );
}

#[tokio::test]
async fn step_manual_hazard_kill_clears_tactical_wubble_debuffs_and_probes() {
    let ctx = test_ctx_with_custom(|sde| {
        sde.type_lists.remove(&573);
        sde.types.insert(
            23,
            custom_inv_type(sde, 23, 12, 2, 0.0, "Cargo Container", &[]),
        );
    });
    let zarzakh = 30_100_000_u32;
    let sys = ctx.systems.get_or_spawn(zarzakh);
    let ship_hazard = 1_920_001_i64;
    let probe_hazard = 1_920_002_i64;
    let launcher_mod_id = 1_920_003_i64;
    let far_pos = glam::DVec3::new(100_000_000.0, 0.0, 0.0);
    let fragile_cs = CombatState {
        max_structure_hp: 100.0,
        structure_hp: 100.0,
        ..Default::default()
    };

    for (bid, tid) in [(ship_hazard, 587_u32), (probe_hazard, 23_u32)] {
        sys.spawn_ball_with_meta(
            Ball {
                id: bid,
                type_id: tid,
                position: far_pos,
                velocity: glam::DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 1.0,
                mass: 1_000_000.0,
                radius: 50.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            fragile_cs.clone(),
            SlimItemMeta::default(),
        )
        .await
        .expect("spawn hazard ball");
    }

    sys.insert_active_wubble_debuff_sync(
        ship_hazard,
        crate::system_actor::npc_tactical_state_types::ActiveWubbleDebuff {
            remaining_s: 20.0,
            velocity_multiplier: 0.70,
        },
    )
    .expect("seed ship hazard debuff");
    sys.record_interdiction_probe_launch(
        launcher_mod_id,
        LauncherFireStamp {
            fired_unix: 10,
            fired_tick: 0,
            fired_sim_s: 0.0,
        },
        ActiveInterdictionProbe {
            probe_id: probe_hazard,
            probe_type_id: 22_778,
            solar_system_id: zarzakh,
            remaining_s: 60.0,
            is_wubble: true,
        },
        Some(crate::system_actor::npc_tactical_state_types::PendingWubbleProbe {
            probe_id: probe_hazard,
            solar_system_id: zarzakh,
            position: far_pos,
            radius_m: 15_000.0,
            remaining_arming_s: 10.0,
            duration_s: 15.0,
            velocity_multiplier: 0.70,
            detonated: false,
        }),
    )
    .await
    .expect("seed active and pending probe tracking");

    sys.test_with_ballpark_mut_async(move |bp| {
        for bid in [ship_hazard, probe_hazard] {
            bp.zarzakh_tracking.insert(
                bid,
                eve_destiny::ZarzakhExposureState {
                    next_damage_tick: 1,
                    ticks_applied: 2_000,
                    last_seen_tick: 0,
                    ui_state: 2,
                },
            );
        }
    })
    .await;

    sys.step_manual(1.0)
        .await
        .expect("step_manual must execute Zarzakh hazard kill cleanly");

    let view = sys.view();
    assert!(!view.balls.contains_key(&ship_hazard));
    assert!(!view.balls.contains_key(&probe_hazard));
    assert!(ctx.systems.active_wubble_debuff_for_ship(ship_hazard).is_none());
    assert!(view.tactical.active_wubble_debuffs.is_empty());
    assert!(view.tactical.active_interdiction_probes.is_empty());
    assert!(view.tactical.pending_wubble_probes.is_empty());
    assert!(
        sys.test_with_ballpark_async(|bp| bp.active_wubble_multipliers.is_empty())
            .await
    );
}
