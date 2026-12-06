//! Integration tests for space transitions, rollback cleanup of drones/probes/self-destruct,
//! and post-relocation SP6 combat HP and condition checkpoint persistence.

#![forbid(unsafe_code)]

use eve_db::{CharacterRecord, InventoryFlag, InventoryItemRecord, PersistedCombatHp};
use eve_destiny::{Ball, CombatState, DamageVector, MovementMode};
use eve_machonet::SessionState;
use eve_server::domain::transitions::{
    relocate_character_in_space, relocate_character_in_space_with_pre_spawn,
    CombatStatePreservation, DestinationWakePolicy, GateCloakInvulnPolicy,
    LeaveSpaceCleanupPolicy, RelocateInSpaceRequest, SpaceTransitionKind,
};
use eve_server::probe_test_helpers;
use eve_server::router::{ActiveScannerProbe, ServerContext};
use eve_server::services::drone_test_helpers;
use eve_server::sp6_lifecycle::{
    current_ship_space_entry_epoch, leave_space_in_snap, register_self_destruct_countdown,
};
use eve_server::system_actor::{DroneSpaceState, SessionArrivalWakeReason, SystemHandle};
use glam::DVec3;

const JITA: u32 = 30_000_142;
const PERIMETER: u32 = 30_000_144;
const MAURASI: u32 = 30_000_140;

fn make_session(cid: i64, corp_id: i64, sys_id: u32) -> SessionState {
    let mut s = SessionState::new(1);
    s.user_id = Some(1);
    s.character_id = Some(cid);
    s.corporation_id = Some(corp_id);
    s.solar_system_id = Some(sys_id);
    s
}

fn seed_test_pilot(ctx: &ServerContext, cid: i64, ship_id: i64, sys_id: u32) {
    let mut ch = CharacterRecord::default();
    ch.character_id = cid;
    ch.name = format!("Pilot_{cid}");
    ch.corporation_id = 1_000_167;
    ch.solar_system_id = sys_id;
    ch.active_ship_id = ship_id;
    ch.station_id = None;
    ch.structure_id = None;
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.insert(cid, ch);
        let mut ship = InventoryItemRecord::default();
        ship.item_id = ship_id;
        ship.type_id = 587;
        ship.owner_id = cid;
        ship.location_id = i64::from(sys_id);
        snap.items.insert(ship_id, ship);
    });
}

#[tokio::test]
async fn spawn_arrival_ship_ball_failure_rolls_back_cleanups_modules_damage_and_fit_cache() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let cid = 90_993_001_i64;
    let ship_id = 91_993_001_i64;
    let mod_id = 92_993_001_i64;
    let drone_id = 100_993_001_i64;
    let probe_id = 555_993_001_i64;
    let mod_type_id = 440_u32;
    let old_pos = DVec3::new(1_250.0, -50.0, 25.0);
    let old_saved_pos = [old_pos.x, old_pos.y, old_pos.z];
    let old_saved_hp = PersistedCombatHp {
        shield_hp: 210.0,
        armor_hp: 190.0,
        hull_hp: 170.0,
    };

    seed_test_pilot(&ctx, cid, ship_id, JITA);
    ctx.db.with_mut_snapshot(|snap| {
        let ship_mut = snap.items.get_mut(&ship_id).unwrap();
        ship_mut
            .dynamic_attributes
            .insert(eve_sde::attr_ids::ARMOR_DAMAGE, 11.0);
        ship_mut
            .dynamic_attributes
            .insert(eve_sde::attr_ids::DAMAGE, 22.0);

        let mut module = InventoryItemRecord::default();
        module.item_id = mod_id;
        module.type_id = mod_type_id;
        module.owner_id = cid;
        module.location_id = ship_id;
        module.flag = InventoryFlag::MedSlot0;
        module.quantity = 1;
        module.singleton = true;
        snap.items.insert(mod_id, module);

        for tid in [587_u32, mod_type_id] {
            for (sk_tid, _) in ctx.sde.required_skills_for_type(tid) {
                snap.skills.entry(cid).or_default().insert(
                    sk_tid,
                    eve_db::TrainedSkillRecord {
                        type_id: sk_tid,
                        level: 5,
                        skill_points: 256_000.0,
                    },
                );
            }
        }

        snap.module_online_states.insert(mod_id, true);
        snap.module_active_states.insert(mod_id);
        snap.module_active_charges.insert(mod_id, 185);
        snap.ship_fit_inputs.insert(
            ship_id,
            eve_db::ShipFitInputsRecord {
                active_stance_type_id: None,
                last_stance_switch_ms: None,
                overloaded_modules: std::collections::BTreeSet::from([mod_id]),
            },
        );
        snap.item_positions.insert(ship_id, old_saved_pos);
        snap.sp6_lifecycle
            .ship_combat_hp
            .insert(ship_id, old_saved_hp);
        snap.sp6_lifecycle.ship_combat_hp.insert(
            -ship_id,
            PersistedCombatHp {
                shield_hp: 0.0,
                armor_hp: f64::from(JITA),
                hull_hp: 3.0,
            },
        );
    });
    register_self_destruct_countdown(
        &ctx,
        ship_id,
        cid,
        JITA,
        ctx.now_unix(),
        ctx.now_unix() + 120,
    );

    let mut primed = ctx.fit(cid, ship_id).expect("prime fit");
    primed.rack_heat = [14.0, 0.0, 0.0];
    primed
        .modules
        .get_mut(&mod_id)
        .expect("module fitted")
        .damage_hp = 22.5;
    ctx.ship_fittings.write().unwrap().insert(ship_id, primed);
    assert!(ctx
        .db
        .with_snapshot(|s| s.module_active_states.contains(&mod_id)));

    let origin_handle = ctx
        .systems
        .wake_for_session_arrival_async(JITA, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake jita");
    origin_handle
        .spawn_ball_with_meta(
            Ball {
                id: ship_id,
                type_id: 587,
                position: old_pos,
                velocity: DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 0.5,
                mass: 1_000_000.0,
                radius: 50.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState {
                shield_hp: 150.0,
                max_shield_hp: 500.0,
                armor_hp: 120.0,
                max_armor_hp: 400.0,
                structure_hp: 90.0,
                max_structure_hp: 350.0,
                capacitor: 45.0,
                max_capacitor: 200.0,
                ..CombatState::default()
            },
            ctx.build_ship_slim_meta(cid, 587),
        )
        .await
        .expect("spawn ship in origin");

    drone_test_helpers::seed_active_drones(
        &ctx,
        [DroneSpaceState {
            ball_id: drone_id,
            drone_item_id: drone_id,
            type_id: 2454,
            group_id: 100,
            owner_char_id: cid,
            original_owner_char_id: cid,
            parent_ship_id: ship_id,
            solar_system_id: JITA,
            target_id: None,
            activity_state: 1,
            assist_char_id: None,
            guard_char_id: None,
            is_abandoned: false,
            is_sentry: false,
            bandwidth_used: 5.0,
            max_velocity: 1_500.0,
            optimal_range: 5_000.0,
            damage_vector: DamageVector::default(),
            shield_repair_amount: 0.0,
            armor_repair_amount: 0.0,
            hull_repair_amount: 0.0,
            web_speed_factor: 1.0,
            neut_amount: 0.0,
            ecm_strength: 0.0,
            tp_sig_bonus_pct: 0.0,
        }],
    );
    probe_test_helpers::seed_probe(
        &ctx,
        ActiveScannerProbe {
            probe_id,
            probe_type_id: 30013,
            owner_char_id: cid,
            ship_id,
            launcher_module_id: 555_993_000,
            solar_system_id: JITA,
            position: [0.0; 3],
            destination: [0.0; 3],
            range_step: 2,
            scan_range_m: 1_000_000.0,
            base_sensor_strength: 10.0,
            max_flight_time_s: 300.0,
            launched_at_unix: 1_000,
            state: 1,
            warp_end_ft: None,
        },
    );

    let dest_handle = ctx
        .systems
        .wake_for_session_arrival_async(PERIMETER, SessionArrivalWakeReason::Jump)
        .await
        .expect("wake perimeter");
    dest_handle.arm_panic_next_command_for_testkit().await;

    let mut sess = make_session(cid, 1_000_167, JITA);
    let err = relocate_character_in_space_with_pre_spawn(
        &ctx,
        Some(&mut sess),
        RelocateInSpaceRequest {
            char_id: cid,
            ship_id,
            old_sys_id: JITA,
            old_dock: None,
            dest_sys_id: PERIMETER,
            was_in_space: true,
            arrival_position: Some(DVec3::new(9_000.0, 9_000.0, 0.0)),
            fallback_arrival_position: DVec3::new(9_000.0, 9_000.0, 0.0),
            arrival_velocity: DVec3::ZERO,
            require_take_ball: true,
            take_ball_missing_code: "SystemTransitionFailed",
            db_transition_failed_code: "SystemTransitionFailed",
            destination_wake: DestinationWakePolicy::SessionArrival(
                SessionArrivalWakeReason::Jump,
            ),
            transition_kind: SpaceTransitionKind::JumpSystem,
            transition_reason: "shipcaster",
            combat_state_preservation: CombatStatePreservation::PreserveClamped { fallback: None },
            gate_cloak_invuln: GateCloakInvulnPolicy::standard_jump_cloak(),
            cleanup: LeaveSpaceCleanupPolicy::gameplay_jump(),
            sync_local_chat: true,
            persist_item_position: true,
            record_session_change_timer: true,
            record_solar_system_jump: true,
            bind_beyonce: true,
            push_set_state: false,
        },
        || {
            ctx.db.with_mut_snapshot(|snap| {
                snap.items
                    .get_mut(&mod_id)
                    .unwrap()
                    .dynamic_attributes
                    .insert(eve_sde::attr_ids::DAMAGE, 22.5);
            });
            ctx.ship_fittings.write().unwrap().remove(&ship_id);
            let _ = ctx.bump_fit_rev(ship_id);
            if let Ok(mut fit) = ctx.fit(cid, ship_id) {
                fit.rack_heat = [14.0, 0.0, 0.0];
                ctx.store_ship_fitting(ship_id, fit);
            }
        },
    )
    .await
    .expect_err("spawn_arrival_ship_ball failure must return Err and roll back");

    assert_eq!(err.code, "SystemTransitionFailed");
    assert_eq!(sess.solar_system_id, Some(JITA));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.characters[&cid].solar_system_id, JITA);
        assert_eq!(snap.items[&ship_id].location_id, i64::from(JITA));
        assert_eq!(
            snap.items[&ship_id]
                .dynamic_attributes
                .get(&eve_sde::attr_ids::ARMOR_DAMAGE)
                .copied(),
            Some(11.0)
        );
        assert_eq!(
            snap.items[&ship_id]
                .dynamic_attributes
                .get(&eve_sde::attr_ids::DAMAGE)
                .copied(),
            Some(22.0)
        );
        assert_eq!(snap.item_positions.get(&ship_id), Some(&old_saved_pos));
        assert_eq!(
            snap.sp6_lifecycle.ship_combat_hp.get(&ship_id).copied(),
            Some(old_saved_hp),
            "ship_combat_hp[ship_id] must roll back on spawn failure (`T2E-R3-01`)"
        );
        let meta = snap
            .sp6_lifecycle
            .ship_combat_hp
            .get(&(-ship_id))
            .expect("ship_combat_hp meta must stay intact");
        assert_eq!(meta.armor_hp.round() as u32, JITA);
        assert_eq!(meta.hull_hp.round() as u64, 3);
        assert!(snap.sp6_lifecycle.self_destructs.contains_key(&ship_id));
        assert!(snap.module_active_states.contains(&mod_id));
        assert_eq!(snap.module_active_charges.get(&mod_id), Some(&185));
        assert!(snap.ship_fit_inputs[&ship_id]
            .overloaded_modules
            .contains(&mod_id));
        assert!(snap.items[&mod_id]
            .dynamic_attributes
            .get(&eve_sde::attr_ids::DAMAGE)
            .is_none());
    });
    assert!(
        !drone_test_helpers::active_drone(&ctx, drone_id)
            .unwrap()
            .is_abandoned
    );
    assert_eq!(probe_test_helpers::get_probe(&ctx, probe_id).unwrap().state, 1);
    let restored_fit = ctx
        .ship_fittings
        .read()
        .unwrap()
        .get(&ship_id)
        .cloned()
        .expect("cached ship_fittings restored");
    assert_eq!(restored_fit.rack_heat, [14.0, 0.0, 0.0]);
    assert_eq!(
        restored_fit.modules.get(&mod_id).map(|m| m.damage_hp),
        Some(22.5)
    );
    let (_, restored_ball) = origin_handle
        .get_ball_snapshot(ship_id)
        .await
        .unwrap()
        .expect("origin ship ball restored");
    assert!((restored_ball.position - old_pos).length() < 1e-6);
}

#[tokio::test]
async fn post_relocation_epoch_and_fresh_hp_stay_synced_for_checkpoints_and_positions() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let cid = 90_995_001_i64;
    let ship_id = 91_995_001_i64;
    seed_test_pilot(&ctx, cid, ship_id, JITA);
    let pre_epoch = ctx.db.with_mut_snapshot(|snap| {
        leave_space_in_snap(snap, ship_id, None, Some(JITA), None)
    });

    let origin_handle = ctx
        .systems
        .wake_for_session_arrival_async(JITA, SessionArrivalWakeReason::Undock)
        .await
        .expect("wake jita");
    origin_handle
        .spawn_ball_with_meta(
            Ball {
                id: ship_id,
                type_id: 587,
                position: DVec3::new(200.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 0.5,
                mass: 1_000_000.0,
                radius: 50.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState {
                shield_hp: 150.0,
                max_shield_hp: 500.0,
                armor_hp: 120.0,
                max_armor_hp: 400.0,
                structure_hp: 90.0,
                max_structure_hp: 350.0,
                capacitor: 65.0,
                max_capacitor: 250.0,
                ..CombatState::default()
            },
            ctx.build_ship_slim_meta(cid, 587),
        )
        .await
        .expect("spawn origin ball");

    let mut sess = make_session(cid, 1_000_167, JITA);
    let outcome = relocate_character_in_space(
        &ctx,
        Some(&mut sess),
        RelocateInSpaceRequest {
            char_id: cid,
            ship_id,
            old_sys_id: JITA,
            old_dock: None,
            dest_sys_id: PERIMETER,
            was_in_space: true,
            arrival_position: Some(DVec3::new(10_000.0, 0.0, 0.0)),
            fallback_arrival_position: DVec3::new(10_000.0, 0.0, 0.0),
            arrival_velocity: DVec3::ZERO,
            require_take_ball: false,
            take_ball_missing_code: "TeleportFailed",
            db_transition_failed_code: "TeleportFailed",
            destination_wake: DestinationWakePolicy::GmCommand("/tr".to_string()),
            transition_kind: SpaceTransitionKind::Teleport,
            transition_reason: "slash_teleport",
            combat_state_preservation: CombatStatePreservation::Fresh,
            gate_cloak_invuln: GateCloakInvulnPolicy::none(),
            cleanup: LeaveSpaceCleanupPolicy::gm_teleport(),
            sync_local_chat: true,
            persist_item_position: true,
            record_session_change_timer: false,
            record_solar_system_jump: false,
            bind_beyonce: false,
            push_set_state: false,
        },
    )
    .await
    .expect("relocate across systems");

    assert_eq!(
        current_ship_space_entry_epoch(&ctx.db, ship_id),
        pre_epoch + 1
    );
    let arrived_cs = outcome
        .dest_handle
        .get_combat_state(ship_id)
        .await
        .unwrap()
        .expect("arrived combat state");
    assert!(
        (arrived_cs.shield_hp - 150.0).abs() < 1e-3
            && (arrived_cs.armor_hp - 120.0).abs() < 1e-3
            && (arrived_cs.capacitor - 65.0).abs() < 1e-3,
        "CombatStatePreservation::Fresh must reflect live taken combat state written by leave_space_in_snap (`T2E-R3-01`)"
    );

    let moved_pos = DVec3::new(42_000.0, -750.0, 325.0);
    assert!(outcome.dest_handle.set_ball_position(ship_id, moved_pos).await);
    outcome
        .dest_handle
        .apply_true_damage(ship_id, 15.0)
        .await
        .expect("apply_true_damage");
    let written = outcome
        .dest_handle
        .flush_condition_checkpoint()
        .await
        .expect("flush_condition_checkpoint");
    assert_eq!(
        written, 1,
        "post-relocation ConditionCheckpoint must commit with synced space_entry_epoch (`T2E-R3-01`)"
    );
    ctx.db.with_snapshot(|snap| {
        let persisted_pos = snap
            .item_positions
            .get(&ship_id)
            .copied()
            .expect("item_positions updated by destination checkpoint");
        assert!((DVec3::from_array(persisted_pos) - moved_pos).length() < 1e-3);
        let hp = snap
            .sp6_lifecycle
            .ship_combat_hp
            .get(&ship_id)
            .expect("ship_combat_hp updated by destination checkpoint");
        assert!((hp.shield_hp - 135.0).abs() < 1e-3);
    });
}

fn build_gm_teleport_test_request(
    char_id: i64,
    ship_id: i64,
    old_sys_id: u32,
    old_dock: Option<(i64, bool)>,
    dest_sys_id: u32,
    was_in_space: bool,
    arrival_pos: DVec3,
) -> RelocateInSpaceRequest {
    RelocateInSpaceRequest {
        char_id,
        ship_id,
        old_sys_id,
        old_dock,
        dest_sys_id,
        was_in_space,
        arrival_position: Some(arrival_pos),
        fallback_arrival_position: arrival_pos,
        arrival_velocity: DVec3::ZERO,
        require_take_ball: false,
        take_ball_missing_code: "TeleportFailed",
        db_transition_failed_code: "TeleportFailed",
        destination_wake: DestinationWakePolicy::GmCommand("/tr".to_string()),
        transition_kind: SpaceTransitionKind::Teleport,
        transition_reason: "slash_teleport",
        combat_state_preservation: CombatStatePreservation::Fresh,
        gate_cloak_invuln: GateCloakInvulnPolicy::none(),
        cleanup: LeaveSpaceCleanupPolicy::gm_teleport(),
        sync_local_chat: true,
        persist_item_position: true,
        record_session_change_timer: false,
        record_solar_system_jump: false,
        bind_beyonce: false,
        push_set_state: false,
    }
}

async fn assert_dest_checkpoint_persists_after_gm_teleport(
    ctx: &ServerContext,
    dest_handle: &SystemHandle,
    ship_id: i64,
    dest_sys_id: u32,
    expected_epoch: u64,
) {
    assert_eq!(
        current_ship_space_entry_epoch(&ctx.db, ship_id),
        expected_epoch,
        "destination space_entry_epoch must advance synchronously (`T2E-R4-01`)"
    );
    ctx.db.with_snapshot(|snap| {
        let meta = snap
            .sp6_lifecycle
            .ship_combat_hp
            .get(&(-ship_id))
            .expect("ship meta combat hp entry");
        assert_eq!(
            meta.armor_hp, dest_sys_id as f64,
            "ship meta armor_hp must record destination solar system (`T2E-R4-01`)"
        );
    });
    let arrived_cs = dest_handle
        .get_combat_state(ship_id)
        .await
        .unwrap()
        .expect("arrived combat state");
    assert!(
        arrived_cs.shield_hp >= 20.0,
        "expected positive starting shield_hp, got {}",
        arrived_cs.shield_hp
    );
    let moved_pos = DVec3::new(33_000.0, -500.0, 250.0);
    assert!(dest_handle.set_ball_position(ship_id, moved_pos).await);
    dest_handle
        .apply_true_damage(ship_id, 15.0)
        .await
        .expect("apply_true_damage");
    let written = dest_handle
        .flush_condition_checkpoint()
        .await
        .expect("flush_condition_checkpoint");
    assert_eq!(
        written, 1,
        "post-relocation ConditionCheckpoint must not be dropped as stale (`T2E-R4-01`)"
    );
    ctx.db.with_snapshot(|snap| {
        let persisted_pos = snap
            .item_positions
            .get(&ship_id)
            .copied()
            .expect("item_positions updated by destination checkpoint");
        assert!((DVec3::from_array(persisted_pos) - moved_pos).length() < 1e-3);
        let hp = snap
            .sp6_lifecycle
            .ship_combat_hp
            .get(&ship_id)
            .expect("ship_combat_hp updated by destination checkpoint");
        assert!(
            (hp.shield_hp - (arrived_cs.shield_hp - 15.0)).abs() < 1e-3,
            "expected persisted shield_hp {}, got {}",
            arrived_cs.shield_hp - 15.0,
            hp.shield_hp
        );
    });
}

#[tokio::test]
async fn docked_cross_system_gm_teleport_clears_dock_marker_and_persists_dest_checkpoints() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let cid = 90_996_001_i64;
    let ship_id = 91_996_001_i64;
    let station_id = 60_003_760_i64;
    seed_test_pilot(&ctx, cid, ship_id, JITA);
    let pre_epoch = ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&cid).unwrap();
        ch.station_id = Some(station_id);
        let ship = snap.items.get_mut(&ship_id).unwrap();
        ship.location_id = station_id;
        ship.flag = InventoryFlag::Hangar;
        leave_space_in_snap(snap, ship_id, None, None, None)
    });
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.sp6_lifecycle.ship_combat_hp[&(-ship_id)].armor_hp, -1.0);
    });

    let mut sess = make_session(cid, 1_000_167, JITA);
    let req = build_gm_teleport_test_request(
        cid,
        ship_id,
        JITA,
        Some((station_id, false)),
        PERIMETER,
        false,
        DVec3::new(12_000.0, 0.0, 0.0),
    );
    let outcome = relocate_character_in_space(&ctx, Some(&mut sess), req)
        .await
        .expect("docked cross-system /tr succeeds");
    assert!(ctx.systems.get_handle(JITA).is_none());
    assert_dest_checkpoint_persists_after_gm_teleport(
        &ctx,
        &outcome.dest_handle,
        ship_id,
        PERIMETER,
        pre_epoch + 1,
    )
    .await;
}

#[tokio::test]
async fn docked_same_system_gm_teleport_clears_dock_marker_and_persists_dest_checkpoints() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let cid = 90_996_002_i64;
    let ship_id = 91_996_002_i64;
    let station_id = 60_003_760_i64;
    seed_test_pilot(&ctx, cid, ship_id, JITA);
    let pre_epoch = ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&cid).unwrap();
        ch.station_id = Some(station_id);
        let ship = snap.items.get_mut(&ship_id).unwrap();
        ship.location_id = station_id;
        ship.flag = InventoryFlag::Hangar;
        leave_space_in_snap(snap, ship_id, None, None, None)
    });
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.sp6_lifecycle.ship_combat_hp[&(-ship_id)].armor_hp, -1.0);
    });

    let mut sess = make_session(cid, 1_000_167, JITA);
    let req = build_gm_teleport_test_request(
        cid,
        ship_id,
        JITA,
        Some((station_id, false)),
        JITA,
        false,
        DVec3::new(15_000.0, 500.0, -200.0),
    );
    let outcome = relocate_character_in_space(&ctx, Some(&mut sess), req)
        .await
        .expect("docked same-system /tr succeeds");
    assert_dest_checkpoint_persists_after_gm_teleport(
        &ctx,
        &outcome.dest_handle,
        ship_id,
        JITA,
        pre_epoch + 1,
    )
    .await;
}

#[tokio::test]
async fn cold_origin_in_space_gm_teleport_updates_dest_system_epoch_and_persists_checkpoints() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let cid = 90_996_003_i64;
    let ship_id = 91_996_003_i64;
    seed_test_pilot(&ctx, cid, ship_id, MAURASI);
    let pre_epoch = ctx.db.with_mut_snapshot(|snap| {
        leave_space_in_snap(snap, ship_id, None, Some(MAURASI), None)
    });
    assert!(ctx.systems.get_handle(MAURASI).is_none());

    let mut sess = make_session(cid, 1_000_167, MAURASI);
    let req = build_gm_teleport_test_request(
        cid,
        ship_id,
        MAURASI,
        None,
        PERIMETER,
        true,
        DVec3::new(8_000.0, 1_000.0, 0.0),
    );
    let outcome = relocate_character_in_space(&ctx, Some(&mut sess), req)
        .await
        .expect("cold-origin in-space /tr succeeds");
    assert!(
        ctx.systems.get_handle(MAURASI).is_none(),
        "cold origin solar system must stay unspawned (`#1542`)"
    );
    assert_dest_checkpoint_persists_after_gm_teleport(
        &ctx,
        &outcome.dest_handle,
        ship_id,
        PERIMETER,
        pre_epoch + 1,
    )
    .await;
}
