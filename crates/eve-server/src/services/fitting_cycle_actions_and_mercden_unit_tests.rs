//! Semantic unit tests split from `fitting_module_cycles_helpers_extra_unit_tests`.

use super::fitting_module_cycles_helpers_extra_unit_tests::*;
use crate::services::combat_crimewatch::{set_char_safety_level, SafetyLevel};
use crate::services::inventory_fitting::fitting_module_cycles::*;
use crate::system_actor::PendingCycleAction;
use eve_db::{
    AsteroidRecord, InventoryFlag, InventoryItemRecord, UpwellStructureRecord,
};
use eve_destiny::{Ball, CombatState, MovementMode, SlimItemMeta, TargetLock};
use eve_dogma::{DogmaItemState, FittedModule, ModuleState, ShipFittingEngine};
use glam::DVec3;
use std::collections::HashMap;

#[tokio::test]
async fn burst_jammer_safety_block_and_pending_cycle_actions_salvage_repeat_and_overload() {
    let ctx = make_helper_ctx(|sde| {
        sde.types.insert(
            999_201,
            custom_inv_type(
                sde,
                999_201,
                80,
                7,
                &[(238, 50.0), (239, 50.0), (240, 50.0), (241, 50.0), (197, 15_000.0)],
            ),
        );
        sde.types.insert(
            999_202,
            custom_inv_type(sde, 999_202, 201, 7, &[(238, 100.0), (54, 50_000.0), (2044, 20_000.0)]),
        );
    });
    let char_id = 93_100_020i64;
    let neutral_id = 93_100_021i64;
    let sys_id = 30_000_142u32; // Jita (highsec >= 0.45)
    let ship_id = 1_000_400_201i64;
    let neutral_ship = 1_000_400_202i64;
    let burst_id = 1_000_400_203i64;
    let ecm_id = 1_000_400_204i64;

    seed_char_and_ship(&ctx, char_id, 98_000_001, sys_id, ship_id);
    seed_char_and_ship(&ctx, neutral_id, 98_000_002, sys_id, neutral_ship);

    let sys = ctx.systems.get_or_spawn(sys_id);
    for (bid, oid, pos) in [
        (ship_id, char_id, DVec3::ZERO),
        (neutral_ship, neutral_id, DVec3::new(2_000.0, 0.0, 0.0)),
    ] {
        sys.spawn_ball_with_meta(
            Ball {
                id: bid,
                type_id: 587,
                position: pos,
                velocity: DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 1.0,
                mass: 1_000_000.0,
                radius: 50.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState {
                capacitor: 500.0,
                max_capacitor: 1_000.0,
                ..Default::default()
            },
            SlimItemMeta {
                group_id: 25,
                category_id: 6,
                owner_id: oid,
                char_id: Some(oid),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }

    // 1. Highsec Burst Jammer with Green safety near neutral capsuleer -> SafetyBlocked
    set_char_safety_level(&ctx, char_id, SafetyLevel::Green);
    let burst_type = ctx.sde.types.get(&999_201).unwrap().clone();
    let burst_state = DogmaItemState::from_sde(char_id, 999_201, &ctx.sde);
    let err_safety = handle_ecm_or_burst_jammer_activation(
        &ctx, &sys, sys_id, char_id, ship_id, burst_id, &burst_type, &burst_state, None, 20.0,
    )
    .await
    .unwrap_err();
    assert_eq!(err_safety.code, "SafetyBlocked");

    // 2. Targeted ECM with high jam strength against locked target succeeds
    let ecm_type = ctx.sde.types.get(&999_202).unwrap().clone();
    let ecm_state = DogmaItemState::from_sde(char_id, 999_202, &ctx.sde);
    handle_ecm_or_burst_jammer_activation(
        &ctx,
        &sys,
        sys_id,
        char_id,
        ship_id,
        ecm_id,
        &ecm_type,
        &ecm_state,
        Some(neutral_ship),
        15.0,
    )
    .await
    .unwrap();

    // 3. Survey scanner fallback range when ship is not in space (ship_pos == DVec3::ZERO)
    ctx.db.with_mut_snapshot(|snap| {
        snap.asteroids.insert(
            77_100_001,
            AsteroidRecord {
                asteroid_id: 77_100_001,
                solar_system_id: sys_id,
                belt_id: 40_000_001,
                type_id: 1230,
                quantity: 0, // depleted -> skipped
                initial_quantity: 500,
                radius: 500.0,
                position: (1_000.0, 0.0, 0.0),
            },
        );
    });
    let scan_res = handle_survey_scanner_activation(
        &ctx,
        &sys,
        sys_id,
        char_id,
        999_999_999, // not in ballpark -> ship_pos == ZERO
        burst_id,
        &ecm_type,
        &ecm_state,
    )
    .await;
    assert_eq!(scan_res.dict_get("count").and_then(|v| v.as_i64()), Some(0));

    // 4. execute_pending_cycle_actions: SalvageEnd (refunds deducted_cap_gj), RepeatCycleStart (deactivates on error), SyncOverloadState
    let mut fit = ShipFittingEngine::from_sde(ship_id, 587, &ctx.sde);
    fit.modules.insert(
        ecm_id,
        FittedModule {
            item_id: ecm_id,
            type_id: 999_202,
            flag_id: 19,
            state: ModuleState::Active,
            charge_type_id: None,
            charge_quantity: 0,
            damage_hp: 0.0,
            max_hp: 40.0,
            dynamic_attribute_overrides: HashMap::new(),
        },
    );
    ctx.store_ship_fitting(ship_id, fit);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ecm_id,
            InventoryItemRecord {
                item_id: ecm_id,
                type_id: 999_202,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::MedSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });
    sys.test_with_actor_state_mut_async(move |st| {
        st.pending_cycle_actions.push(PendingCycleAction::SalvageEnd {
            char_id,
            ship_id,
            module_id: burst_id,
            module_type_id: 25861,
            wreck_id: 888_888_888, // non-existent wreck -> deactivates and refunds cap
            repeat: 1,
            effect_name: "salvaging".into(),
            next_cycle_cap_deducted: true,
            deducted_cap_gj: 120.0,
        });
        st.pending_cycle_actions.push(PendingCycleAction::RepeatCycleStart {
            char_id,
            ship_id,
            module_id: ecm_id,
            module_type_id: 999_202, // ECM without target_id -> fails and deactivates
            target_id: None,
            duration_s: 5.0,
            is_overloaded: false,
            effect_name: "targetPassively".into(),
        });
        st.pending_cycle_actions.push(PendingCycleAction::SyncOverloadState {
            char_id: Some(char_id),
            ship_id,
            module_id: ecm_id,
            is_overloaded: true,
        });
    })
    .await;
    execute_pending_cycle_actions(&ctx, sys_id).await;
    let cs_after = sys.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!((cs_after.capacitor - 620.0).abs() < 1e-3, "deducted cap should be refunded");
}

#[tokio::test]
async fn try_handle_mercden_remote_shield_repair_validation_and_remote_assistance_eval() {
    let ctx = make_helper_ctx(|sde| {
        let mt = custom_inv_type(sde, 999_599, 41, 7, &[(54, 10_000.0), (6, 50.0), (68, 1_500.0)]);
        sde.types.insert(999_599, mt);
    });
    let char_id = 93_100_030i64;
    let sys_id = 30_000_142u32;
    let ship_id = 1_000_400_301i64;
    let mod_id = 1_000_400_302i64;
    let den_id = 1_000_400_303i64;

    seed_char_and_ship(&ctx, char_id, 98_000_001, sys_id, ship_id);
    let sys = ctx.systems.get_or_spawn(sys_id);
    let fit = ShipFittingEngine::from_sde(ship_id, 587, &ctx.sde);
    let mod_type = ctx.sde.types.get(&999_599).unwrap().clone();
    let fm = FittedModule {
        item_id: mod_id,
        type_id: 999_599,
        flag_id: 19,
        state: ModuleState::Online,
        charge_type_id: None,
        charge_quantity: 0,
        damage_hp: 0.0,
        max_hp: 40.0,
        dynamic_attribute_overrides: HashMap::new(),
    };

    // 1. Target not locked -> TargetNotLocked
    let err_lock = try_handle_mercden_remote_shield_repair(
        &ctx, &sys, sys_id, char_id, ship_id, mod_id, &fm, &mod_type, &fit, "Activate", den_id,
    )
    .await
    .unwrap_err();
    assert_eq!(err_lock.code, "TargetNotLocked");

    // Spawn ship ball uncloaked, add target lock, then cloak to test Cloaked error
    sys.spawn_ball_with_combat(
        Ball {
            id: ship_id,
            type_id: 587,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1_000_000.0,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
        CombatState {
            is_cloaked: false,
            capacitor: 10.0,
            max_capacitor: 500.0,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    sys.add_target_lock(
        ship_id,
        TargetLock {
            target_id: den_id,
            lock_time_ms: 1_000.0,
            remaining_lock_ms: 0.0,
            locked: true,
            max_range_m: None,
        },
    )
    .await
    .unwrap();
    sys.set_combat_state(
        ship_id,
        CombatState {
            is_cloaked: true,
            capacitor: 10.0,
            max_capacitor: 500.0,
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // 2. Cloaked -> Cloaked
    let err_cloak = try_handle_mercden_remote_shield_repair(
        &ctx, &sys, sys_id, char_id, ship_id, mod_id, &fm, &mod_type, &fit, "Activate", den_id,
    )
    .await
    .unwrap_err();
    assert_eq!(err_cloak.code, "Cloaked");

    // 3. Tethered -> Tethered
    sys.set_combat_state(
        ship_id,
        CombatState {
            is_cloaked: false,
            is_tethered: true,
            capacitor: 10.0,
            max_capacitor: 500.0,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let err_teth = try_handle_mercden_remote_shield_repair(
        &ctx, &sys, sys_id, char_id, ship_id, mod_id, &fm, &mod_type, &fit, "Activate", den_id,
    )
    .await
    .unwrap_err();
    assert_eq!(err_teth.code, "Tethered");

    // 4. Structure at 80km (> 40km range) -> TargetOutOfRange
    sys.set_combat_state(
        ship_id,
        CombatState {
            is_cloaked: false,
            is_tethered: false,
            capacitor: 10.0,
            max_capacitor: 500.0,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            den_id,
            UpwellStructureRecord {
                structure_id: den_id,
                type_id: 85_230,
                owner_corp_id: 98_000_001,
                solar_system_id: sys_id,
                name: "Merc Den".into(),
                state: "ShieldVulnerable".into(),
                position: [80_000.0, 0.0, 0.0],
                quantum_core_installed: true,
                ..Default::default()
            },
        );
    });
    let err_rng = try_handle_mercden_remote_shield_repair(
        &ctx, &sys, sys_id, char_id, ship_id, mod_id, &fm, &mod_type, &fit, "Activate", den_id,
    )
    .await
    .unwrap_err();
    assert_eq!(err_rng.code, "TargetOutOfRange");

    // 5. Move structure within range (5km), but ship only has 10 GJ (< 50 GJ cap_need) -> NotEnoughCapacitor
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.get_mut(&den_id).unwrap().position = [5_000.0, 0.0, 0.0];
    });
    let err_cap = try_handle_mercden_remote_shield_repair(
        &ctx, &sys, sys_id, char_id, ship_id, mod_id, &fm, &mod_type, &fit, "Activate", den_id,
    )
    .await
    .unwrap_err();
    assert_eq!(err_cap.code, "NotEnoughCapacitor");

    // 6. evaluate_module_cycle_aggression_or_assistance with None target and non-combat group returns Ok(())
    assert!(evaluate_module_cycle_aggression_or_assistance(&ctx, &sys, sys_id, char_id, ship_id, 55, None).await.is_ok());
    assert!(evaluate_module_cycle_aggression_or_assistance(&ctx, &sys, sys_id, char_id, ship_id, 46, Some(den_id)).await.is_ok());
}

#[tokio::test]
async fn execute_pending_cycle_actions_list_with_zero_system_skips_ballpark_emits_without_panicking() {
    let ctx = make_helper_ctx(|_| {});
    let attacker_char = 93_100_120i64;
    let victim_char = 93_100_121i64;
    let attacker_ship = 1_000_400_301i64;
    let victim_ship = 1_000_400_302i64;
    seed_char_and_ship(&ctx, attacker_char, 98_000_001, 0, attacker_ship);
    seed_char_and_ship(&ctx, victim_char, 98_000_002, 0, victim_ship);
    ctx.db.with_mut_snapshot(|snap| {
        let tpl = snap.accounts.values().next().cloned().expect("seed account");
        for cid in [attacker_char, victim_char] {
            let mut acc = tpl.clone();
            acc.user_id = cid as u64;
            acc.username = format!("zero_sys_{cid}");
            acc.banned_until_unix = None;
            snap.accounts.insert(acc.username.clone(), acc);
            if let Some(ch) = snap.characters.get_mut(&cid) {
                ch.user_id = cid as u64;
            }
        }
    });
    for cid in [attacker_char, victim_char] {
        ctx.db
            .acquire_online_lock(
                cid as u64,
                cid as u64,
                Some(cid),
                true,
                ctx.now_unix_secs(),
            )
            .unwrap();
    }

    let actions = vec![
        PendingCycleAction::CycleWeaponDamage {
            attacker_char_id: Some(attacker_char),
            attacker_ship_id: attacker_ship,
            attacker_ship_type_id: 587,
            target_id: victim_ship,
            target_char_id: Some(victim_char),
            module_type_id: 484,
            applied_dmg: 42.0,
            notified: false,
        },
        PendingCycleAction::CycleWeaponMiss {
            attacker_char_id: Some(attacker_char),
            attacker_ship_id: attacker_ship,
            target_id: victim_ship,
            target_char_id: Some(victim_char),
            module_type_id: 484,
            notified: false,
        },
        PendingCycleAction::LanceBeamFired {
            attacker_char_id: attacker_char,
            attacker_ship_id: attacker_ship,
            attacker_ship_type_id: 587,
            module_id: 1_000_400_303,
            module_type_id: 41_229,
            hits: vec![(victim_ship, 75.0)],
        },
    ];
    execute_pending_cycle_actions_list(&ctx, 0, actions).await;

    for cid in [attacker_char, victim_char] {
        let ballpark_notes: Vec<_> = ctx
            .drain_notifications_for_char(cid)
            .into_iter()
            .filter(|n| crate::router::notify_registry::is_ballpark_scoped_notification(&n.event))
            .collect();
        assert!(
            ballpark_notes.is_empty(),
            "zero-system pending cycle actions must emit zero ballpark notifications for {cid}: {ballpark_notes:?}"
        );
    }
}

fn assert_sov_rejected_wire_facts<'a>(
    service: &str,
    method: &str,
    char_id: Option<i64>,
    err: &'a eve_proto::BridgeRpcError,
    expected_code: &str,
    expected_key: eve_proto::UserErrorKey,
) -> (&'a eve_proto::RejectionFacts, Vec<(String, eve_proto::PyRep)>) {
    assert_eq!(err.code, expected_code, "{service}.{method} code mismatch");
    let mapping = err.to_client_error_mapped(service, method);
    assert!(
        !mapping.used_unmapped_custom_info_fallback,
        "{service}.{method} ({}) must not fall back to unmapped CustomInfo",
        err.code
    );
    let fr = crate::flight_recorder::FlightRecorder::new();
    let (wire_err, used_fb) = crate::router::rpc_fault_policy::map_call_req_error_with_telemetry(
        &fr, char_id, service, method, err,
    );
    assert!(
        !used_fb,
        "{service}.{method} ({}) telemetry must not record unmapped CustomInfo fallback",
        err.code
    );
    assert_eq!(fr.unmapped_custom_info_fallback_total(), 0);
    assert_eq!(wire_err, mapping.client_error);
    match mapping.client_error {
        eve_proto::ClientError::Rejected { key, args, .. } => {
            assert_eq!(key, expected_key, "{service}.{method} UserErrorKey mismatch");
            let facts = err
                .rejection_facts()
                .expect("migrated error must carry RejectionFacts");
            (facts, args)
        }
        other => panic!(
            "{service}.{method} expected ClientError::Rejected({expected_key:?}), got {other:?}"
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn assert_sov_ship_not_in_space(
    service: &str,
    method: &str,
    char_id: Option<i64>,
    err: &eve_proto::BridgeRpcError,
    expected_ship_id: i64,
    expected_char_id: Option<i64>,
    expected_sys_id: Option<u32>,
    expected_action: &str,
) {
    let (facts, _) = assert_sov_rejected_wire_facts(
        service,
        method,
        char_id,
        err,
        "ShipNotInSpace",
        eve_proto::UserErrorKey::CantShipNotPresent,
    );
    assert_eq!(
        facts,
        &eve_proto::RejectionFacts::ShipNotInSpace {
            ship_id: expected_ship_id,
            char_id: expected_char_id,
            solar_system_id: expected_sys_id,
            action: expected_action.into(),
        }
    );
}

#[tokio::test]
async fn sov_mercden_skyhook_and_hub_ship_not_in_space_emit_typed_facts() {
    use crate::services::account_services::account_services_tests::{auth_session, test_ctx};
    use crate::services::{sov_gameplay, sov_services};
    use eve_db::CorporationRecord;
    use eve_proto::PyRep;
    use eve_sde::{CelestialInfo, SolarSystem};
    use std::sync::Arc;

    let mut ctx = test_ctx();
    let uid = 92_101_u64;
    let char_id = 92_101_001_i64;
    let corp_id = 98_201_011_i64;
    let station_id = 60_003_760_i64;
    let ship_id = 1_921_000_100_i64;
    let null_sys_id = if let Some(sys_id) = ctx
        .sde
        .solar_systems
        .values()
        .find(|s| sov_gameplay::is_claimable_nullsec_system(&ctx.sde, s.solar_system_id))
        .map(|s| s.solar_system_id)
    {
        sys_id
    } else {
        let sys_id = 30_092_101_u32;
        Arc::make_mut(&mut ctx.sde).solar_systems.insert(
            sys_id,
            SolarSystem {
                solar_system_id: sys_id,
                constellation_id: 20_992_101,
                region_id: 10_992_101,
                name: "NullsecTest".into(),
                security_status: -0.5,
                radius: 1e12,
                galactic_pos_ly: [0.0; 3],
                planet_ids: vec![],
                stations: vec![],
                wormhole_class_id: None,
            },
        );
        sys_id
    };

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = uid;
        ch.corporation_id = corp_id;
        ch.solar_system_id = null_sys_id;
        ch.station_id = Some(station_id);
        ch.structure_id = None;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
    });

    let mut docked_sess = auth_session(uid, char_id, corp_id, null_sys_id);
    docked_sess.station_id = Some(station_id);
    docked_sess.ship_id = Some(ship_id);

    let mut space_sess = auth_session(uid, char_id, corp_id, null_sys_id);
    space_sess.ship_id = Some(ship_id);

    // Mercenary Den shield repair when ship ball is absent from Ballpark
    let repair_err = sov_gameplay::apply_mercenary_den_shield_repair(
        &ctx,
        null_sys_id,
        ship_id,
        1_921_000_300,
        250.0,
    )
    .await
    .expect_err("shield repair without ship ball must fail with ShipNotInSpace");
    assert_sov_ship_not_in_space(
        "dogmaIM",
        "Activate",
        Some(char_id),
        &repair_err,
        ship_id,
        None,
        Some(null_sys_id),
        "mercenary_den_shield_repair",
    );

    let merc_dock_err = sov_gameplay::handle_anchor_mercenary_den_rpc(&ctx, &mut docked_sess, &[])
        .await
        .expect_err("docked Mercenary Den anchor must fail");
    assert_sov_ship_not_in_space(
        "structureDeployment",
        "Anchor",
        Some(char_id),
        &merc_dock_err,
        ship_id,
        Some(char_id),
        Some(null_sys_id),
        "anchor_mercenary_den",
    );

    let merc_space_err = sov_gameplay::handle_anchor_mercenary_den_rpc(&ctx, &mut space_sess, &[])
        .await
        .expect_err("unspawned Mercenary Den anchor must fail");
    assert_sov_ship_not_in_space(
        "structureDeployment",
        "Anchor",
        Some(char_id),
        &merc_space_err,
        ship_id,
        Some(char_id),
        Some(null_sys_id),
        "anchor_mercenary_den",
    );

    let merc_comp_err = sov_gameplay::handle_mercden_component_call(
        &ctx,
        &space_sess,
        null_sys_id,
        char_id,
        ship_id,
        1_921_000_301,
        "mercenaryDen",
        "extract_infomorphs",
        &[],
    )
    .await
    .expect_err("unspawned mercden component call must fail");
    assert_sov_ship_not_in_space(
        "beyonce",
        "CallComponentFromClient",
        Some(char_id),
        &merc_comp_err,
        ship_id,
        Some(char_id),
        Some(null_sys_id),
        "mercden_component_call",
    );

    let hub_err = sov_gameplay::handle_anchor_sov_hub_rpc(&ctx, &mut space_sess, &[])
        .await
        .expect_err("unspawned Sov Hub anchor must fail");
    assert_sov_ship_not_in_space(
        "structureDeployment",
        "Anchor",
        Some(char_id),
        &hub_err,
        ship_id,
        Some(char_id),
        Some(null_sys_id),
        "anchor_sov_hub",
    );

    let sky_dock_err = sov_gameplay::handle_anchor_skyhook_rpc(&ctx, &mut docked_sess, &[])
        .await
        .expect_err("docked Skyhook anchor must fail");
    assert_sov_ship_not_in_space(
        "structureDeployment",
        "Anchor",
        Some(char_id),
        &sky_dock_err,
        ship_id,
        Some(char_id),
        Some(null_sys_id),
        "anchor_skyhook",
    );

    let mut no_ship_sess = auth_session(uid, char_id, corp_id, null_sys_id);
    no_ship_sess.ship_id = None;
    let sky_noship_err = sov_gameplay::handle_anchor_skyhook_rpc(&ctx, &mut no_ship_sess, &[])
        .await
        .expect_err("Skyhook anchor without active ship must fail");
    assert_sov_ship_not_in_space(
        "structureDeployment",
        "Anchor",
        Some(char_id),
        &sky_noship_err,
        0,
        Some(char_id),
        Some(null_sys_id),
        "anchor_skyhook",
    );

    let planet_id = 40_992_101_i64;
    if !ctx.sde.celestials_in_system(null_sys_id).iter().any(|c| c.group_id == 7) {
        let reg = Arc::make_mut(&mut ctx.sde);
        Arc::make_mut(&mut reg.celestials_by_system)
            .entry(null_sys_id)
            .or_default()
            .push(CelestialInfo {
                celestial_id: planet_id,
                solar_system_id: null_sys_id,
                type_id: 11,
                group_id: 7,
                name: "SkyhookPlanet".into(),
                radius: 1_000_000.0,
                position: DVec3::ZERO,
                orbit_id: None,
                orbit_index: Some(1),
                celestial_index: Some(1),
            });
        Arc::make_mut(&mut reg.celestial_system_by_id).insert(planet_id, null_sys_id);
    }
    let test_planet_id = ctx
        .sde
        .celestials_in_system(null_sys_id)
        .into_iter()
        .find(|c| c.group_id == 7)
        .expect("planet")
        .celestial_id;
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.insert(corp_id, {
            let mut c = CorporationRecord::default();
            c.corporation_id = corp_id;
            c.name = "SovCorp".into();
            c.ticker = "SOV".into();
            c.ceo_id = char_id;
            c
        });
    });

    let sky_ball_err = sov_gameplay::handle_anchor_skyhook_rpc(
        &ctx,
        &mut space_sess,
        &[
            PyRep::Integer(sov_services::TYPE_ORBITAL_SKYHOOK as i64),
            PyRep::Integer(test_planet_id),
        ],
    )
    .await
    .expect_err("Skyhook anchor without spawned ship must fail");
    assert_sov_ship_not_in_space(
        "structureDeployment",
        "Anchor",
        Some(char_id),
        &sky_ball_err,
        ship_id,
        Some(char_id),
        Some(null_sys_id),
        "anchor_skyhook",
    );

    let sky_comp_err = sov_gameplay::handle_skyhook_component_call(
        &ctx,
        &space_sess,
        null_sys_id,
        char_id,
        ship_id,
        1_921_000_302,
        "orbitalSkyhook",
        "status",
        &[],
    )
    .await
    .expect_err("unspawned skyhook component call must fail");
    assert_sov_ship_not_in_space(
        "beyonce",
        "CallComponentFromClient",
        Some(char_id),
        &sky_comp_err,
        ship_id,
        Some(char_id),
        Some(null_sys_id),
        "skyhook_component_call",
    );
}

#[test]
fn sov_clone_jump_reset_role_gate_emits_typed_facts() {
    use crate::services::account_services::account_services_tests::{auth_session, test_ctx};
    use crate::services::sov_services;
    use eve_machonet::service_roles;
    use eve_proto::{RejectionFacts, UserErrorKey};

    let ctx = test_ctx();
    let uid = 92_501_u64;
    let char_id = 92_501_001_i64;
    let corp_id = 98_201_051_i64;
    let sys_id = 30_000_142_u32;

    let mut session = auth_session(uid, char_id, corp_id, sys_id);
    session.role = service_roles::ROLE_PLAYER_DEFAULT;
    ctx.sync_session(&mut session);

    let clone_err = sov_services::handle_reset_last_clone_jump_time(&ctx, &session)
        .expect_err("non-GM ResetLastCloneJumpTime must fail");
    let (facts, _) = assert_sov_rejected_wire_facts(
        "jumpCloneSvc",
        "ResetLastCloneJumpTime",
        Some(char_id),
        &clone_err,
        "GMRoleRequired",
        UserErrorKey::InsufficientRoles,
    );
    assert_eq!(
        facts,
        &RejectionFacts::InsufficientRole {
            required_role_mask: service_roles::ROLE_GM_MASK,
            actual_role_mask: session.role,
            action: "jumpCloneSvc.ResetLastCloneJumpTime".into(),
        }
    );
}

