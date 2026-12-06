//! Dogma Engine & Combat integration tests (DG-4, DG-5, C-1, C-2).
//!
//! Covers:
//! - DG-4: Module activation cycles, capacitor recharge ODE & stability, overheat & rack heat damage,
//!         shield booster & armor repairer cycle healing, and reactivation delay.
//! - DG-5: Combat target locking state machine, racial sensor strengths, ECM jam chance & lock break,
//!         sensor dampeners, target painters, tracking disruptors, stasis webifiers, warp disruptors & scramblers.
//! - C-1: Turret tracking formula, wrecking shots, and missile flight time & damage application.
//! - C-2: Dogma-initialized CombatState, 4-channel resonance HP deduction, and OnDamageStateChange notifications.


use crate::common;

use eve_db::{InventoryFlag, InventoryItemRecord};
use eve_destiny::{
    Ball, DVec3, MovementMode, TargetLock,
};
use eve_dogma::*;
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use std::collections::HashMap;

fn seed_test_item(
    ctx: &ServerContext,
    item_id: i64,
    type_id: u32,
    owner_id: i64,
    location_id: i64,
    flag: InventoryFlag,
    quantity: i32,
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
                singleton: true,
                version: 1,
                dynamic_attributes: HashMap::new(),
                source_mutaplasmid_id: None,
                insured_payout_isk: 0.0,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
            },
        );
    });
}

fn grant_skills(ctx: &ServerContext, char_id: i64, skills: &[(u32, u8)]) {
    ctx.db.with_mut_snapshot(|snap| {
        let entry = snap.skills.entry(char_id).or_default();
        for &(skill_id, level) in skills {
            entry.insert(
                skill_id,
                eve_db::TrainedSkillRecord {
                    type_id: skill_id,
                    level,
                    skill_points: 256_000.0,
                },
            );
        }
    });
}

fn grant_all_required_skills_for_type(ctx: &ServerContext, char_id: i64, type_id: u32) {
    let Some(t) = ctx.sde.types.get(&type_id) else {
        return;
    };
    let pairs = [
        (eve_sde::attr_ids::REQUIRED_SKILL_1, eve_sde::attr_ids::REQUIRED_SKILL_1_LEVEL),
        (eve_sde::attr_ids::REQUIRED_SKILL_2, eve_sde::attr_ids::REQUIRED_SKILL_2_LEVEL),
        (eve_sde::attr_ids::REQUIRED_SKILL_3, eve_sde::attr_ids::REQUIRED_SKILL_3_LEVEL),
    ];
    ctx.db.with_mut_snapshot(|snap| {
        let entry = snap.skills.entry(char_id).or_default();
        for (s_attr, l_attr) in pairs {
            if let Some(&sid_f) = t.default_attributes.get(&s_attr) {
                let sid = sid_f as u32;
                if sid > 0 {
                    let lvl = t
                        .default_attributes
                        .get(&l_attr)
                        .copied()
                        .unwrap_or(5.0)
                        .max(5.0) as u8;
                    entry.insert(
                        sid,
                        eve_db::TrainedSkillRecord {
                            type_id: sid,
                            level: lvl,
                            skill_points: 256_000.0,
                        },
                    );
                }
            }
        }
    });
}

pub(crate) fn extract_item_attr(info_rep: &PyRep, attr_id: i64) -> f64 {
    let attrs = info_rep.dict_get("attributes").expect("attributes dict in ItemGetInfo");
    if let PyRep::Dict(entries) = attrs {
        for (k, v) in entries {
            if k.as_i64() == Some(attr_id) {
                return v.as_f64().unwrap_or(0.0);
            }
        }
    }
    0.0
}

async fn stop_undocked_ship(
    ctx: &ServerContext,
    sess: &mut SessionState,
    sys_id: u32,
    sys: &eve_server::system_actor::SystemHandle,
    ship_id: i64,
) -> Ball {
    let kw = HashMap::new();
    let bind_res = ctx
        .dispatch_rpc(
            sess,
            "beyonce",
            None,
            "MachoBindObject",
            &[PyRep::Integer(i64::from(sys_id)), PyRep::None],
            &kw,
            None,
        )
        .await
        .expect("MachoBindObject beyonce");
    let beyonce_oid = eve_testkit::client_harness::extract_bound_id_from_wire_rep(&bind_res)
        .unwrap_or_else(|| panic!("unexpected MachoBindObject response: {bind_res:?}"));
    ctx.dispatch_rpc(sess, "beyonce", Some(beyonce_oid), "CmdStop", &[], &kw, None)
        .await
        .expect("CmdStop after Undock");
    // Drain Scorpion deceleration so repeated EWAR/Burst step_manual calls never drift out of range.
    sys.step_manual(300.0).await.unwrap();
    sys.get_ball_snapshot(ship_id)
        .await
        .unwrap()
        .expect("ship ball in space")
        .1
}

#[tokio::test]
async fn test_dg5_targeting_state_machine_sensor_strength_and_ewar() {
    // parity: plan:DG-5, feat:dogma.targeting-ships-sensor-strength, feat:modules.ecm, feat:modules.burst-jammer, feat:modules.sensor-dampener, feat:modules.tracking-disruptor, feat:modules.target-painter, rpc:charUnboundMgr.SelectCharacterID
    eve_testkit::attest(&["feat:dogma.targeting-ships-sensor-strength", "feat:modules.ecm", "feat:modules.burst-jammer", "feat:modules.sensor-dampener", "feat:modules.tracking-disruptor", "feat:modules.target-painter"]);
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let kw = HashMap::new();
    let mut sess = SessionState::new(4103);
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(90_000_001)], &kw, None).await
    .expect("SelectCharacterID");

    let char_id = 90_000_001i64;
    let ship_id = 100_000_001i64;
    let station_id = 60_003_760i64;

    // Upgrade attacker hull to Scorpion (640, group 27 Battleship, 8 MedSlots) while docked
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ship_item) = snap.items.get_mut(&ship_id) {
            ship_item.type_id = 640;
        }
    });
    ctx.invalidate_ship_fitting(ship_id);
    for tid in [
        640u32, 1957, 580, 2108, 37543, 1968, 12709, 29005, 29007, 40334, 40335, 29013, 29015,
        2889, 499, 210,
    ] {
        grant_all_required_skills_for_type(&ctx, char_id, tid);
    }
    grant_skills(&ctx, char_id, &[
        (3426, 5), // CPU Management
        (3413, 5), // Power Grid Management
        (3418, 5), // Capacitor Management
        (3417, 5), // Capacitor Systems Operation
        (3427, 5), // Electronic Warfare
        (3435, 5), // Weapon Disruption
        (28164, 5), // Thermodynamics
    ]);

    // 1. Verify Racial Sensor Strengths across all 4 factions (feat:dogma.targeting-ships-sensor-strength)
    // Caldari Merlin (603): Gravimetric (211) = 11.0
    let merlin_state = DogmaItemState::from_sde(1, 603, &ctx.sde);
    let (m_type, m_strength) = get_ship_sensor_strength(&merlin_state, &ctx.sde);
    assert_eq!(m_type, ShipSensorType::Gravimetric);
    assert_eq!(m_strength, 11.0);

    // Minmatar Rifter (587): Ladar (209) = 8.0
    let rifter_state = DogmaItemState::from_sde(2, 587, &ctx.sde);
    let (r_type, r_strength) = get_ship_sensor_strength(&rifter_state, &ctx.sde);
    assert_eq!(r_type, ShipSensorType::Ladar);
    assert_eq!(r_strength, 8.0);

    // Gallente Tristan (593): Magnetometric (210) = 9.0
    let tristan_state = DogmaItemState::from_sde(3, 593, &ctx.sde);
    let (t_type, t_strength) = get_ship_sensor_strength(&tristan_state, &ctx.sde);
    assert_eq!(t_type, ShipSensorType::Magnetometric);
    assert_eq!(t_strength, 9.0);

    // Amarr Executioner (589): Radar (208) = 8.0
    let exec_state = DogmaItemState::from_sde(4, 589, &ctx.sde);
    let (e_type, e_strength) = get_ship_sensor_strength(&exec_state, &ctx.sde);
    assert_eq!(e_type, ShipSensorType::Radar);
    assert_eq!(e_strength, 8.0);

    // 2. Verify ECM Jammer & Burst Jammer fitting and activation via dogmaIM.Activate (feat:modules.ecm)
    let ecm_item = DogmaItemState::from_sde(5, 1957, &ctx.sde);
    let jam_opt = compute_ecm_jam_against_ship(&ecm_item, &merlin_state, 10_000.0, &ctx.sde);
    assert!((jam_opt - 0.20).abs() < 1e-4);
    let jam_falloff = compute_ecm_jam_against_ship(&ecm_item, &merlin_state, 19_200.0 + 18_000.0, &ctx.sde);
    assert!((jam_falloff - 0.10).abs() < 1e-4);

    // Fit Multispectral ECM I (1957), Burst Jammer I (580), Tracking Disruptor I (2108), and Guidance Disruptor I (37543) via invbroker.Add
    let ecm_mod_id = 100_000_931i64;
    let burst_mod_id = 100_000_932i64;
    let td_mod_id = 100_000_933i64;
    let gd_mod_id = 100_000_934i64;
    let damp_mod_id = 100_000_921i64;
    let tp_mod_id = 100_000_922i64;
    seed_test_item(&ctx, ecm_mod_id, 1957, char_id, station_id, InventoryFlag::Hangar, 1);
    seed_test_item(&ctx, burst_mod_id, 580, char_id, station_id, InventoryFlag::Hangar, 1);
    seed_test_item(&ctx, td_mod_id, 2108, char_id, station_id, InventoryFlag::Hangar, 1);
    seed_test_item(&ctx, gd_mod_id, 37543, char_id, station_id, InventoryFlag::Hangar, 1);
    seed_test_item(&ctx, damp_mod_id, 1968, char_id, station_id, InventoryFlag::Hangar, 1);
    seed_test_item(&ctx, tp_mod_id, 12709, char_id, station_id, InventoryFlag::Hangar, 1);

    let opt_script_id = 100_000_935i64;
    let trk_script_id = 100_000_936i64;
    let m_rng_script_id = 100_000_937i64;
    let m_prec_script_id = 100_000_938i64;
    let damp_rng_script_id = 100_000_923i64;
    let damp_scan_script_id = 100_000_924i64;
    seed_test_item(&ctx, opt_script_id, 29005, char_id, ship_id, InventoryFlag::Cargo, 1);
    seed_test_item(&ctx, trk_script_id, 29007, char_id, ship_id, InventoryFlag::Cargo, 1);
    seed_test_item(&ctx, m_rng_script_id, 40334, char_id, ship_id, InventoryFlag::Cargo, 1);
    seed_test_item(&ctx, m_prec_script_id, 40335, char_id, ship_id, InventoryFlag::Cargo, 1);
    seed_test_item(&ctx, damp_rng_script_id, 29015, char_id, ship_id, InventoryFlag::Cargo, 1);
    seed_test_item(&ctx, damp_scan_script_id, 29013, char_id, ship_id, InventoryFlag::Cargo, 1);

    for (mid, flag) in [
        (ecm_mod_id, InventoryFlag::MedSlot0),
        (burst_mod_id, InventoryFlag::MedSlot1),
        (td_mod_id, InventoryFlag::MedSlot2),
        (gd_mod_id, InventoryFlag::MedSlot3),
        (damp_mod_id, InventoryFlag::MedSlot4),
        (tp_mod_id, InventoryFlag::MedSlot5),
    ] {
        ctx.dispatch_rpc(
            &mut sess,
            "invbroker",
            None,
            "Add",
            &[
                PyRep::Integer(mid),
                PyRep::Integer(ship_id),
                PyRep::Integer(flag as i64),
            ],
            &kw,
            None,
        )
        .await
        .expect("Fit EWAR module into MedSlot via invbroker.Add");
    }

    // Undock into solar system 30_000_142
    ctx.dispatch_rpc(&mut sess, "stationSvc", None, "Undock", &[], &kw, None)
        .await
        .expect("Undock");

    let sys_id = sess.solar_system_id.expect("solar_system_id after Undock");
    let sys = ctx.systems.get_or_spawn(sys_id);
    let ship_ball = stop_undocked_ship(&ctx, &mut sess, sys_id, &sys, ship_id).await;

    // Seed target ship (victim_id) fitted with 200mm AutoCannon II (2889) and Light Missile Launcher I (499) + Scourge Light Missile (210)
    let target_char_id = 90_000_002i64;
    for tid in [587u32, 2889, 499, 210] {
        grant_all_required_skills_for_type(&ctx, target_char_id, tid);
    }
    grant_skills(&ctx, target_char_id, &[
        (3426, 5), // CPU Management
        (3413, 5), // Power Grid Management
    ]);
    let victim_id = 100_000_940i64;
    let target_turret_id = 100_000_941i64;
    let target_launcher_id = 100_000_942i64;
    let target_missile_id = 100_000_943i64;
    seed_test_item(&ctx, victim_id, 587, target_char_id, sys_id as i64, InventoryFlag::None, 1);
    seed_test_item(&ctx, target_turret_id, 2889, target_char_id, victim_id, InventoryFlag::HiSlot0, 1);
    seed_test_item(&ctx, target_launcher_id, 499, target_char_id, victim_id, InventoryFlag::HiSlot1, 1);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            target_missile_id,
            InventoryItemRecord {
                item_id: target_missile_id,
                type_id: 210, // Scourge Light Missile
                owner_id: target_char_id,
                location_id: victim_id,
                flag: InventoryFlag::HiSlot1,
                quantity: 40,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    // Spawn victim_id at 5 km (inside 10 km Burst Jammer range) and far_id at 25 km (outside 10 km Burst Jammer range)
    let far_id = 100_000_945i64;
    sys.spawn_ball(Ball {
        id: victim_id,
        type_id: 587,
        position: ship_ball.position + DVec3::new(5_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 365.0,
        inertia: 3.2,
        mass: 1_350_000.0,
        radius: 35.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    })
    .await
    .expect("spawn victim ball");
    sys.spawn_ball(Ball {
        id: far_id,
        type_id: 587,
        position: ship_ball.position + DVec3::new(25_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 365.0,
        inertia: 3.2,
        mass: 1_350_000.0,
        radius: 35.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    })
    .await
    .expect("spawn far ball");

    // Lock victim_id from attacker ship_id, and give victim_id locks on both jammer ship_id and non-jammer far_id
    sys.add_target_lock(
        ship_id,
        TargetLock {
            target_id: victim_id,
            lock_time_ms: 1000.0,
            remaining_lock_ms: 0.0,
            locked: true,
            max_range_m: Some(50_000.0),
        },
    )
    .await
    .unwrap();
    for tid in [ship_id, far_id] {
        sys.add_target_lock(
            victim_id,
            TargetLock {
                target_id: tid,
                lock_time_ms: 1000.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: Some(50_000.0),
            },
        )
        .await
        .unwrap();
    }
    assert_eq!(sys.get_target_locks(victim_id).await.unwrap().len(), 2);

    // Activate Multispectral ECM I (1957) on victim_id via dogmaIM.Activate until probabilistic CSPRNG jam roll lands
    let mut ecm_jammed = false;
    for _ in 0..100 {
        ctx.dispatch_rpc(
            &mut sess,
            "dogmaIM",
            None,
            "Activate",
            &[
                PyRep::Integer(ecm_mod_id),
                PyRep::String("targetHostile".into()),
                PyRep::Integer(victim_id),
                PyRep::Integer(1),
            ],
            &kw,
            None,
        )
        .await
        .expect("Activate Multispectral ECM I via dogmaIM.Activate");
        let jammed_s = sys
            .get_combat_state(victim_id)
            .await
            .unwrap()
            .unwrap()
            .ecm_jammed_remaining_s;
        ctx.dispatch_rpc(
            &mut sess,
            "dogmaIM",
            None,
            "Deactivate",
            &[
                PyRep::Integer(ecm_mod_id),
                PyRep::String("targetHostile".into()),
            ],
            &kw,
            None,
        )
        .await
        .expect("Deactivate Multispectral ECM I");
        if jammed_s > 0.0 {
            ecm_jammed = true;
            break;
        }
        sys.step_manual(21.0).await.unwrap();
        sys.set_capacitor(ship_id, 5_000.0).await.unwrap();
    }
    assert!(
        ecm_jammed,
        "Victim must be ECM-jammed after Multispectral ECM I activation"
    );
    let locks_after_jam = sys.get_target_locks(victim_id).await.unwrap();
    assert_eq!(
        locks_after_jam.iter().map(|l| l.target_id).collect::<Vec<_>>(),
        vec![ship_id],
        "Targeted Multispectral ECM I activation must break non-jammer locks while retaining jammer lock"
    );

    // Verify 20-second ECM jam duration and targeting lockout across system steps (feat:modules.ecm)
    let initial_jam_rem = sys
        .get_combat_state(victim_id)
        .await
        .unwrap()
        .unwrap()
        .ecm_jammed_remaining_s;
    assert!(
        (initial_jam_rem - 20.0).abs() < 1e-4,
        "Successful ECM jam must apply a 20.0s jam timer, got {initial_jam_rem}"
    );
    let mut victim_sess = SessionState::new(4104);
    victim_sess.user_id = Some(2);
    victim_sess.character_id = Some(target_char_id);
    victim_sess.ship_id = Some(victim_id);
    victim_sess.solar_system_id = Some(sys_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&target_char_id) {
            ch.active_ship_id = victim_id;
            ch.solar_system_id = sys_id;
        }
    });
    let lock_while_jammed = ctx
        .dispatch_rpc(
            &mut victim_sess,
            "dogmaIM",
            None,
            "AddTarget",
            &[PyRep::Integer(far_id)],
            &kw,
            None,
        )
        .await;
    assert!(
        lock_while_jammed.is_err(),
        "Victim must not be able to lock non-jammer targets during the 20s ECM jam window"
    );
    sys.step_manual(10.0).await.unwrap();
    let mid_jam_rem = sys
        .get_combat_state(victim_id)
        .await
        .unwrap()
        .unwrap()
        .ecm_jammed_remaining_s;
    assert!(
        (mid_jam_rem - 10.0).abs() < 1e-4,
        "After 10s, ECM jam timer must have 10.0s remaining, got {mid_jam_rem}"
    );
    assert!(
        ctx.dispatch_rpc(
            &mut victim_sess,
            "dogmaIM",
            None,
            "AddTarget",
            &[PyRep::Integer(far_id)],
            &kw,
            None,
        )
        .await
        .is_err(),
        "Victim must still be blocked from locking non-jammers at 10s into the 20s ECM jam window"
    );
    sys.step_manual(10.0).await.unwrap();
    let expired_jam_rem = sys
        .get_combat_state(victim_id)
        .await
        .unwrap()
        .unwrap()
        .ecm_jammed_remaining_s;
    assert!(
        expired_jam_rem.abs() < 1e-4,
        "After 20s, ECM jam timer must expire to 0.0s, got {expired_jam_rem}"
    );
    ctx.dispatch_rpc(
        &mut victim_sess,
        "dogmaIM",
        None,
        "AddTarget",
        &[PyRep::Integer(far_id)],
        &kw,
        None,
    )
    .await
    .expect("Victim must be able to lock targets again once the 20s ECM jam expires");
    let _ = sys.clear_target_locks(victim_id).await;

    // Re-lock from both victim_id (5 km) and far_id (25 km)
    sys.add_target_lock(
        victim_id,
        TargetLock {
            target_id: ship_id,
            lock_time_ms: 1000.0,
            remaining_lock_ms: 0.0,
            locked: true,
            max_range_m: Some(50_000.0),
        },
    )
    .await
    .unwrap();
    sys.add_target_lock(
        far_id,
        TargetLock {
            target_id: ship_id,
            lock_time_ms: 1000.0,
            remaining_lock_ms: 0.0,
            locked: true,
            max_range_m: Some(50_000.0),
        },
    )
    .await
    .unwrap();

    // Activate Burst Jammer I (580, ecmBurstRange = 10,000m) via dogmaIM.Activate until probabilistic CSPRNG jam roll lands on victim_id (5 km)
    let mut burst_jammed = false;
    for _ in 0..100 {
        ctx.dispatch_rpc(
            &mut sess,
            "dogmaIM",
            None,
            "Activate",
            &[
                PyRep::Integer(burst_mod_id),
                PyRep::String("ecmBurst".into()),
                PyRep::None,
                PyRep::Integer(1),
            ],
            &kw,
            None,
        )
        .await
        .expect("Activate Burst Jammer I via dogmaIM.Activate");
        assert_eq!(
            sys.get_target_locks(far_id).await.unwrap().len(),
            1,
            "Burst Jammer I must NOT break locks on targets outside its 10km ecmBurstRange (far_id at 25km)"
        );
        assert_eq!(
            sys.get_combat_state(far_id)
                .await
                .unwrap()
                .unwrap()
                .ecm_jammed_remaining_s,
            0.0,
            "far_id at 25km must not be jammed by 10km Burst Jammer I"
        );
        let jammed_s = sys
            .get_combat_state(victim_id)
            .await
            .unwrap()
            .unwrap()
            .ecm_jammed_remaining_s;
        ctx.dispatch_rpc(
            &mut sess,
            "dogmaIM",
            None,
            "Deactivate",
            &[
                PyRep::Integer(burst_mod_id),
                PyRep::String("ecmBurst".into()),
            ],
            &kw,
            None,
        )
        .await
        .expect("Deactivate Burst Jammer I");
        if jammed_s > 0.0 || sys.get_target_locks(victim_id).await.unwrap().is_empty() {
            burst_jammed = true;
            break;
        }
        sys.step_manual(31.0).await.unwrap();
        sys.set_capacitor(ship_id, 5_000.0).await.unwrap();
    }
    assert!(
        burst_jammed,
        "Victim at 5km must be jammed by Burst Jammer I"
    );
    assert_eq!(
        sys.get_target_locks(victim_id).await.unwrap().len(),
        0,
        "Burst Jammer I must break locks on targets within its 10km ecmBurstRange (victim at 5km)"
    );

    crate::dogma_ewar_disruptors::verify_ewar_disruptors_painter_and_locks(
        &ctx, &mut sess, &mut victim_sess, ship_id, victim_id, damp_mod_id, damp_rng_script_id, damp_scan_script_id,
        td_mod_id, gd_mod_id, tp_mod_id, opt_script_id, trk_script_id,
        m_rng_script_id, m_prec_script_id, target_turret_id, target_launcher_id,
    ).await;
}

#[tokio::test]
async fn test_targeted_ecm_no_zero_time_reroll_and_early_stop_clears_jam() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let kw = HashMap::new();
    let mut sess = SessionState::new(4104);
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(90_000_001)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID");

    let char_id = 90_000_001i64;
    let ship_id = 100_000_001i64;
    let station_id = 60_003_760i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ship_item) = snap.items.get_mut(&ship_id) {
            ship_item.type_id = 640; // Scorpion
        }
    });
    ctx.invalidate_ship_fitting(ship_id);
    for tid in [640u32, 1957, 587] {
        grant_all_required_skills_for_type(&ctx, char_id, tid);
    }
    grant_skills(
        &ctx,
        char_id,
        &[
            (3426, 5), // CPU Management
            (3413, 5), // Power Grid Management
            (3418, 5), // Capacitor Management
            (3417, 5), // Capacitor Systems Operation
            (3427, 5), // Electronic Warfare
        ],
    );

    let ecm_a = 100_991_011i64;
    let ecm_b = 100_991_012i64;
    for mid in [ecm_a, ecm_b] {
        seed_test_item(&ctx, mid, 1957, char_id, station_id, InventoryFlag::Hangar, 1);
    }
    for (mid, flag) in [(ecm_a, InventoryFlag::MedSlot0), (ecm_b, InventoryFlag::MedSlot1)] {
        ctx.dispatch_rpc(
            &mut sess,
            "invbroker",
            None,
            "Add",
            &[PyRep::Integer(mid), PyRep::Integer(ship_id), PyRep::Integer(flag as i64)],
            &kw,
            None,
        )
        .await
        .expect("fit ECM module");
    }
    // Start ecm_a with 0.0 jam strength to verify missed roll cannot be spammed at dt = 0.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(item) = snap.items.get_mut(&ecm_a) {
            for attr in 238u16..=241 {
                item.dynamic_attributes.insert(attr, 0.0);
            }
        }
    });
    ctx.invalidate_ship_fitting(ship_id);

    ctx.dispatch_rpc(&mut sess, "stationSvc", None, "Undock", &[], &kw, None)
        .await
        .expect("Undock");
    let sys_id = sess.solar_system_id.expect("solar_system_id after Undock");
    let sys = ctx.systems.get_or_spawn(sys_id);
    let ship_ball = stop_undocked_ship(&ctx, &mut sess, sys_id, &sys, ship_id).await;

    let victim_id = 100_991_001i64;
    let ally_id = 100_991_002i64;
    let victim_char = 90_000_002i64;
    seed_test_item(&ctx, victim_id, 587, victim_char, sys_id as i64, InventoryFlag::None, 1);
    for (bid, x_off) in [(victim_id, 5_000.0), (ally_id, 10_000.0)] {
        sys.spawn_ball(Ball {
            id: bid,
            type_id: 587,
            position: ship_ball.position + DVec3::new(x_off, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 365.0,
            inertia: 3.2,
            mass: 1_350_000.0,
            radius: 35.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await
        .expect("spawn ball");
    }
    let add_lock = |src, dst| {
        let lock = TargetLock {
            target_id: dst,
            lock_time_ms: 1000.0,
            remaining_lock_ms: 0.0,
            locked: true,
            max_range_m: Some(50_000.0),
        };
        sys.add_target_lock(src, lock)
    };
    add_lock(ship_id, victim_id).await.unwrap();
    add_lock(victim_id, ship_id).await.unwrap();
    add_lock(victim_id, ally_id).await.unwrap();

    // 1. Missed ECM activation red-cycles on Deactivate and blocks dt = 0 re-rolls via both Deactivate and TakeModuleOffline.
    ctx.dispatch_rpc(
        &mut sess,
        "dogmaIM",
        None,
        "Activate",
        &[
            PyRep::Integer(ecm_a),
            PyRep::String("targetHostile".into()),
            PyRep::Integer(victim_id),
            PyRep::Integer(1),
        ],
        &kw,
        None,
    )
    .await
    .expect("Activate ecm_a (miss roll)");
    assert_eq!(
        sys.get_combat_state(victim_id).await.unwrap().unwrap().ecm_jammed_remaining_s,
        0.0
    );
    ctx.dispatch_rpc(
        &mut sess,
        "dogmaIM",
        None,
        "Deactivate",
        &[PyRep::Integer(ecm_a), PyRep::String("targetHostile".into())],
        &kw,
        None,
    )
    .await
    .expect("Deactivate ecm_a (red-cycle)");
    assert_eq!(
        sys.update_module_overload(ship_id, ecm_a, false).await,
        Ok(true),
        "Targeted ECM Deactivate must red-cycle until cycle end rather than aborting at t = 0"
    );
    let reroll_err = ctx
        .dispatch_rpc(
            &mut sess,
            "dogmaIM",
            None,
            "Activate",
            &[
                PyRep::Integer(ecm_a),
                PyRep::String("targetHostile".into()),
                PyRep::Integer(victim_id),
                PyRep::Integer(1),
            ],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(reroll_err.code, "ModuleReactivationDelay");

    ctx.dispatch_rpc(
        &mut sess,
        "dogmaIM",
        None,
        "TakeModuleOffline",
        &[PyRep::Integer(ship_id), PyRep::Integer(ecm_a)],
        &kw,
        None,
    )
    .await
    .expect("TakeModuleOffline ecm_a");
    ctx.dispatch_rpc(
        &mut sess,
        "dogmaIM",
        None,
        "SetModuleOnline",
        &[PyRep::Integer(ship_id), PyRep::Integer(ecm_a)],
        &kw,
        None,
    )
    .await
    .expect("SetModuleOnline ecm_a");
    let offline_reroll_err = ctx
        .dispatch_rpc(
            &mut sess,
            "dogmaIM",
            None,
            "Activate",
            &[
                PyRep::Integer(ecm_a),
                PyRep::String("targetHostile".into()),
                PyRep::Integer(victim_id),
                PyRep::Integer(1),
            ],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(offline_reroll_err.code, "ModuleReactivationDelay");

    // 2. Boost both ECMs to 100% jam chance, verify early stop clears active jam and preserves second ECM jam.
    sys.step_manual(21.0).await.unwrap();
    sys.set_capacitor(ship_id, 5_000.0).await.unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        for mid in [ecm_a, ecm_b] {
            if let Some(item) = snap.items.get_mut(&mid) {
                for attr in 238u16..=241 {
                    item.dynamic_attributes.insert(attr, 1_000.0);
                }
            }
        }
    });
    ctx.invalidate_ship_fitting(ship_id);

    ctx.dispatch_rpc(
        &mut sess,
        "dogmaIM",
        None,
        "Activate",
        &[
            PyRep::Integer(ecm_a),
            PyRep::String("targetHostile".into()),
            PyRep::Integer(victim_id),
            PyRep::Integer(1),
        ],
        &kw,
        None,
    )
    .await
    .expect("Activate deterministic ecm_a");
    let jammed_cs = sys.get_combat_state(victim_id).await.unwrap().unwrap();
    assert!(jammed_cs.ecm_jammed_remaining_s > 0.0);
    assert_eq!(jammed_cs.ecm_jammed_by, vec![ship_id]);
    assert_eq!(
        sys.get_target_locks(victim_id)
            .await
            .unwrap()
            .into_iter()
            .map(|l| l.target_id)
            .collect::<Vec<_>>(),
        vec![ship_id]
    );

    let _ = ctx.drain_notifications_for_char(char_id);
    ctx.dispatch_rpc(
        &mut sess,
        "dogmaIM",
        None,
        "TakeModuleOffline",
        &[PyRep::Integer(ship_id), PyRep::Integer(ecm_a)],
        &kw,
        None,
    )
    .await
    .expect("TakeModuleOffline ecm_a clears its active jam");
    let cleared_cs = sys.get_combat_state(victim_id).await.unwrap().unwrap();
    assert_eq!(cleared_cs.ecm_jammed_remaining_s, 0.0);
    assert!(cleared_cs.ecm_jammed_by.is_empty());
    let end_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        end_notifs.iter().any(|n| n.event == "OnEwarEnd"),
        "Stopping ECM early must emit OnEwarEnd: {end_notifs:?}"
    );
    assert!(
        add_lock(victim_id, ally_id).await.is_ok(),
        "Unjammed victim must immediately be able to lock non-jammer targets again"
    );

    // 3. With both ecm_a and ecm_b active, stopping ecm_a keeps victim jammed by ecm_b until target unlock stops ecm_b.
    sys.set_capacitor(ship_id, 6_875.0).await.unwrap();
    ctx.dispatch_rpc(
        &mut sess,
        "dogmaIM",
        None,
        "SetModuleOnline",
        &[PyRep::Integer(ship_id), PyRep::Integer(ecm_a)],
        &kw,
        None,
    )
    .await
    .expect("Re-online ecm_a");
    sys.step_manual(21.0).await.unwrap();
    sys.set_capacitor(ship_id, 6_875.0).await.unwrap();
    for mid in [ecm_a, ecm_b] {
        ctx.dispatch_rpc(
            &mut sess,
            "dogmaIM",
            None,
            "Activate",
            &[
                PyRep::Integer(mid),
                PyRep::String("targetHostile".into()),
                PyRep::Integer(victim_id),
                PyRep::Integer(1),
            ],
            &kw,
            None,
        )
        .await
        .expect("Activate ecm module");
    }
    ctx.dispatch_rpc(
        &mut sess,
        "dogmaIM",
        None,
        "TakeModuleOffline",
        &[PyRep::Integer(ship_id), PyRep::Integer(ecm_a)],
        &kw,
        None,
    )
    .await
    .expect("TakeModuleOffline ecm_a while ecm_b active");
    let still_jammed = sys.get_combat_state(victim_id).await.unwrap().unwrap();
    assert!(
        still_jammed.ecm_jammed_remaining_s > 0.0,
        "Stopping ecm_a must not prematurely unjam victim still jammed by ecm_b"
    );
    assert_eq!(still_jammed.ecm_jammed_by, vec![ship_id]);

    assert!(sys.remove_target_lock(ship_id, victim_id).await.unwrap());
    let unjammed_after_unlock = sys.get_combat_state(victim_id).await.unwrap().unwrap();
    assert_eq!(unjammed_after_unlock.ecm_jammed_remaining_s, 0.0);
    assert!(unjammed_after_unlock.ecm_jammed_by.is_empty());
}
