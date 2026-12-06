//! Behavioral edge-case unit tests for `sp6_lifecycle::disconnect_hold`.

#![forbid(unsafe_code)]

use super::*;
use crate::services::tactical_modules::tactical_test_helpers::{
    clear_lance_caster_lock, set_lance_caster_lock_until,
};
use crate::system_actor::ActiveModuleCycle;
use eve_db::{InventoryFlag, InventoryItemRecord, WorldRepository};
use eve_destiny::{Ball, MovementMode, TargetLock, WarpPhase};
use eve_sde::{DogmaAttributeType, InvType, SdeRegistry};
use glam::DVec3;
use std::collections::HashMap;
use std::sync::Arc;

fn make_sde_with_siege() -> SdeRegistry {
    let mut sde = SdeRegistry::default();
    sde.attributes.insert(
        851,
        DogmaAttributeType {
            attribute_id: 851,
            name: "siegeModeWarpStatus".into(),
            default_value: 0.0,
            high_is_good: false,
            stackable: false,
            published: true,
        },
    );
    let mut attrs = HashMap::new();
    attrs.insert(851, 1.0);
    sde.types.insert(
        20_280,
        InvType {
            type_id: 20_280,
            group_id: 515,
            category_id: 7,
            name: "Siege Module I".into(),
            mass: 100.0,
            volume: 100.0,
            capacity: 0.0,
            radius: 1.0,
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
            effect_ids: vec![12],
            default_attributes: attrs,
        },
    );
    let mut ship_attrs = HashMap::new();
    ship_attrs.insert(eve_sde::attr_ids::HI_SLOTS, 4.0);
    ship_attrs.insert(eve_sde::attr_ids::MED_SLOTS, 4.0);
    ship_attrs.insert(eve_sde::attr_ids::LOW_SLOTS, 4.0);
    ship_attrs.insert(eve_sde::attr_ids::CPU_OUTPUT, 200.0);
    ship_attrs.insert(eve_sde::attr_ids::POWER_OUTPUT, 100.0);
    for (type_id, group_id, category_id, name, default_attributes) in [
        (587_u32, 25_u32, 6_u32, "Rifter", ship_attrs),
        (28_352_u32, 883_u32, 6_u32, "Rorqual", HashMap::new()),
        (23_735_u32, 815_u32, 7_u32, "Clone Vat Bay I", HashMap::new()),
    ] {
        sde.types.insert(
            type_id,
            InvType {
                type_id,
                group_id,
                category_id,
                name: name.into(),
                mass: 100.0,
                volume: 100.0,
                capacity: 0.0,
                radius: 1.0,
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
                default_attributes,
            },
        );
    }
    sde
}

fn test_ctx() -> ServerContext {
    ServerContext::with_sde_and_repository(
        Arc::new(make_sde_with_siege()),
        Arc::new(WorldRepository::with_demo_seed()),
    )
    .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emergency_warp_blocking_tactical_engagement_and_hold_timers_cover_all_sources() {
    let ctx = test_ctx();
    let now = ctx.now_unix_secs();
    let sys_id = 30_000_142_u32;
    let sys = ctx.systems.get_or_spawn(sys_id);
    let ship_id = 700_001_i64;

    // 1. Clean ship: unblocked, no tactical engagement, hold_until == 0
    assert!(!is_disconnect_emergency_warp_blocked(&ctx, &sys, ship_id));
    assert!(!has_tactical_engagement_on_disconnect(&ctx, ship_id));
    assert_eq!(compute_disconnect_hold_until_unix(&ctx, sys_id, ship_id, now), 0);

    // 2. Active immobilizing module via SystemHandle::add_module_cycle updates SystemView and blocks emergency warp
    sys.add_module_cycle(ActiveModuleCycle {
        ship_id,
        module_id: 9001,
        module_type_id: 20_280,
        owner_char_id: None,
        effect_name: "siege".into(),
        target_id: None,
        repeat: 0,
        duration_s: 300.0,
        elapsed_s: 10.0,
        cap_need_per_cycle: 0.0,
        speed_boost_factor: 1.0,
        linked_turrets: Vec::new(),
        ammo_type_id: None,
        damage_vector: Default::default(),
        cap_drain_target: 0.0,
        cap_transfer_target: 0.0,
        nosferatu_blood_raider_override: false,
        shield_boost_amount: 0.0,
        armor_repair_amount: 0.0,
        hull_repair_amount: 0.0,
        remote_shield_amount: 0.0,
        remote_armor_amount: 0.0,
        remote_hull_amount: 0.0,
        remote_cap_amount: 0.0,
        remote_optimal: 0.0,
        remote_falloff: 0.0,
        mutadaptive_spool_step: 0.0,
        mutadaptive_spool_max: 0.0,
        current_spool_cycles: 0,
        cap_booster_inject_amount: 0.0,
        is_asb: false,
        asb_fallback_cap_need: 0.0,
        is_aar: false,
        aar_paste_rate: 0,
        aar_base_armor_repair: 0.0,
        is_rah: false,
        rah_shift_amount: 0.0,
        is_adc: false,
        ehe_hull_resists: None,
        target_velocity_multiplier: None,
        immobilize_self: true,
        self_disallow_assistance: false,
        self_ewar_immune: false,
        self_disable_mwd_mjd: false,
        self_mass_multiplier: None,
        is_auto_targeter: false,
        auto_target_max_range: 0.0,
        auto_target_max_locks: 0,
        auto_target_scan_res: 0.0,
        crystal_volatility_chance: 0.0,
        crystal_volatility_damage: 0.0,
        is_overloaded: false,
        pending_overloaded: None,
        rack_idx: 0,
        heat_damage_per_cycle: 0.0,
        reactivation_delay_s: 0.0,
        is_mwd_or_mjd: false,
        warp_scramble_points: 0,
        disables_target_mwd_mjd: false,
        warp_core_stab_bonus: 0,
        hic_bubble_radius_m: None,
        hic_velocity_multiplier: None,
        hic_sig_multiplier: None,
        hic_mass_addition: None,
        mjd_jump_distance_m: None,
        mjfg_field_params: None,
        grants_interdiction_nullification: false,
        effective_max_capacitor: None,
        max_effective_range_m: None,
        lance_beam_dir: None,
        grappler_optimal_m: 0.0,
        grappler_falloff_m: 0.0,
        grappler_speed_factor_pct: 0.0,
        started_at_unix: now,
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(is_disconnect_emergency_warp_blocked(&ctx, &sys, ship_id));
    let _ = sys.remove_module_cycle(ship_id, 9001).await.unwrap();

    // 3. Lance caster lock triggers nav lock & compute_disconnect_hold_until_unix
    set_lance_caster_lock_until(&ctx, ship_id, now + 240);
    assert!(is_disconnect_emergency_warp_blocked(&ctx, &sys, ship_id));
    assert!(has_tactical_engagement_on_disconnect(&ctx, ship_id));
    assert!(compute_disconnect_hold_until_unix(&ctx, sys_id, ship_id, now) >= now + 240);
    clear_lance_caster_lock(&ctx, ship_id);

    // 4. Active Clone Vat Bay cycle on a Rorqual (`28_352`, group `883`) blocks warp & adds NPC_TIMER_SECS hold
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 28_352,
                owner_id: 1,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            700_009,
            InventoryItemRecord {
                item_id: 700_009,
                type_id: 23_735,
                owner_id: 1,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(700_009, true);
        snap.module_active_states.insert(700_009);
        snap.cluster_and_runtime
            .clone_vat_bay_state
            .active_by_ship
            .insert(ship_id, (700_009, now + 300));
    });
    assert!(is_disconnect_emergency_warp_blocked(&ctx, &sys, ship_id));
    assert!(has_tactical_engagement_on_disconnect(&ctx, ship_id));
    assert_eq!(
        compute_disconnect_hold_until_unix(&ctx, sys_id, ship_id, now),
        now + NPC_TIMER_SECS
    );
    assert_eq!(
        compute_disconnect_hold_until_unix(&ctx, sys_id, ship_id, now + 300),
        0
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.module_active_states.remove(&700_009);
        snap.cluster_and_runtime
            .clone_vat_bay_state
            .active_by_ship
            .remove(&ship_id);
    });
    assert!(!is_disconnect_emergency_warp_blocked(&ctx, &sys, ship_id));

    // 5. Fitted active siege module in snap.module_active_states triggers immobilizing check
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            700_010,
            InventoryItemRecord {
                item_id: 700_010,
                type_id: 20_280,
                owner_id: 1,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_active_states.insert(700_010);
    });
    assert!(is_disconnect_emergency_warp_blocked(&ctx, &sys, ship_id));
    assert!(has_tactical_engagement_on_disconnect(&ctx, ship_id));
    assert_eq!(
        compute_disconnect_hold_until_unix(&ctx, sys_id, ship_id, now),
        now + NPC_TIMER_SECS
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn collect_expired_and_finalize_disconnected_ships_handle_filtering_extension_and_cleanup() {
    let ctx = test_ctx();
    let now = ctx.now_unix_secs();
    let sys_id = 30_000_142_u32;
    let sys = ctx.systems.get_or_spawn(sys_id);

    // Empty returns empty
    assert!(collect_expired_disconnected_ships(&ctx, now).is_empty());

    let c_warping = 92_000_001_i64;
    let c_stationary = 92_000_002_i64;
    let c_held = 92_000_003_i64;
    let c_already_removed = 92_000_004_i64;

    let sh_warping = 710_001_i64;
    let sh_stationary = 710_002_i64;
    let sh_held = 710_003_i64;

    ctx.db.with_mut_snapshot(|snap| {
        for (cid, sh) in [
            (c_warping, sh_warping),
            (c_stationary, sh_stationary),
            (c_held, sh_held),
            (c_already_removed, 710_004),
        ] {
            let tid = if sh == sh_held { 28_352 } else { 587 };
            snap.characters.insert(
                cid,
                eve_db::CharacterRecord {
                    character_id: cid,
                    user_id: cid as u64,
                    name: format!("DiscTestPilot_{cid}"),
                    corporation_id: 1_000_125,
                    active_ship_id: sh,
                    solar_system_id: sys_id,
                    station_id: None,
                    structure_id: None,
                    ..Default::default()
                },
            );
            snap.items.insert(
                sh,
                InventoryItemRecord {
                    item_id: sh,
                    type_id: tid,
                    owner_id: cid,
                    location_id: i64::from(sys_id),
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        snap.sp6_lifecycle.disconnected_ships.insert(
            c_warping,
            DisconnectedShipEntry {
                char_id: c_warping,
                ship_id: sh_warping,
                ship_type_id: 587,
                solar_system_id: sys_id,
                disconnected_at_unix: now - 100,
                remove_at_unix: now - 10,
                emergency_warp_dest: Some([1e9, 0.0, 0.0]),
                last_position: [0.0, 0.0, 0.0],
                last_velocity: [0.0, 0.0, 0.0],
                removed_from_space: false,
                pre_warp_position: Some([0.0, 0.0, 0.0]),
            },
        );
        snap.sp6_lifecycle.disconnected_ships.insert(
            c_stationary,
            DisconnectedShipEntry {
                char_id: c_stationary,
                ship_id: sh_stationary,
                ship_type_id: 587,
                solar_system_id: sys_id,
                disconnected_at_unix: now - 100,
                remove_at_unix: now - 10,
                emergency_warp_dest: None,
                last_position: [100.0, 200.0, 300.0],
                last_velocity: [0.0, 0.0, 0.0],
                removed_from_space: false,
                pre_warp_position: None,
            },
        );
        snap.sp6_lifecycle.disconnected_ships.insert(
            c_held,
            DisconnectedShipEntry {
                char_id: c_held,
                ship_id: sh_held,
                ship_type_id: 28_352,
                solar_system_id: sys_id,
                disconnected_at_unix: now - 100,
                remove_at_unix: now - 5,
                emergency_warp_dest: None,
                last_position: [50.0, 60.0, 70.0],
                last_velocity: [0.0, 0.0, 0.0],
                removed_from_space: false,
                pre_warp_position: None,
            },
        );
        snap.sp6_lifecycle.disconnected_ships.insert(
            c_already_removed,
            DisconnectedShipEntry {
                char_id: c_already_removed,
                ship_id: 710_004,
                ship_type_id: 587,
                solar_system_id: sys_id,
                disconnected_at_unix: now - 200,
                remove_at_unix: now - 100,
                emergency_warp_dest: None,
                last_position: [0.0, 0.0, 0.0],
                last_velocity: [0.0, 0.0, 0.0],
                removed_from_space: true,
                pre_warp_position: None,
            },
        );
    });

    // Hold c_held via an active Clone Vat Bay cycle on Rorqual `sh_held`.
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            710_013,
            InventoryItemRecord {
                item_id: 710_013,
                type_id: 23_735,
                owner_id: 1,
                location_id: sh_held,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(710_013, true);
        snap.module_active_states.insert(710_013);
        snap.cluster_and_runtime
            .clone_vat_bay_state
            .active_by_ship
            .insert(sh_held, (710_013, now + 300));
    });

    // Spawn ball only for sh_stationary to test ball-present vs ball-absent finalization
    let _ = sys
        .spawn_ball(Ball {
            id: sh_stationary,
            type_id: 587,
            position: DVec3::new(999.0, 888.0, 777.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 2.0,
            mass: 1_000_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;

    // only_non_warping = true expires only c_stationary (c_held gets extended, c_warping skipped)
    let non_warping = collect_expired_disconnected_ships_filtered(&ctx, now, true);
    assert_eq!(non_warping.len(), 1);
    assert_eq!(non_warping[0].char_id, c_stationary);
    assert!(
        ctx.db.with_snapshot(|s| !s.sp6_lifecycle.disconnected_ships[&c_stationary].removed_from_space),
        "collect_expired_disconnected_ships must not mark removed_from_space before atomic finalization claim"
    );

    // c_held's remove_at_unix was extended to now + NPC_TIMER_SECS
    let held_remove = ctx.db.with_snapshot(|s| {
        s.sp6_lifecycle.disconnected_ships[&c_held].remove_at_unix
    });
    assert!(held_remove >= now + NPC_TIMER_SECS);

    // Finalize stationary first (matching cluster_tick step ordering): uses ball position (999,888,777)
    finalize_expired_disconnected_ship(&ctx, non_warping.into_iter().next().unwrap());

    // collect_expired_disconnected_ships expires c_warping now and skips already-finalized c_stationary
    let warping_expired = collect_expired_disconnected_ships(&ctx, now);
    assert_eq!(warping_expired.len(), 1);
    assert_eq!(warping_expired[0].char_id, c_warping);

    // Finalize warping: sh_warping falls back to last_position
    finalize_expired_disconnected_ship(&ctx, warping_expired.into_iter().next().unwrap());

    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.item_positions.get(&sh_stationary), Some(&[999.0, 888.0, 777.0]));
        assert_eq!(snap.item_positions.get(&sh_warping), Some(&[0.0, 0.0, 0.0]));
        assert!(snap.sp6_lifecycle.disconnected_ships[&c_stationary].removed_from_space);
        assert!(snap.sp6_lifecycle.disconnected_ships[&c_warping].removed_from_space);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn build_disconnected_ship_entry_covers_emergency_warp_obstacle_deflection_committed_warp_and_scram() {
    let ctx = test_ctx();
    let now = ctx.now_unix_secs();
    let sys_id = 30_000_142_u32;
    let sys = ctx.systems.get_or_spawn(sys_id);

    // 1. Emergency warp with nearby immobile structure triggers collision deflection
    let c1 = 93_000_001_i64;
    let sh1 = 720_001_i64;
    let raw_dest = super::super::compute_emergency_warp_destination(DVec3::ZERO, c1, sh1);
    let raw_dir = raw_dest.normalize();
    // Place an immobile ball directly in front of the raw emergency warp direction
    let _ = sys
        .spawn_ball(Ball {
            id: 720_999,
            type_id: 35832,
            position: raw_dir * 500.0,
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1e9,
            radius: 1_000.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    let _ = sys
        .spawn_ball(Ball {
            id: sh1,
            type_id: 587,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 2.0,
            mass: 1_000_000.0,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;

    let entry1 = build_disconnected_ship_entry(
        &ctx,
        &sys,
        c1,
        sh1,
        587,
        sys_id,
        DVec3::ZERO,
        3.0,
        now,
    )
    .await;
    assert!(entry1.emergency_warp_dest.is_some());
    assert_eq!(entry1.pre_warp_position, Some([0.0, 0.0, 0.0]));
    assert!(entry1.remove_at_unix >= now + super::super::UNAGGRESSED_LOGOFF_REMOVE_SECS);
    let cs1 = sys.get_combat_state(sh1).await.unwrap().unwrap();
    assert!(cs1.is_emergency_warping);

    // 2. Committed mid-tunnel warp preserves committed destination and pre_warp_position = None
    let c2 = 93_000_002_i64;
    let sh2 = 720_002_i64;
    let committed_dest = DVec3::new(5_000_000.0, 0.0, 0.0);
    let _ = sys
        .spawn_ball(Ball {
            id: sh2,
            type_id: 587,
            position: DVec3::new(10_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 2.0,
            mass: 1_000_000.0,
            radius: 50.0,
            speed_fraction: 1.0,
            mode: MovementMode::Warp {
                origin: DVec3::ZERO,
                destination: committed_dest,
                warp_speed_au_s: 3.0,
                total_distance: 5_000_000.0,
                phase: WarpPhase::Cruising,
                elapsed_warp_time: 1.0,
            },
        })
        .await;
    let entry2 = build_disconnected_ship_entry(
        &ctx,
        &sys,
        c2,
        sh2,
        587,
        sys_id,
        DVec3::new(10_000.0, 0.0, 0.0),
        3.0,
        now,
    )
    .await;
    assert_eq!(entry2.emergency_warp_dest, Some([5_000_000.0, 0.0, 0.0]));
    assert_eq!(entry2.pre_warp_position, None);

    // 3. Highsec criminal + aligning stops alignment and suppresses emergency warp
    let c3 = 93_000_003_i64;
    let sh3 = 720_003_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.combat_crimewatch_state
            .modified_system_securities
            .insert(sys_id, 0.9);
    });
    ctx.crimewatch
        .write()
        .unwrap()
        .states
        .entry(c3)
        .or_default()
        .criminal_flag_until_unix = now + 600;
    let _ = sys
        .spawn_ball(Ball {
            id: sh3,
            type_id: 587,
            position: DVec3::new(20_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 2.0,
            mass: 1_000_000.0,
            radius: 50.0,
            speed_fraction: 0.5,
            mode: MovementMode::Warp {
                origin: DVec3::new(20_000.0, 0.0, 0.0),
                destination: DVec3::new(9_000_000.0, 0.0, 0.0),
                warp_speed_au_s: 3.0,
                total_distance: 8_980_000.0,
                phase: WarpPhase::Aligning,
                elapsed_warp_time: 0.5,
            },
        })
        .await;
    let entry3 = build_disconnected_ship_entry(
        &ctx,
        &sys,
        c3,
        sh3,
        587,
        sys_id,
        DVec3::new(20_000.0, 0.0, 0.0),
        3.0,
        now,
    )
    .await;
    assert_eq!(entry3.emergency_warp_dest, None);
    assert_eq!(entry3.pre_warp_position, None);
    assert!(entry3.remove_at_unix >= now + 600);

    // 4. Abyssal system (32_000_001) + target lock sets NPC_TIMER_SECS and suppresses warp
    let abyss_sys = 32_000_001_u32;
    let ab_handle = ctx.systems.get_or_spawn(abyss_sys);
    let _ = ab_handle
        .spawn_ball(Ball {
            id: 720_004,
            type_id: 587,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 2.0,
            mass: 1_000_000.0,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    let _ = ab_handle
        .add_target_lock(
            720_004,
            TargetLock {
                target_id: 999_999,
                lock_time_ms: 1_000.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: None,
            },
        )
        .await;
    let entry4 = build_disconnected_ship_entry(
        &ctx,
        &ab_handle,
        93_000_004,
        720_004,
        587,
        abyss_sys,
        DVec3::ZERO,
        3.0,
        now,
    )
    .await;
    assert_eq!(entry4.emergency_warp_dest, None);
    assert!(entry4.remove_at_unix >= now + NPC_TIMER_SECS);
}

#[tokio::test]
async fn disconnect_hold_rejects_missing_character_and_finalizes_atomically_on_concurrent_login() {
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let sys = ctx.systems.get_or_spawn(sys_id);
    let now = ctx.now_unix_secs();

    // 1. Missing CharacterRecord (synthetic item-only entry) is rejected and pruned by finalize_expired_disconnected_ship (`RT-95`).
    let missing_cid = 94_000_001_i64;
    let missing_ship = 730_001_i64;
    let _ = sys
        .spawn_ball(Ball {
            id: missing_ship,
            type_id: 587,
            position: DVec3::new(10_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 2.0,
            mass: 1_000_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    let missing_disc = DisconnectedShipEntry {
        char_id: missing_cid,
        ship_id: missing_ship,
        ship_type_id: 587,
        solar_system_id: sys_id,
        disconnected_at_unix: now - 100,
        remove_at_unix: now - 1,
        emergency_warp_dest: None,
        last_position: [10_000.0, 0.0, 0.0],
        last_velocity: [0.0, 0.0, 0.0],
        removed_from_space: false,
        pre_warp_position: None,
    };
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            missing_ship,
            InventoryItemRecord {
                item_id: missing_ship,
                type_id: 587,
                owner_id: missing_cid,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.sp6_lifecycle.disconnected_ships.insert(missing_cid, missing_disc.clone());
    });
    finalize_expired_disconnected_ship(&ctx, missing_disc);
    assert!(
        ctx.db.with_snapshot(|s| !s.sp6_lifecycle.disconnected_ships.contains_key(&missing_cid)),
        "entry without CharacterRecord must be pruned as stale (`RT-95`)"
    );
    assert!(
        sys.get_ball_snapshot(missing_ship).await.unwrap().is_some(),
        "pruning missing-character entry must not despawn an unrelated ball"
    );

    // 2. Concurrent active login landing before finalize transaction commits prunes hold without
    //    touching the live ship ball or invoking leave_space_in_snap (`RT-94`).
    let cid = 90_000_001_i64;
    let (user_id, ship_id) = ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&cid).unwrap();
        ch.solar_system_id = sys_id;
        ch.station_id = None;
        ch.structure_id = None;
        let uid = ch.user_id;
        let sid = ch.active_ship_id;
        if let Some(it) = snap.items.get_mut(&sid) {
            it.location_id = i64::from(sys_id);
        }
        (uid, sid)
    });
    let _ = sys
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 587,
            position: DVec3::new(20_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 2.0,
            mass: 1_000_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    let disc = DisconnectedShipEntry {
        char_id: cid,
        ship_id,
        ship_type_id: 587,
        solar_system_id: sys_id,
        disconnected_at_unix: now - 100,
        remove_at_unix: now - 1,
        emergency_warp_dest: None,
        last_position: [20_000.0, 0.0, 0.0],
        last_velocity: [0.0, 0.0, 0.0],
        removed_from_space: false,
        pre_warp_position: None,
    };
    with_mut_sp6_state(&ctx.db, |st| {
        st.disconnected_ships.insert(cid, disc.clone());
    });
    let expired = collect_expired_disconnected_ships(&ctx, now);
    assert_eq!(expired.len(), 1);
    assert!(!ctx.db.with_snapshot(|s| s.sp6_lifecycle.disconnected_ships[&cid].removed_from_space));

    ctx.db
        .acquire_online_lock(user_id, 99_401, Some(cid), true, now)
        .expect("reconnecting session claims pilot");
    finalize_expired_disconnected_ship(&ctx, disc.clone());
    assert!(
        sys.get_ball_snapshot(ship_id).await.unwrap().is_some(),
        "concurrent login must abort despawn before ball removal (`RT-94`)"
    );
    assert!(
        ctx.db.with_snapshot(|s| !s.sp6_lifecycle.disconnected_ships.contains_key(&cid)),
        "reconnected session invalidates and removes hold entry in single TX"
    );

    // 3. Re-check `disconnected_at_unix` and `remove_at_unix` inside the claim TX so an
    // extended timer (e.g., NPC/PvP aggression) or a fresh reconnect-and-disconnect in the same
    // ship is never despawned early using a stale `DisconnectedShipEntry`.
    assert!(ctx.db.release_online_lock(user_id, 99_401));
    let fresh_disc = DisconnectedShipEntry {
        disconnected_at_unix: now - 10,
        remove_at_unix: now + 300,
        ..disc.clone()
    };
    with_mut_sp6_state(&ctx.db, |st| {
        st.disconnected_ships.insert(cid, fresh_disc.clone());
    });
    finalize_expired_disconnected_ship(&ctx, disc.clone());
    assert!(
        sys.get_ball_snapshot(ship_id).await.unwrap().is_some(),
        "stale disconnected_at_unix entry must not despawn newer disconnect session (`RT-94`)"
    );
    assert_eq!(
        ctx.db.with_snapshot(|s| s.sp6_lifecycle.disconnected_ships.get(&cid).map(|d| d.remove_at_unix)),
        Some(now + 300),
        "live extended hold must remain intact in DB"
    );

    // 4. Post-claim `removed_from_space = true` reconnect invalidates any stale `ctx.fit()` cache,
    // executes `enter_space_in_snap`, and fences stale pre-reconnect `ship_despawn_epochs`.
    let pre_epoch = sys.get_ship_despawn_epoch_sync(ship_id);
    let pre_entry_epoch = crate::sp6_lifecycle::current_ship_space_entry_epoch(&ctx.db, ship_id);
    let module_id = 730_901_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            module_id,
            InventoryItemRecord {
                item_id: module_id,
                type_id: 20_280,
                owner_id: cid,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_active_states.insert(module_id);
        snap.ship_fit_inputs
            .entry(ship_id)
            .or_default()
            .overloaded_modules
            .insert(module_id);
    });
    let warm_fit = ctx.fit(cid, ship_id).expect("warm fit cache before claim");
    assert!(
        warm_fit.persisted_inputs().overloaded_modules.contains(&module_id),
        "pre-claim cached fit must observe overloaded module before claim deactivation"
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.module_active_states.remove(&module_id);
        snap.ship_fit_inputs
            .entry(ship_id)
            .or_default()
            .overloaded_modules
            .remove(&module_id);
        snap.sp6_lifecycle.as_inner_mut().disconnected_ships.insert(
            cid,
            DisconnectedShipEntry {
                removed_from_space: true,
                ..fresh_disc.clone()
            },
        );
    });
    let reconnected = crate::sp6_lifecycle::try_reconnect_character_in_space_sync(&ctx, cid)
        .expect("reconnect after claim TX must respawn cleanly")
        .expect("reconnected in space");
    assert_eq!(reconnected, (sys_id, ship_id, DVec3::new(20_000.0, 0.0, 0.0)));
    assert!(
        crate::sp6_lifecycle::current_ship_space_entry_epoch(&ctx.db, ship_id) > pre_entry_epoch,
        "reconnect after removed_from_space claim must execute enter_space_in_snap (`RT-94`)"
    );
    assert!(
        !sys.try_remove_ball_if_despawn_epoch_sync(ship_id, pre_epoch),
        "stale pre-reconnect epoch must not remove newly spawned live ball (`RT-94`)"
    );
    assert!(
        sys.get_ball_snapshot(ship_id).await.unwrap().is_some(),
        "reconnected pilot's live ship ball must remain in space"
    );
    let rebuilt_fit = ctx.fit(cid, ship_id).expect("rebuilt fit after post-claim reconnect");
    assert!(
        !rebuilt_fit.persisted_inputs().overloaded_modules.contains(&module_id),
        "post-claim reconnect must invalidate cached overloaded module state (`RT-94`)"
    );

    // 5. Expired hold with `remove_at_unix < hold_until <= now_unix` (past nav lock + elapsed
    // unstepped ActiveModuleCycle returning `hold_until == now_unix`) must expire without stalling.
    let past_lock_disc = DisconnectedShipEntry {
        disconnected_at_unix: now - 30,
        remove_at_unix: now - 20,
        ..fresh_disc.clone()
    };
    set_lance_caster_lock_until(&ctx, ship_id, now - 5);
    with_mut_sp6_state(&ctx.db, |st| {
        st.disconnected_ships.insert(cid, past_lock_disc);
    });
    sys.add_module_cycle(ActiveModuleCycle {
        ship_id,
        module_id,
        module_type_id: 438,
        duration_s: 10.0,
        started_at_unix: now - 60,
        ..Default::default()
    })
    .await
    .unwrap();
    let expired_past = collect_expired_disconnected_ships_filtered(&ctx, now, false);
    assert_eq!(
        expired_past.len(),
        1,
        "past hold_until <= now_unix and elapsed unstepped cycle must still be collected as expired (`RT-94`)"
    );
    finalize_expired_disconnected_ship(&ctx, expired_past.into_iter().next().unwrap());
    assert!(
        sys.get_ball_snapshot(ship_id).await.unwrap().is_none(),
        "elapsed unstepped cycle and past lock must expire and remove ball cleanly (`RT-94`)"
    );
    assert_eq!(
        sys.get_ship_despawn_epoch_sync(ship_id),
        0,
        "removed ball entry must be pruned from ship_despawn_epochs"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disconnect_hold_preserves_cloak_immunity_until_despawn() {
    use crate::router::session_transition::apply_session_from_character;
    use eve_db::{
        AccountRecord, CharacterRecord, InventoryFlag, InventoryItemRecord, IskCents,
        NeuralAttributes, WorldRepository,
    };
    use eve_destiny::{Ball, DVec3, MovementMode};
    use eve_machonet::SessionState;
    use eve_sde::SdeRegistry;
    use std::sync::Arc;

    let ctx = ServerContext::with_sde_and_repository(
        Arc::new(SdeRegistry::with_canonical_seed()),
        Arc::new(WorldRepository::new_empty()),
    );
    let station_id = *ctx
        .sde
        .stations
        .keys()
        .find(|&&id| id == 60_003_760)
        .unwrap_or_else(|| ctx.sde.stations.keys().next().expect("sde station"));
    let jita_sys = ctx.sde.stations[&station_id].solar_system_id;
    let sys_handle = ctx.systems.get_or_spawn(jita_sys);

    let seed_pilot = |char_id: i64, user_id: u64, ship_id: i64| -> SessionState {
        let (const_id, reg_id) = ctx
            .sde
            .solar_systems
            .get(&jita_sys)
            .map(|s| (s.constellation_id, s.region_id))
            .unwrap_or((20_000_020, 10_000_002));
        ctx.db.with_mut_snapshot(|snap| {
            let username = format!("dc_cloak_{user_id}");
            snap.accounts.insert(
                username.clone(),
                AccountRecord {
                    user_id,
                    username,
                    password_token: "test".into(),
                    role: eve_db::service_roles::ROLE_PLAYER,
                    banned_until_unix: None,
                    ban_reason: None,
                },
            );
            snap.characters.insert(
                char_id,
                CharacterRecord {
                    activity_status: None,
                    character_id: char_id,
                    user_id,
                    name: format!("Pilot {char_id}"),
                    corporation_id: 98_000_001,
                    alliance_id: None,
                    war_faction_id: None,
                    solar_system_id: jita_sys,
                    constellation_id: const_id,
                    region_id: reg_id,
                    station_id: None,
                    structure_id: None,
                    home_station_id: station_id,
                    active_ship_id: ship_id,
                    balance: IskCents::from_isk(1_000_000),
                    plex_balance: 0,
                    loyalty_points: Default::default(),
                    standings: Default::default(),
                    security_status: 0.0,
                    clone_grade: 1,
                    race_id: 1,
                    bloodline_id: 1,
                    ancestry_id: 1,
                    school_id: 1,
                    neural: NeuralAttributes {
                        intelligence: 20,
                        memory: 20,
                        perception: 20,
                        willpower: 20,
                        charisma: 19,
                        bonus_remaps: 0,
                        last_remap_unix: None,
                        remap_cooldown_until_unix: None,
                    },
                    skill_points: 0.0,
                    free_skill_points: 0.0,
                    last_clone_jump_unix: 0,
                    jump_fatigue_minutes: 0.0,
                    jump_cooldown_until_unix: 0,
                    jump_fatigue_until_unix: 0,
                    description: String::new(),
                    title: String::new(),
                    gender: 1,
                    create_date_unix: 0,
                    fleet_id: None,
                    autopilot_waypoints: Vec::new(),
                    version: 1,
                    system_epoch: 1,
                },
            );
            snap.items.insert(
                ship_id,
                InventoryItemRecord {
                    item_id: ship_id,
                    type_id: 587,
                    owner_id: char_id,
                    location_id: i64::from(jita_sys),
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        });
        let mut sess = SessionState::new(user_id + 10_000);
        sess.user_id = Some(user_id);
        sess.character_id = Some(char_id);
        let ch = ctx.db.get_character(char_id).unwrap();
        apply_session_from_character(&mut sess, &ch, None, Some(&ctx.sde));
        ctx.db
            .acquire_online_lock(user_id, sess.session_id, Some(char_id), true, ctx.now_unix())
            .unwrap();
        sess
    };

    // 1. Ungraceful disconnect with held ship preserves cloak_activated_unix + warp_stopped_at;
    //    expired hold despawn clears both cleanly.
    let (char_held, ship_held) = (860_001_i64, 860_101_i64);
    let mut sess_held = seed_pilot(char_held, 860_001, ship_held);
    sys_handle
        .spawn_ball(Ball {
            id: ship_held,
            type_id: 587,
            position: DVec3::new(10_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1_000_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await
        .unwrap();
    crate::services::mobile_deployables_ext::record_ship_cloak_activated(&ctx, ship_held);
    sys_handle
        .warp_stopped_at
        .write()
        .unwrap()
        .insert(ship_held, tokio::time::Instant::now());

    ctx.logoff_character_sync(char_held, Some(&mut sess_held));
    assert!(
        crate::router::dispatch::dispatch_social_helpers::has_active_disconnected_ship(
            &ctx.db, char_held
        )
    );
    assert!(
        ctx.db
            .with_snapshot(|snap| snap.deployable_state.cloak_activated_unix.contains_key(&ship_held)),
        "held ship must keep cloak immunity during disconnect hold"
    );
    assert!(
        sys_handle
            .warp_stopped_at
            .read()
            .unwrap()
            .contains_key(&ship_held),
        "held ship must keep warp_stopped_at while remaining in space"
    );

    ctx.db.release_online_lock(860_001, sess_held.session_id);
    ctx.advance_secs(70);
    crate::sp6_lifecycle::tick_background_cluster_with_step(&ctx, 70).await;
    assert!(sys_handle.get_ball_snapshot(ship_held).await.unwrap().is_none());
    assert!(!ctx.db.with_snapshot(|snap| {
        snap.deployable_state
            .cloak_activated_unix
            .contains_key(&ship_held)
    }));
    assert!(!sys_handle
        .warp_stopped_at
        .read()
        .unwrap()
        .contains_key(&ship_held));

    // 2. Immediate despawn (held_ship.is_none()) clears cloak_activated_unix + warp_stopped_at immediately.
    let (char_imm, ship_imm) = (860_002_i64, 860_102_i64);
    let mut sess_imm = seed_pilot(char_imm, 860_002, ship_imm);
    crate::services::mobile_deployables_ext::record_ship_cloak_activated(&ctx, ship_imm);
    sys_handle
        .warp_stopped_at
        .write()
        .unwrap()
        .insert(ship_imm, tokio::time::Instant::now());
    ctx.logoff_character_sync(char_imm, Some(&mut sess_imm));
    assert!(
        !crate::router::dispatch::dispatch_social_helpers::has_active_disconnected_ship(
            &ctx.db, char_imm
        )
    );
    assert!(!ctx.db.with_snapshot(|snap| {
        snap.deployable_state
            .cloak_activated_unix
            .contains_key(&ship_imm)
    }));
    assert!(!sys_handle
        .warp_stopped_at
        .read()
        .unwrap()
        .contains_key(&ship_imm));
}

#[tokio::test]
async fn t3b2_handle_cmd_return_bay_not_in_space_emits_typed_facts() {
    use eve_db::WorldRepository;
    use eve_machonet::{service_roles, SessionState};
    use eve_proto::{ClientError, RejectionFacts, UserErrorKey};
    use eve_sde::SdeRegistry;
    use std::collections::HashMap;
    use std::sync::Arc;

    let ctx = ServerContext::with_sde_and_repository(
        Arc::new(SdeRegistry::with_canonical_seed()),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    let uid = 93_501_u64;
    let char_id = 93_501_001_i64;
    let corp_id = 98_305_001_i64;
    let sys_id = 30_000_142_u32;
    let station_id = 60_003_760_i64;
    let structure_id = 1_093_500_400_i64;
    let ship_id = 1_935_000_100_i64;
    let kw = HashMap::new();

    let make_sess = |station: Option<i64>, structure: Option<i64>| {
        let mut s = SessionState::new(100);
        s.user_id = Some(uid);
        s.character_id = Some(char_id);
        s.corporation_id = Some(corp_id);
        s.solar_system_id = Some(sys_id);
        s.ship_id = Some(ship_id);
        s.station_id = station;
        s.structure_id = structure;
        s.role = service_roles::ROLE_PLAYER_DEFAULT;
        s
    };

    let assert_typed = |err: &eve_proto::BridgeRpcError, label: &str| {
        assert_eq!(err.code, "ShipNotInSpace", "{label}");
        let mapping = err.to_client_error_mapped("entity", "CmdReturnBay");
        assert!(
            !mapping.used_unmapped_custom_info_fallback,
            "{label}: CmdReturnBay ShipNotInSpace must not fall back to unmapped CustomInfo"
        );
        let fr = crate::flight_recorder::FlightRecorder::new();
        let (wire_err, used_fb) =
            crate::router::rpc_fault_policy::map_call_req_error_with_telemetry(
                &fr,
                Some(char_id),
                "entity",
                "CmdReturnBay",
                err,
            );
        assert!(
            !used_fb,
            "{label}: CmdReturnBay telemetry must not record unmapped CustomInfo fallback"
        );
        assert_eq!(fr.unmapped_custom_info_fallback_total(), 0, "{label}");
        assert_eq!(wire_err, mapping.client_error, "{label}");
        match mapping.client_error {
            ClientError::Rejected { key, .. } => {
                assert_eq!(key, UserErrorKey::CantShipNotPresent, "{label}");
            }
            other => {
                panic!("{label}: expected ClientError::Rejected(CantShipNotPresent), got {other:?}")
            }
        }
        let facts = err
            .rejection_facts()
            .expect("migrated error must carry RejectionFacts");
        assert_eq!(
            facts,
            &RejectionFacts::ShipNotInSpace {
                ship_id,
                char_id: Some(char_id),
                solar_system_id: Some(sys_id),
                action: "CmdReturnBay".into(),
            },
            "{label}"
        );
    };

    // 1. Docked in station
    let mut station_sess = make_sess(Some(station_id), None);
    let station_err = crate::sp6_lifecycle::handle_cmd_return_bay(&ctx, &mut station_sess, &[], &kw)
        .await
        .expect_err("CmdReturnBay while docked in station must fail with ShipNotInSpace");
    assert_typed(&station_err, "station");

    // 2. Docked in structure
    let mut struct_sess = make_sess(None, Some(structure_id));
    let struct_err = crate::sp6_lifecycle::handle_cmd_return_bay(&ctx, &mut struct_sess, &[], &kw)
        .await
        .expect_err("CmdReturnBay while docked in structure must fail with ShipNotInSpace");
    assert_typed(&struct_err, "structure");

    // 3. In space without ship ball
    let _ = ctx.systems.get_or_spawn(sys_id);
    let mut space_sess = make_sess(None, None);
    let no_ball_err = crate::sp6_lifecycle::handle_cmd_return_bay(&ctx, &mut space_sess, &[], &kw)
        .await
        .expect_err("CmdReturnBay without ship ball must fail with ShipNotInSpace");
    assert_typed(&no_ball_err, "no_ball");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn system_actor_command_panic_recovers_poison_and_keeps_all_read_paths_coherent() {
    use crate::router::binding::binding_helpers::StructureAccessProfile;
    use eve_destiny::{CombatState, SlimItemMeta};
    use std::sync::atomic::Ordering;

    let make_actor_ball = |id: i64, type_id: u32, pos: DVec3| Ball {
        id,
        type_id,
        position: pos,
        velocity: DVec3::ZERO,
        max_velocity: 350.0,
        inertia: 2.5,
        mass: 1_500_000.0,
        radius: 50.0,
        speed_fraction: 1.0,
        mode: MovementMode::Stop,
    };

    let sde = Arc::new(SdeRegistry::with_canonical_seed());
    let db = Arc::new(eve_db::WorldRepository::with_demo_seed());
    let ctx = crate::router::ServerContext::with_sde_and_repository(sde, db);

    let char_id = 90_000_001_i64;
    let ship_id = 200_000_773_i64;
    let peer_ship_id = 200_000_774_i64;
    let sys_id = 30_000_142_u32;
    let struct_id = 1_000_000_009_773_i64;
    let ship_pos = DVec3::new(1_500.0, 0.0, 0.0);

    let corp_id = ctx.db.with_mut_snapshot(|snap| {
        let corp_id = snap
            .characters
            .get(&char_id)
            .map(|c| c.corporation_id)
            .unwrap_or(1_000_009);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = sys_id;
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(
            ship_id,
            eve_db::InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: eve_db::InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                dynamic_attributes: std::collections::HashMap::new(),
                source_mutaplasmid_id: None,
                insured_payout_isk: 0.0,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
            },
        );
        snap.sp6_lifecycle.ship_combat_hp.insert(
            ship_id,
            eve_db::PersistedCombatHp {
                hull_hp: 500.0,
                armor_hp: 500.0,
                shield_hp: 500.0,
            },
        );
        snap.structures.insert(
            struct_id,
            eve_db::UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35_832,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "PanicRecoveryCitadel".into(),
                state: "ShieldVulnerable".into(),
                position: [0.0, 0.0, 0.0],
                fuel_blocks: 100,
                quantum_core_installed: true,
                ..Default::default()
            },
        );
        let mut prof = StructureAccessProfile {
            profile_id: 9_773,
            owner_corp_id: corp_id,
            name: "PanicRecoveryProfile".into(),
            corp_only: false,
            ..Default::default()
        };
        prof.service_settings.insert(13, 500);
        snap.item_custom_names.insert(
            -7_700_001,
            serde_json::json!({
                "structure_profile_id": {
                    struct_id.to_string(): 9_773_i64
                },
                "profiles_by_id": {
                    "9773": &prof
                },
                "access_profiles": {
                    struct_id.to_string(): prof
                }
            })
            .to_string(),
        );
        corp_id
    });

    ctx.db
        .acquire_online_lock(1, 773_001, Some(char_id), false, ctx.now_unix())
        .expect("online lock for panic recovery test");
    let mut session = eve_machonet::SessionState::new(773_001);
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.corporation_id = Some(corp_id);
    session.ship_id = Some(ship_id);
    session.solar_system_id = Some(sys_id);
    session.role = eve_machonet::service_roles::ROLE_PLAYER;
    let kw = std::collections::HashMap::new();
    let ship_dmg_args = vec![eve_proto::PyRep::List(vec![eve_proto::PyRep::Integer(ship_id)])];

    let sys = ctx.systems.get_or_spawn(sys_id);
    sys.spawn_ball_with_meta(
        make_actor_ball(ship_id, 587, ship_pos),
        CombatState {
            shield_hp: 500.0,
            max_shield_hp: 500.0,
            armor_hp: 500.0,
            max_armor_hp: 500.0,
            structure_hp: 500.0,
            max_structure_hp: 500.0,
            is_tethered: false,
            warp_scramble_strength: 0,
            ..CombatState::default()
        },
        SlimItemMeta {
            group_id: 25,
            category_id: 6,
            owner_id: char_id,
            char_id: Some(char_id),
            ..Default::default()
        },
    )
    .await
    .expect("spawn live ship");

    assert!(!sys.view().is_ball_tethered(ship_id));
    let untethered_rep_err = ctx
        .dispatch_rpc(
            &mut session,
            "repairSvc",
            None,
            "GetRepairQuotes",
            &ship_dmg_args,
            &kw,
            None,
        )
        .await
        .expect_err("untethered ship in space must fail GetRepairQuotes with NotInStation");
    assert_eq!(untethered_rep_err.code, "NotInStation");
    assert_eq!(sys.command_panics.load(Ordering::SeqCst), 0);

    // 1. Panic while both write guards are held after mutating live ship combat/tether/scramble state.
    sys.panic_after_command_guards_for_test
        .store(true, Ordering::SeqCst);
    let mod_res = sys
        .modify_combat_state(ship_id, |cs| {
            cs.shield_hp = 450.0;
            cs.armor_hp = 375.0;
            cs.structure_hp = 420.0;
            cs.is_tethered = true;
            cs.warp_scramble_strength = 3;
        })
        .await;
    assert!(
        mod_res.is_err(),
        "caller of panicked command must receive explicit Err, got {mod_res:?}"
    );
    assert_eq!(
        sys.command_panics.load(std::sync::atomic::Ordering::SeqCst),
        1
    );

    // Immediately after panic (before any further command), published SystemView & caches agree with actor.
    let view1 = sys.view();
    let cs1 = view1
        .combat_state(ship_id)
        .expect("ship combat state present in view immediately after panic");
    assert!((cs1.shield_hp - 450.0).abs() < 1e-6);
    assert!((cs1.armor_hp - 375.0).abs() < 1e-6);
    assert!((cs1.structure_hp - 420.0).abs() < 1e-6);
    assert!(view1.is_ball_tethered(ship_id) && sys.is_ball_tethered_sync(ship_id));
    assert!(view1.is_ball_scrambled(ship_id) && sys.is_ball_scrambled_sync(ship_id));

    // `set_tidi_factor_raw` must still republish SystemView after the panic.
    let prev_tidi = sys.set_tidi_factor_raw(0.5);
    assert!((prev_tidi - 1.0).abs() < 1e-12);
    assert!((sys.view().tidi_factor - 0.5).abs() < 1e-12);

    // Path 1 + Path 2 (`repairSvc.GetRepairQuotes`): sees actor's post-panic damage (255.0 = 50 + 125 + 80)
    // and tethered structure location while DB stays at full HP.
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            snap.sp6_lifecycle.ship_combat_hp.get(&ship_id).copied(),
            Some(eve_db::PersistedCombatHp {
                hull_hp: 500.0,
                armor_hp: 500.0,
                shield_hp: 500.0,
            })
        );
    });
    let dmg1_rep = ctx
        .dispatch_rpc(
            &mut session,
            "repairSvc",
            None,
            "GetRepairQuotes",
            &ship_dmg_args,
            &kw,
            None,
        )
        .await
        .expect("tethered post-panic ship must resolve structure repair location");
    let extract_ship_damage = |rep: &eve_proto::PyRep| -> f64 {
        let eve_proto::PyRep::Dict(entries) = rep else {
            panic!("expected GetRepairQuotes Dict, got {rep:?}");
        };
        let entry = entries
            .iter()
            .find_map(|(k, v)| (k.as_i64() == Some(ship_id)).then_some(v))
            .unwrap_or_else(|| panic!("missing ship_id {ship_id} in GetRepairQuotes: {entries:?}"));
        let report_item = match entry {
            eve_proto::PyRep::List(items) => items.first().expect("non-empty damage report list"),
            other => other,
        };
        report_item
            .dict_get("damage")
            .and_then(eve_proto::PyRep::as_f64)
            .unwrap_or_else(|| panic!("missing float 'damage' in report {report_item:?}"))
    };
    assert!((extract_ship_damage(&dmg1_rep) - 255.0).abs() < 1e-6);

    // Path 3 (`run_disconnect_teardown_sync`): sees post-panic warp scramble, suppressing emergency warp.
    crate::router::teardown_registry::run_disconnect_teardown_sync(&ctx, char_id, Some(&session));
    let disc_entry = ctx
        .db
        .with_snapshot(|s| s.sp6_lifecycle.disconnected_ships.get(&char_id).cloned())
        .expect("disconnect teardown must persist DisconnectedShipEntry");
    assert_eq!(disc_entry.emergency_warp_dest, None);

    // 2. Panic after spawning peer ball while both write guards are held -> Path 5 (`seed_materialized_from_ballpark`).
    sys.panic_after_command_guards_for_test
        .store(true, Ordering::SeqCst);
    let spawn_peer_res = sys
        .spawn_ball(make_actor_ball(
            peer_ship_id,
            587,
            DVec3::new(2_500.0, 0.0, 0.0),
        ))
        .await;
    assert!(spawn_peer_res.is_err());
    assert_eq!(sys.command_panics.load(Ordering::SeqCst), 2);
    let mut wire = crate::outbound_sequencer::SessionWireState::new(1, 1);
    wire.seed_materialized_from_ballpark(&ctx, sys_id, ship_id);
    assert!(wire.materialized.contains(&ship_id));
    assert!(wire.materialized.contains(&peer_ship_id));

    // 3. Panic inside `heal_combat_state` (which queues DB ShipCombatHp work and omits handler-level sync_ball_positions):
    //    queued DB work stays dropped while view + Path 1 + Path 4 (`reconnect_character_in_space_sync`) match actor.
    //    Also clear item DAMAGE/ARMOR_DAMAGE mirrored by Path 3's disconnect teardown so DB damage stays at zero.
    ctx.db.with_mut_snapshot(|snap| {
        snap.sp6_lifecycle.ship_combat_hp.remove(&ship_id);
        if let Some(ship_it) = snap.items.get_mut(&ship_id) {
            ship_it.dynamic_attributes.remove(&eve_sde::attr_ids::DAMAGE);
            ship_it.dynamic_attributes.remove(&eve_sde::attr_ids::ARMOR_DAMAGE);
        }
    });
    sys.panic_after_command_guards_for_test
        .store(true, Ordering::SeqCst);
    let heal_res = sys.heal_combat_state(ship_id).await;
    assert!(heal_res.is_err());
    assert_eq!(sys.command_panics.load(Ordering::SeqCst), 3);

    let healed_view_cs = sys
        .view()
        .combat_state(ship_id)
        .expect("healed combat state published immediately after panic")
        .clone();
    assert!((healed_view_cs.structure_hp - 500.0).abs() < 1e-6);
    assert!((healed_view_cs.armor_hp - 500.0).abs() < 1e-6);
    assert!((healed_view_cs.shield_hp - 500.0).abs() < 1e-6);

    ctx.db.with_snapshot(|snap| {
        assert!(
            !snap.sp6_lifecycle.ship_combat_hp.contains_key(&ship_id),
            "panicked command's queued DB ShipCombatHp update must stay dropped"
        );
    });
    let dmg2_rep = ctx
        .dispatch_rpc(
            &mut session,
            "repairSvc",
            None,
            "GetRepairQuotes",
            &ship_dmg_args,
            &kw,
            None,
        )
        .await
        .expect("healed tethered ship GetRepairQuotes");
    assert!(extract_ship_damage(&dmg2_rep).abs() < 1e-6);

    // Path 4 (`reconnect_character_in_space_sync`): reconnects against the live actor ball position.
    let reconnected = crate::sp6_lifecycle::reconnect_character_in_space_sync(&ctx, char_id);
    assert_eq!(reconnected, Some((sys_id, ship_id, ship_pos)));
    let (_, reconnected_ball) = sys
        .get_ball_snapshot(ship_id)
        .await
        .unwrap()
        .expect("ship ball remains at ship_pos after reconnect");
    assert_eq!(reconnected_ball.position, ship_pos);
}
