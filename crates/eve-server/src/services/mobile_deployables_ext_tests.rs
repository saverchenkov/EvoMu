#![forbid(unsafe_code)]

use super::*;
use crate::services::account_services::account_services_tests::{auth_session, test_ctx};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mobile_deployables_ext_restrictions_and_helpers_mutations() {
    assert!(is_single_use_deployable(GROUP_MOBILE_MICRO_JUMP_UNIT));
    assert!(is_single_use_deployable(GROUP_MOBILE_CYNO_BEACON));
    assert!(is_single_use_deployable(GROUP_MOBILE_SCAN_INHIBITOR));
    assert!(is_single_use_deployable(GROUP_MOBILE_OBSERVATORY));
    assert!(is_single_use_deployable(GROUP_MOBILE_CYNO_INHIBITOR));
    assert!(!is_single_use_deployable(GROUP_MOBILE_DEPOT));

    assert_eq!(total_lifetime_secs(0, GROUP_MOBILE_DEPOT, 60), DEPOT_LIFETIME_SECS);
    assert_eq!(total_lifetime_secs(0, GROUP_MOBILE_TRACTOR, 10), MTU_LIFETIME_SECS);
    assert_eq!(
        total_lifetime_secs(0, GROUP_MOBILE_MICRO_JUMP_UNIT, 60),
        60 + MMJU_LIFETIME_SECS
    );
    assert_eq!(
        total_lifetime_secs(TYPE_COVERT_MOBILE_CYNO_BEACON, GROUP_MOBILE_CYNO_BEACON, 60),
        60 + COVERT_CYNO_BEACON_DURATION_SECS
    );
    assert_eq!(
        total_lifetime_secs(0, GROUP_MOBILE_CYNO_BEACON, 60),
        60 + CYNO_BEACON_DURATION_SECS
    );
    assert_eq!(
        total_lifetime_secs(TYPE_MOBILE_OBSERVATORY, GROUP_MOBILE_OBSERVATORY, 600),
        600 + OBSERVATORY_ACTIVE_SECS
    );
    assert_eq!(
        total_lifetime_secs(TYPE_MOBILE_SCAN_INHIBITOR, GROUP_MOBILE_SCAN_INHIBITOR, 60),
        60 + SCAN_INHIBITOR_ACTIVE_SECS
    );
    assert_eq!(total_lifetime_secs(0, GROUP_MOBILE_CYNO_INHIBITOR, 60), 3_600);
    assert_eq!(total_lifetime_secs(0, GROUP_MOBILE_SIPHON, 60), SIPHON_LIFETIME_SECS);

    let ctx = test_ctx();
    assert!(default_deploy_delay_secs(&ctx.sde, TYPE_MOBILE_OBSERVATORY, GROUP_MOBILE_OBSERVATORY) > 0.0);
    assert_eq!(default_deploy_delay_secs(&ctx.sde, 999_999_999, GROUP_MOBILE_TRACTOR), 10.0);

    let mut sess = auth_session(1, 90_000_001, 98_000_001, 30_000_142);
    let pos = DVec3::new(1.0e10, 1.0e10, 1.0e10);

    // Cyno beacon without fleet fails MustBeInFleet
    let err = validate_ext_deployment_restrictions(
        &ctx,
        &sess,
        1,
        TYPE_COVERT_MOBILE_CYNO_BEACON,
        GROUP_MOBILE_CYNO_BEACON,
        30000142,
        pos,
    )
    .unwrap_err();
    assert_eq!(err.code, "MustBeInFleet");

    // In fleet, cyno beacon in highsec fails CannotLightCynoInSystem
    sess.fleet_id = Some(5001);
    let err_hs = validate_ext_deployment_restrictions(
        &ctx,
        &sess,
        1,
        TYPE_COVERT_MOBILE_CYNO_BEACON,
        GROUP_MOBILE_CYNO_BEACON,
        30000142,
        pos,
    )
    .unwrap_err();
    assert_eq!(err_hs.code, "CannotLightCynoInSystem");

    // Observatory restrictions
    assert_eq!(
        validate_ext_deployment_restrictions(
            &ctx,
            &sess,
            1,
            TYPE_MOBILE_OBSERVATORY,
            GROUP_MOBILE_OBSERVATORY,
            30_100_000,
            pos
        )
        .unwrap_err()
        .code,
        "CantAnchorInZarzakh"
    );
    assert_eq!(
        validate_ext_deployment_restrictions(
            &ctx,
            &sess,
            1,
            TYPE_MOBILE_OBSERVATORY,
            GROUP_MOBILE_OBSERVATORY,
            31_000_001,
            pos
        )
        .unwrap_err()
        .code,
        "CannotDeployInWormhole"
    );
    assert_eq!(
        validate_ext_deployment_restrictions(
            &ctx,
            &sess,
            1,
            TYPE_MOBILE_OBSERVATORY,
            GROUP_MOBILE_OBSERVATORY,
            30000142,
            pos
        )
        .unwrap_err()
        .code,
        "CannotDeployInHighSec"
    );

    // Scan inhibitor far from gates/stations in Jita succeeds
    assert!(validate_ext_deployment_restrictions(
        &ctx,
        &sess,
        1,
        TYPE_MOBILE_SCAN_INHIBITOR,
        GROUP_MOBILE_SCAN_INHIBITOR,
        30000142,
        pos,
    )
    .is_ok());

    // Siphon in highsec fails
    assert_eq!(
        validate_ext_deployment_restrictions(
            &ctx,
            &sess,
            1,
            33475,
            GROUP_MOBILE_SIPHON,
            30000142,
            pos
        )
        .unwrap_err()
        .code,
        "CantAnchorInHighSec"
    );

    // Cloak tracking & scan inhibitor position check
    record_ship_cloak_activated(&ctx, 555_001);
    assert!(read_deployable_state(&ctx).cloak_activated_unix.contains_key(&555_001));
    clear_ship_cloak_activated(&ctx, 555_001);
    assert!(!read_deployable_state(&ctx).cloak_activated_unix.contains_key(&555_001));

    let inhibs = vec![(100, DVec3::ZERO)];
    assert!(is_pos_scan_inhibited(&inhibs, DVec3::new(10_000.0, 0.0, 0.0)));
    assert!(!is_pos_scan_inhibited(&inhibs, DVec3::new(50_000.0, 0.0, 0.0)));

    assert!(active_scan_inhibitor_positions(&ctx, 30000142).is_empty());

    let mmju_err = handle_mmju_activate(&ctx, &sess, 90_000_001, 1, 30000142, 999_999)
        .await
        .unwrap_err();
    assert_eq!(mmju_err.code, "ItemNotFound");

    step_system_deployables_sync(&ctx, 30000142);
    sync_system_deployables(&ctx, 30000142).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn indexed_ext_deployables_and_observatory_character_lookup() {
    let ctx = test_ctx();
    let ls_sys = ctx
        .sde
        .solar_systems
        .values()
        .find(|s| {
            s.security_status > 0.1
                && s.security_status < 0.4
                && (30_000_000..31_000_000).contains(&s.solar_system_id)
                && s.region_id != 10_000_070
        })
        .map(|s| s.solar_system_id)
        .unwrap_or(30_002_537);
    let char_id = 90_000_001_i64;
    let other_char_id = 90_000_002_i64;
    let ship_id = 960_100_001_i64;
    let other_ship_id = 960_100_002_i64;
    let cloak_mod_id = 960_100_003_i64;
    let obs_id = 960_100_004_i64;
    let siphon_id = 960_100_005_i64;
    let pos_tower_id = 960_100_006_i64;
    let raw_mat_id = 960_100_007_i64;
    let existing_inhib_id = 960_100_008_i64;
    let now = ctx.now_unix();
    let origin = DVec3::new(2.0e10, 0.0, 0.0);

    let cloak_tid = ctx
        .sde
        .types
        .iter()
        .find(|(_, t)| t.group_id == 330)
        .map(|(&id, _)| id)
        .unwrap_or(11578);
    let pos_tid = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 365)
        .map(|t| t.type_id)
        .unwrap_or(12235);
    let raw_mat_tid = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 427 && t.volume > 0.0)
        .map(|t| t.type_id)
        .unwrap_or(16633);
    let siphon_tid = ctx
        .sde
        .types
        .values()
        .find(|t| {
            t.group_id == GROUP_MOBILE_SIPHON
                && t.capacity > 0.0
                && t.default_attributes.get(&1928).copied().unwrap_or(0.0) > 0.0
        })
        .map(|t| t.type_id)
        .unwrap_or(33477);

    let sess = auth_session(1, char_id, 98_000_001, ls_sys);
    // Without any nearby POS tower in `ls_sys`, siphon restriction fails `NoSiphonTargetInRange`.
    assert_eq!(
        validate_ext_deployment_restrictions(
            &ctx,
            &sess,
            960_100_998,
            siphon_tid,
            GROUP_MOBILE_SIPHON,
            ls_sys,
            origin,
        )
        .unwrap_err()
        .code,
        "NoSiphonTargetInRange"
    );

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = ls_sys;
            ch.station_id = None;
            ch.active_ship_id = ship_id;
        }
        if let Some(ch2) = snap.characters.get_mut(&other_char_id) {
            ch2.active_ship_id = other_ship_id;
        }

        // Background items in other systems & unrelated ship fittings must not affect queries.
        for idx in 0..400_i64 {
            snap.items.insert(
                960_500_000 + idx,
                InventoryItemRecord {
                    item_id: 960_500_000 + idx,
                    type_id: 34,
                    owner_id: other_char_id,
                    location_id: if idx % 2 == 0 { (ls_sys as i64) + 1 } else { other_ship_id },
                    flag: InventoryFlag::None,
                    quantity: 5,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }

        for (iid, tid, owner, loc, flag, qty, singleton) in [
            (ship_id, 600_u32, char_id, ls_sys as i64, InventoryFlag::None, 1, true),
            (cloak_mod_id, cloak_tid, char_id, ship_id, InventoryFlag::HiSlot0, 1, true),
            (obs_id, TYPE_MOBILE_OBSERVATORY, char_id, ls_sys as i64, InventoryFlag::None, 1, true),
            (siphon_id, siphon_tid, char_id, ls_sys as i64, InventoryFlag::None, 1, true),
            (pos_tower_id, pos_tid, char_id, ls_sys as i64, InventoryFlag::None, 1, true),
            (raw_mat_id, raw_mat_tid, char_id, pos_tower_id, InventoryFlag::None, 500, false),
            (existing_inhib_id, TYPE_MOBILE_SCAN_INHIBITOR, other_char_id, ls_sys as i64, InventoryFlag::None, 1, true),
        ] {
            snap.items.insert(
                iid,
                InventoryItemRecord {
                    item_id: iid,
                    type_id: tid,
                    owner_id: owner,
                    location_id: loc,
                    flag,
                    quantity: qty,
                    singleton,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        snap.item_positions.insert(obs_id, origin.to_array());
        snap.item_positions.insert(siphon_id, origin.to_array());
        snap.item_positions.insert(pos_tower_id, (origin + DVec3::new(1_000.0, 0.0, 0.0)).to_array());
        snap.item_positions.insert(existing_inhib_id, (origin + DVec3::new(10_000.0, 0.0, 0.0)).to_array());
    });

    write_deployable_state(&ctx, |st| {
        for (id, tid, gid, a_start, a_dur) in [
            (obs_id, TYPE_MOBILE_OBSERVATORY, GROUP_MOBILE_OBSERVATORY, now - 1_200, 600),
            (siphon_id, siphon_tid, GROUP_MOBILE_SIPHON, now - 7_200, 60),
        ] {
            st.deployables.insert(
                id,
                MobileDeployableRecord {
                    item_id: id,
                    type_id: tid,
                    group_id: gid,
                    owner_id: char_id,
                    solar_system_id: ls_sys,
                    anchor_start_unix: a_start,
                    anchor_duration_secs: a_dur,
                    anchor_completed: true,
                    is_unanchored: false,
                    expires_at_unix: now + 36_000,
                    last_interaction_unix: a_start,
                    reinforced_until_unix: None,
                    last_ping_unix: None,
                    position: origin.to_array(),
                    deployed_fleet_id: None,
                },
            );
        }
    });

    // Nearby POS tower enables Siphon deployment; nearby Scan Inhibitor blocks another Scan Inhibitor.
    assert!(validate_ext_deployment_restrictions(
        &ctx,
        &sess,
        960_100_998,
        siphon_tid,
        GROUP_MOBILE_SIPHON,
        ls_sys,
        origin,
    )
    .is_ok());
    assert_eq!(
        validate_ext_deployment_restrictions(
            &ctx,
            &sess,
            960_100_999,
            TYPE_MOBILE_SCAN_INHIBITOR,
            GROUP_MOBILE_SCAN_INHIBITOR,
            ls_sys,
            origin + DVec3::new(15_000.0, 0.0, 0.0),
        )
        .unwrap_err()
        .code,
        "DeploymentTooCloseToSameType"
    );

    let _ = ctx.db.acquire_online_lock(1, 9_899, Some(char_id), true, now);
    let _ = ctx.drain_notifications_for_char(char_id);

    let mut bp = eve_destiny::Ballpark::new(ls_sys);
    let mut cloaked_cs = eve_destiny::CombatState::new();
    cloaked_cs.is_cloaked = true;
    cloaked_cs.cloak_stabilization_remaining_s = 0.0;
    bp.add_ball(eve_destiny::Ball {
        id: ship_id,
        type_id: 600,
        position: origin,
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 2.0,
        mass: 1.0e7,
        radius: 50.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    });
    bp.combat_states.insert(ship_id, cloaked_cs);
    bp.ball_slim_meta.insert(
        ship_id,
        eve_destiny::SlimItemMeta {
            owner_id: char_id,
            char_id: Some(char_id),
            is_cloaked: true,
            ..Default::default()
        },
    );

    // Deterministic RNG (`seed=3` rolls 0.113 < 0.40 on ping 1) + `active_module_cycles = None`
    // exercises `character_by_active_ship` + `items_in_location(ship_id)` fallback cloak lookup,
    // plus indexed Siphon steal into `siphon_id`.
    let rng = MechanicRng::seeded(3);
    step_ext_deployables_in_actor(
        &mut bp,
        None,
        None,
        &ctx.sde,
        &ctx.db,
        Some(&rng),
        ls_sys,
        now,
    );
    flush_deployable_side_effects(&ctx);

    assert!(!bp.combat_states[&ship_id].is_cloaked);
    let notifs = ctx.drain_notifications_for_char(char_id);
    assert!(notifs
        .iter()
        .any(|n| n.event == "OnCloakModuleForceDeactivated"));

    ctx.db.with_snapshot(|snap| {
        assert!(snap.items[&raw_mat_id].quantity < 500);
        let stolen_qty: i32 = snap
            .items
            .items_in_location(siphon_id)
            .filter(|i| i.type_id == raw_mat_tid)
            .map(|i| i.quantity)
            .sum();
        assert!(stolen_qty > 0);
        snap.items.assert_indexes_consistent();
        snap.characters.assert_indexes_consistent();
    });
}

#[cfg(test)]
#[path = "mobile_deployables_ext_extra_unit_tests.rs"]
mod extra_unit_tests;

