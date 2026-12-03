//! Edge-case tests for `pve_homefront_sites` seeding, tier/scaling, and RPC error paths.

use super::*;
use crate::router::ServerContext;
use crate::services::pve_special_sites::with_pve_special_reg;
use eve_db::clock::VirtualServerClock;
use eve_db::WorldRepository;
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::{DungeonTemplate, SdeRegistry, SolarSystem};
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn dummy_system(sys_id: u32, sec: f64) -> SolarSystem {
    SolarSystem {
        solar_system_id: sys_id,
        constellation_id: 20_000_020,
        region_id: 10_000_002,
        name: format!("Sys-{sys_id}"),
        security_status: sec,
        radius: 1.0e11,
        galactic_pos_ly: [0.0; 3],
        planet_ids: Vec::new(),
        stations: Vec::new(),
        wormhole_class_id: None,
    }
}

#[test]
fn homefront_seeding_security_boundaries_templates_and_idempotency() {
    let mut base_sde = (*shared_sde()).clone();
    // Add boundary security systems: 0.44 (lowsec -> no homefront) and 0.45 (highsec -> 2 sites)
    base_sde.solar_systems.insert(30_900_044, dummy_system(30_900_044, 0.44));
    base_sde.solar_systems.insert(30_900_045, dummy_system(30_900_045, 0.45));
    // Ensure at least 2 archetype-70 dungeons exist in base_sde, and build a 1-template and 0-template SDE
    let mut single_tpl_sde = base_sde.clone();
    single_tpl_sde.dungeons.retain(|_, d| d.archetype_id != Some(70));
    single_tpl_sde.dungeons.insert(
        99_001,
        DungeonTemplate {
            dungeon_id: 99_001,
            name: "Single Homefront".into(),
            archetype_id: Some(70),
            faction_id: None,
            difficulty: Some(3),
        },
    );

    let mut zero_tpl_sde = single_tpl_sde.clone();
    zero_tpl_sde.dungeons.clear();

    // 0 templates -> inserts empty list
    let db0 = Arc::new(WorldRepository::new_empty());
    let ctx0 = ServerContext::with_sde_and_repository(Arc::new(zero_tpl_sde), db0);
    ctx0.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_400_000)));
    with_pve_special_reg(&ctx0, |reg| {
        crate::services::pve_homefront_lifecycle::seed_homefront_records_for_system_in_reg(
            &ctx0.sde,
            reg,
            30_900_045,
        );
        assert!(reg.homefront_sites[&30_900_045].is_empty());
    });

    // 1 template -> both sites share dungeon_id 99_001, distinct instance_ids, diff 3 ISK scaling
    let db1 = Arc::new(WorldRepository::new_empty());
    let ctx1 = ServerContext::with_sde_and_repository(Arc::new(single_tpl_sde), db1);
    ctx1.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_400_000)));
    with_pve_special_reg(&ctx1, |reg| {
        crate::services::pve_homefront_lifecycle::seed_homefront_records_for_system_in_reg(
            &ctx1.sde,
            reg,
            30_900_045,
        );
        let list = &reg.homefront_sites[&30_900_045];
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].dungeon_id, 99_001);
        assert_eq!(list[1].dungeon_id, 99_001);
        assert_eq!(list[0].instance_id, 30_900_045_i64 * 1000 + 1);
        assert_eq!(list[1].instance_id, 30_900_045_i64 * 1000 + 2);
        assert_eq!(list[0].base_pilot_isk, 15_000_000);
        assert_eq!(list[1].base_pilot_isk, 15_000_000);

        // Calling again is idempotent (early return on contains_key)
        reg.homefront_sites.get_mut(&30_900_045).unwrap()[0].completed = true;
        crate::services::pve_homefront_lifecycle::seed_homefront_records_for_system_in_reg(
            &ctx1.sde,
            reg,
            30_900_045,
        );
        assert!(reg.homefront_sites[&30_900_045][0].completed);

        // Lowsec boundary 0.44 and unknown system ID -> empty
        crate::services::pve_homefront_lifecycle::seed_homefront_records_for_system_in_reg(
            &ctx1.sde,
            reg,
            30_900_044,
        );
        assert!(reg.homefront_sites[&30_900_044].is_empty());
        crate::services::pve_homefront_lifecycle::seed_homefront_records_for_system_in_reg(
            &ctx1.sde,
            reg,
            30_999_999,
        );
        assert!(reg.homefront_sites[&30_999_999].is_empty());

        // init_homefront_sites seeds all HOMEFRONT_SYSTEMS
        init_homefront_sites(&ctx1, reg);
        for &sys in HOMEFRONT_SYSTEMS {
            assert!(reg.homefront_sites.contains_key(&sys));
        }
    });

    with_pve_special_reg(&ctx1, |reg| {
        reg.homefront_sites.get_mut(&30_900_045).unwrap()[0].completed = false;
    });

    // RPC with 1 template groups both instance IDs under the same dungeon_id and sorts them;
    // marking one completed omits it from GetHomefrontSiteInstances.
    let mut sess = SessionState::new(701);
    sess.user_id = Some(10);
    sess.character_id = Some(90_060_001);
    sess.solar_system_id = Some(30_900_045);

    let rep = handle_get_homefront_site_instances(&ctx1, &sess, &[PyRep::None]).unwrap();
    let PyRep::Dict(outer) = rep else { panic!("expected dict") };
    assert_eq!(outer[0].0, PyRep::Integer(30_900_045));
    let PyRep::List(inner) = &outer[0].1 else { panic!("expected inner list") };
    assert_eq!(inner.len(), 2);
    assert_eq!(
        inner[0].dict_get("instanceID"),
        Some(&PyRep::Integer(30_900_045_i64 * 1000 + 1))
    );
    assert_eq!(
        inner[1].dict_get("instanceID"),
        Some(&PyRep::Integer(30_900_045_i64 * 1000 + 2))
    );

    with_pve_special_reg(&ctx1, |reg| {
        reg.homefront_sites.get_mut(&30_900_045).unwrap()[0].completed = true;
    });
    let rep2 = handle_get_homefront_site_instances(&ctx1, &sess, &[]).unwrap();
    let PyRep::Dict(outer2) = rep2 else { panic!("expected dict") };
    let PyRep::List(inner2) = &outer2[0].1 else { panic!("expected inner list") };
    assert_eq!(inner2.len(), 1);
    assert_eq!(
        inner2[0].dict_get("instanceID"),
        Some(&PyRep::Integer(30_900_045_i64 * 1000 + 2))
    );
}

#[test]
fn homefront_rpc_auth_db_fallback_and_negative_system_errors() {
    let sde = shared_sde();
    let template_ch = WorldRepository::with_demo_seed()
        .with_snapshot(|s| s.characters[&90_000_001].clone());
    let db = Arc::new(WorldRepository::new_empty());
    db.with_mut_snapshot(|snap| {
        let mut ch = template_ch;
        ch.character_id = 90_070_001;
        ch.user_id = 70;
        ch.name = "HF Pilot".into();
        ch.corporation_id = 1_000_009;
        ch.solar_system_id = 30_000_142;
        ch.standings.clear();
        snap.characters.insert(90_070_001, ch);
    });
    let ctx = ServerContext::with_sde_and_repository(sde.clone(), db);
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_400_000)));

    // Unauthenticated session fails require_character
    let anon = SessionState::new(800);
    assert!(handle_get_homefront_site_instances(&ctx, &anon, &[]).is_err());

    // Negative system ID fails u32::try_from
    let mut sess = SessionState::new(801);
    sess.user_id = Some(70);
    sess.character_id = Some(90_070_001);
    assert_eq!(
        handle_get_homefront_site_instances(&ctx, &sess, &[PyRep::Integer(-5)])
            .unwrap_err()
            .code,
        "UnknownSolarSystem"
    );

    // Session with solar_system_id = None falls back to character's DB solar_system_id
    let rep = handle_get_homefront_site_instances(&ctx, &sess, &[]).unwrap();
    let PyRep::Dict(outer) = rep else { panic!("expected dict") };
    assert_eq!(outer[0].0, PyRep::Integer(30_000_142));
}

mod multi_role_edge_tests {
    use super::*;
    use crate::services::pve_homefront_sites::{
        activate_homefront_acceleration_gate, dread_assault_advance_siege,
        dread_assault_transfer_capacitor, emergency_aid_advance_defense,
        get_homefront_runtime_state, metaliminal_mine_mutanite, on_homefront_cap_warfare_event,
        on_homefront_combat_damage_event, on_homefront_remote_repair_event,
        on_homefront_warp_landed, raid_deliver_cargo_to_freighter,
        raid_tackle_and_destroy_hauler, record_homefront_combat_and_logistics,
        salvage_research_process_wreck, spawn_homefront_site_for_dungeon,
        stabilize_rift_neutralize_arrays, suspicious_signal_attack_relay,
        suspicious_signal_hack_array, traffic_stop_scan_and_intercept,
    };
    use crate::services::pve_special_sites_ops::resolve_homefront_archetype_blueprint;
    use eve_db::clock::VirtualServerClock;
    use eve_db::{InventoryFlag, InventoryItemRecord, IskCents, WorldRepository};
    use eve_destiny::{Ball, MovementMode};
    use eve_sde::{SolarSystemId, TypeId};
    use glam::DVec3;
    use std::sync::Arc;

    fn test_ctx_with_pilot(
        char_id: i64,
        ship_id: i64,
        ship_type_id: TypeId,
        sys_id: SolarSystemId,
    ) -> (ServerContext, SessionState) {
        let sde = super::shared_sde();
        let template_ch = WorldRepository::with_demo_seed()
            .with_snapshot(|s| s.characters[&90_000_001].clone());
        let db = Arc::new(WorldRepository::new_empty());
        db.with_mut_snapshot(|snap| {
            let mut ch = template_ch;
            ch.character_id = char_id;
            ch.user_id = 80;
            ch.solar_system_id = sys_id;
            ch.active_ship_id = ship_id;
            ch.balance = IskCents::from_isk(500_000);
            snap.characters.insert(char_id, ch);
            snap.items.insert(
                ship_id,
                InventoryItemRecord {
                    item_id: ship_id,
                    type_id: ship_type_id,
                    owner_id: char_id,
                    location_id: char_id,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
        });
        let ctx = ServerContext::with_sde_and_repository(sde, db);
        ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_400_000)));
        let mut sess = SessionState::new(80);
        sess.user_id = Some(80);
        sess.character_id = Some(char_id);
        sess.solar_system_id = Some(sys_id);
        sess.ship_id = Some(ship_id);
        (ctx, sess)
    }

    fn fit_module_in_ctx(
        ctx: &ServerContext,
        char_id: i64,
        ship_id: i64,
        mod_id: i64,
        mod_type_id: TypeId,
        flag: InventoryFlag,
        online: bool,
    ) {
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                mod_id,
                InventoryItemRecord {
                    item_id: mod_id,
                    type_id: mod_type_id,
                    owner_id: char_id,
                    location_id: ship_id,
                    flag,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            snap.module_online_states.insert(mod_id, online);
        });
    }

    #[tokio::test]
    async fn homefront_runtime_rejects_invalid_gates_roles_and_timeouts() {
        let jita: SolarSystemId = 30_000_142;

        // 1. Spawn validation: low-sec (Tama) & unknown/non-Homefront dungeon rejected
        let (ctx, mut sess_caracal) = test_ctx_with_pilot(930_001, 830_001, 621, jita);
        assert_eq!(
            spawn_homefront_site_for_dungeon(&ctx, 30_002_813, 10_347).unwrap_err().code,
            "InvalidHomefrontSecurity"
        );
        assert_eq!(
            spawn_homefront_site_for_dungeon(&ctx, jita, 999_999).unwrap_err().code,
            "UnknownDungeon"
        );

        let raid = spawn_homefront_site_for_dungeon(&ctx, jita, 10_347).unwrap();

        // Outer gate vs pocket separation + gate proximity enforcement (> 2500m rejected)
        assert!(!raid.pocket_spawned, "pocket must NOT spawn at site creation");
        assert!(raid.spawned_ball_ids.is_empty(), "no pocket balls before gate entry");
        let sys_h = ctx.systems.get_or_spawn(jita);
        assert!(sys_h.get_ball_snapshot(raid.outer_gate_ball_id).await.unwrap().is_some());
        assert!(on_homefront_warp_landed(&ctx, 930_001, jita, raid.site_position).await);
        assert!(!get_homefront_runtime_state(&ctx, raid.instance_id).unwrap().pocket_spawned);

        let _ = sys_h
            .spawn_ball(Ball {
                id: 830_001,
                type_id: 621,
                position: raid.site_position + DVec3::new(10_000.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 1.0,
                mass: 1_000_000.0,
                radius: 100.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            })
            .await;
        assert_eq!(
            activate_homefront_acceleration_gate(&ctx, &sess_caracal, raid.instance_id)
                .await
                .unwrap_err()
                .code,
            "OutsideGateActivationRange"
        );
        let _ = sys_h
            .set_ball_position(830_001, raid.site_position + DVec3::new(400.0, 0.0, 0.0))
            .await;

        // 2. Gate rejections: docked, wrong system, restricted ships (T2 Cerberus 11993, BC Drake 24698, Trig Vedmak 47270, Capsule 670, Praxis 47466 / Rattlesnake)
        sess_caracal.station_id = Some(60_003_760);
        assert_eq!(
            activate_homefront_acceleration_gate(&ctx, &sess_caracal, raid.instance_id).await.unwrap_err().code,
            "ShipDocked"
        );
        sess_caracal.station_id = None;
        assert_eq!(
            record_homefront_combat_and_logistics(&ctx, &sess_caracal, raid.instance_id, 1_500.0, 0.0).unwrap_err().code,
            "GateNotEntered"
        );

        for bad_tid in [11_993_u32, 24_698, 47_270, 670, 11_134] {
            let (bad_ctx, bad_sess) = test_ctx_with_pilot(930_002, 830_002, bad_tid, jita);
            let bad_raid = spawn_homefront_site_for_dungeon(&bad_ctx, jita, 10_347).unwrap();
            let bad_h = bad_ctx.systems.get_or_spawn(jita);
            let _ = bad_h
                .spawn_ball(Ball {
                    id: 830_002,
                    type_id: bad_tid,
                    position: bad_raid.site_position + DVec3::new(400.0, 0.0, 0.0),
                    velocity: DVec3::ZERO,
                    max_velocity: 300.0,
                    inertia: 1.0,
                    mass: 1_000_000.0,
                    radius: 50.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                })
                .await;
            assert_eq!(
                activate_homefront_acceleration_gate(&bad_ctx, &bad_sess, bad_raid.instance_id)
                    .await
                    .unwrap_err()
                    .code,
                "ShipRestrictedByGate",
                "ship type {bad_tid} must be rejected by 5-pilot gate"
            );
        }

        // 3-pilot site rejects Coercer Navy Issue (73789) and Caracal (621)
        let sal = spawn_homefront_site_for_dungeon(&ctx, jita, 10_713).unwrap();
        let _ = sys_h
            .set_ball_position(830_001, sal.site_position + DVec3::new(400.0, 0.0, 0.0))
            .await;
        assert_eq!(
            activate_homefront_acceleration_gate(&ctx, &sess_caracal, sal.instance_id).await.unwrap_err().code,
            "ShipRestrictedByGate"
        );

        // 3. Raid edge failures: untackled hauler escapes; Caracal (<3500 m3) blocked from cargo delivery; incomplete objectives blocked
        let _ = sys_h
            .set_ball_position(830_001, raid.site_position + DVec3::new(400.0, 0.0, 0.0))
            .await;
        activate_homefront_acceleration_gate(&ctx, &sess_caracal, raid.instance_id).await.unwrap();
        let ship_post_gate = sys_h.get_ball_snapshot(830_001).await.unwrap().unwrap().1.position;
        assert!(
            ship_post_gate.distance(raid.pocket_position) < 5_000.0,
            "gate activation must relocate pilot into Homefront pocket"
        );
        assert_eq!(
            raid_tackle_and_destroy_hauler(&ctx, &sess_caracal, raid.instance_id, false, 3_000.0)
                .unwrap_err()
                .code,
            "TargetEscaped"
        );
        raid_tackle_and_destroy_hauler(&ctx, &sess_caracal, raid.instance_id, true, 3_000.0).unwrap();
        assert_eq!(
            raid_deliver_cargo_to_freighter(&ctx, &sess_caracal, raid.instance_id).unwrap_err().code,
            "CargoCapacityTooSmall"
        );
        assert_eq!(
            complete_homefront_operation_and_pay(&ctx, &sess_caracal, raid.instance_id)
                .await
                .unwrap_err()
                .code,
            "ObjectivesIncomplete"
        );

        // 4. Metaliminal requires ONLINE Miner I / mining drone (offline module rejected)
        let met = spawn_homefront_site_for_dungeon(&ctx, jita, 10_312).unwrap();
        let _ = sys_h
            .set_ball_position(830_001, met.site_position + DVec3::new(400.0, 0.0, 0.0))
            .await;
        activate_homefront_acceleration_gate(&ctx, &sess_caracal, met.instance_id).await.unwrap();
        assert_eq!(
            metaliminal_mine_mutanite(&ctx, &sess_caracal, met.instance_id, 100, 0).unwrap_err().code,
            "MiningModuleRequired"
        );
        fit_module_in_ctx(&ctx, 930_001, 830_001, 830_001_01, 483, InventoryFlag::HiSlot0, false);
        assert_eq!(
            metaliminal_mine_mutanite(&ctx, &sess_caracal, met.instance_id, 100, 0).unwrap_err().code,
            "MiningModuleRequired"
        );

        // 4b. Salvage Research rejects Salvager I with <20% bonus, missing/offline Salvager, or missing/offline Data Analyzer
        let (ctx_sal, sess_sal) = test_ctx_with_pilot(930_010, 830_010, 16_236, jita);
        let sal2 = spawn_homefront_site_for_dungeon(&ctx_sal, jita, 10_713).unwrap();
        let _ = ctx_sal
            .systems
            .get_or_spawn(jita)
            .spawn_ball(Ball {
                id: 830_010,
                type_id: 16_236,
                position: sal2.site_position + DVec3::new(400.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 1.0,
                mass: 1_000_000.0,
                radius: 50.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            })
            .await;
        activate_homefront_acceleration_gate(&ctx_sal, &sess_sal, sal2.instance_id).await.unwrap();
        assert_eq!(
            salvage_research_process_wreck(&ctx_sal, &sess_sal, sal2.instance_id, 1, false).unwrap_err().code,
            "SalvagerModuleRequired"
        );
        fit_module_in_ctx(&ctx_sal, 930_010, 830_010, 830_010_01, 25_861, InventoryFlag::HiSlot0, true);
        assert_eq!(
            salvage_research_process_wreck(&ctx_sal, &sess_sal, sal2.instance_id, 1, false).unwrap_err().code,
            "InsufficientSalvageBonus"
        );
        ctx_sal.db.with_mut_snapshot(|snap| {
            snap.skills.entry(930_010).or_default().insert(
                25_863,
                eve_db::TrainedSkillRecord { type_id: 25_863, level: 4, skill_points: 45_255.0 },
            );
        });
        fit_module_in_ctx(&ctx_sal, 930_010, 830_010, 830_010_02, 22_175, InventoryFlag::MedSlot0, false);
        assert_eq!(
            salvage_research_process_wreck(&ctx_sal, &sess_sal, sal2.instance_id, 1, true).unwrap_err().code,
            "AnalyzerModuleOffline"
        );

        // 5. Dread Assault rejects early Siege & cap transfer during Siege
        let dread = spawn_homefront_site_for_dungeon(&ctx, jita, 10_320).unwrap();
        let _ = sys_h
            .set_ball_position(830_001, dread.site_position + DVec3::new(400.0, 0.0, 0.0))
            .await;
        activate_homefront_acceleration_gate(&ctx, &sess_caracal, dread.instance_id).await.unwrap();
        assert_eq!(
            dread_assault_advance_siege(&ctx, &sess_caracal, dread.instance_id, 30).unwrap_err().code,
            "DreadNotInSiegeMode"
        );
        dread_assault_transfer_capacitor(&ctx, &sess_caracal, dread.instance_id, 30_000.0, 0.0).unwrap();
        assert_eq!(
            dread_assault_transfer_capacitor(&ctx, &sess_caracal, dread.instance_id, 5_000.0, 0.0).unwrap_err().code,
            "DreadInSiegeMode"
        );

        // 6. Suspicious Signal rejects attacking relay before all 3 arrays are hacked (requires fitted online Data Analyzer)
        fit_module_in_ctx(&ctx, 930_001, 830_001, 830_001_02, 22_175, InventoryFlag::MedSlot0, true);
        let sig = spawn_homefront_site_for_dungeon(&ctx, jita, 10_309).unwrap();
        let _ = sys_h
            .set_ball_position(830_001, sig.site_position + DVec3::new(400.0, 0.0, 0.0))
            .await;
        activate_homefront_acceleration_gate(&ctx, &sess_caracal, sig.instance_id).await.unwrap();
        suspicious_signal_hack_array(&ctx, &sess_caracal, sig.instance_id, 0).unwrap();
        assert_eq!(
            suspicious_signal_attack_relay(&ctx, &sess_caracal, sig.instance_id, 50_000.0, 10).unwrap_err().code,
            "StructureInvulnerable"
        );

        // 7. Failure persistence across Err(OperationFailed): Emergency Aid protectee death & Traffic Stop collateral
        let aid = spawn_homefront_site_for_dungeon(&ctx, jita, 10_238).unwrap();
        let _ = sys_h
            .set_ball_position(830_001, aid.site_position + DVec3::new(400.0, 0.0, 0.0))
            .await;
        activate_homefront_acceleration_gate(&ctx, &sess_caracal, aid.instance_id).await.unwrap();
        assert_eq!(
            emergency_aid_advance_defense(&ctx, &sess_caracal, aid.instance_id, 0.0, 500_000.0, 10).unwrap_err().code,
            "OperationFailed"
        );
        assert!(
            get_homefront_runtime_state(&ctx, aid.instance_id).unwrap().failed,
            "Emergency Aid failure MUST persist in DB after Err(OperationFailed)"
        );
        assert_eq!(
            emergency_aid_advance_defense(&ctx, &sess_caracal, aid.instance_id, 1_000.0, 0.0, 10).unwrap_err().code,
            "OperationFailed"
        );

        let (ctx3, sess_frigate) = test_ctx_with_pilot(930_003, 830_003, 597, jita);
        let traf = spawn_homefront_site_for_dungeon(&ctx3, jita, 10_705).unwrap();
        let _ = ctx3
            .systems
            .get_or_spawn(jita)
            .spawn_ball(Ball {
                id: 830_003,
                type_id: 597,
                position: traf.site_position + DVec3::new(400.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 1.0,
                mass: 1_000_000.0,
                radius: 50.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            })
            .await;
        activate_homefront_acceleration_gate(&ctx3, &sess_frigate, traf.instance_id).await.unwrap();
        assert_eq!(
            traffic_stop_scan_and_intercept(&ctx3, &sess_frigate, traf.instance_id, 1, 3, 2_000.0).unwrap_err().code,
            "OperationFailed"
        );
        assert!(
            get_homefront_runtime_state(&ctx3, traf.instance_id).unwrap().failed,
            "Traffic Stop collateral failure MUST persist in DB after Err(OperationFailed)"
        );

        // NaN / Inf / out-of-range floats rejected across runtime & live hooks
        assert_eq!(
            record_homefront_combat_and_logistics(&ctx, &sess_caracal, sig.instance_id, f64::NAN, 0.0).unwrap_err().code,
            "InvalidArgument"
        );
        assert_eq!(
            stabilize_rift_neutralize_arrays(&ctx3, &sess_frigate, traf.instance_id, [f64::INFINITY, 0.0, 0.0, 0.0, 0.0], 10).unwrap_err().code,
            "InvalidArgument"
        );
        // Live event handlers silently sanitize NaN/negative inputs without mutating contributions
        on_homefront_combat_damage_event(&ctx, Some(930_001), 830_001, 999_999, f64::NAN).await;
        on_homefront_cap_warfare_event(&ctx, 930_001, jita, 999_999, f64::INFINITY, true).await;
        on_homefront_remote_repair_event(&ctx, 930_001, jita, 999_999, f64::NEG_INFINITY).await;

        let timed = spawn_homefront_site_for_dungeon(&ctx, jita, 10_347).unwrap();
        let _ = sys_h
            .set_ball_position(830_001, timed.site_position + DVec3::new(400.0, 0.0, 0.0))
            .await;
        activate_homefront_acceleration_gate(&ctx, &sess_caracal, timed.instance_id).await.unwrap();
        sys_h.step_manual((timed.blueprint.time_limit_secs + 5) as f64).await.unwrap();
        ctx.advance_secs(timed.blueprint.time_limit_secs + 5);
        assert_eq!(
            record_homefront_combat_and_logistics(&ctx, &sess_caracal, timed.instance_id, 1_000.0, 0.0)
                .unwrap_err()
                .code,
            "OperationTimedOut"
        );

        // 8. Exordium halving verified against SDE starter school system (if present)
        if let Some(ex_sys) = ctx
            .sde
            .schools
            .values()
            .map(|s| s.solar_system_id)
            .find(|&sid| sid != jita)
        {
            let ex_bp = resolve_homefront_archetype_blueprint(&ctx.sde, 10_347, "Raid", ex_sys, 2);
            if ex_bp.is_exordium_system {
                assert_eq!(ex_bp.base_pilot_isk, 7_500_000);
            }
        }
    }

    #[tokio::test]
    async fn homefront_gate_fail_closed_inventory_cycle_rollover_and_unentered_guards() {
        use crate::services::inventory_fitting::fitting_mining_lasers::handle_mining_and_deactivate;
        use crate::services::inventory_fitting::fitting_module_cycles::{
            execute_pending_cycle_actions, handle_module_cycles,
        };
        use crate::services::pve_homefront_sites::{
            on_homefront_cap_warfare_event_sync, on_homefront_cargo_scanned,
            on_homefront_combat_damage_event_sync, on_homefront_entity_destroyed_core,
            on_homefront_inventory_event, on_homefront_item_moved, on_homefront_ore_mined,
            on_homefront_remote_repair_event_sync, on_homefront_structure_hacked,
            on_homefront_wreck_salvaged, tick_homefront_operations_sync,
            validate_homefront_salvage_attempt,
        };
        use eve_db::{HomefrontProgressRecord, TrainedSkillRecord};
        use eve_destiny::{CombatState, TargetLock};
        use eve_sde::attr_ids;
        use std::collections::HashMap;

        let sys_id = 30_000_142_u32;

        // 1. Fail-closed gate checks: NotInSpace, ShipNotInSpace, GateNotFound
        let (ctx, mut gate_sess) = test_ctx_with_pilot(970_001, 870_001, 620, sys_id);
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let raid_gate = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid gate check");
        let saved_sys = gate_sess.solar_system_id;
        gate_sess.solar_system_id = None;
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&970_001) {
                ch.solar_system_id = 0;
            }
        });
        let err_not_in_space = activate_homefront_acceleration_gate(&ctx, &gate_sess, raid_gate.instance_id)
            .await
            .expect_err("solar_system_id=None must fail closed with NotInSpace");
        assert_eq!(err_not_in_space.code, "NotInSpace");

        gate_sess.solar_system_id = saved_sys;
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&970_001) {
                ch.solar_system_id = sys_id;
            }
        });
        let err_ship_missing = activate_homefront_acceleration_gate(&ctx, &gate_sess, raid_gate.instance_id)
            .await
            .expect_err("missing ship ball must fail closed with ShipNotInSpace");
        assert_eq!(err_ship_missing.code, "ShipNotInSpace");

        sys_h
            .spawn_ball(Ball {
                id: 870_001,
                type_id: 620,
                position: raid_gate.site_position + DVec3::new(300.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 200.0,
                inertia: 0.5,
                mass: 10_000_000.0,
                radius: 100.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            })
            .await
            .unwrap();
        let _ = sys_h.remove_ball(raid_gate.outer_gate_ball_id).await.unwrap();
        let err_gate_missing = activate_homefront_acceleration_gate(&ctx, &gate_sess, raid_gate.instance_id)
            .await
            .expect_err("missing outer gate ball must fail closed with GateNotFound");
        assert_eq!(err_gate_missing.code, "GateNotFound");

        // Helper to seed an extra pilot with full skills & ship ball in Jita
        let spawn_pilot = |cid: i64, sid: i64, ship_tid: TypeId, user_id: u64, pos: DVec3| {
            let mut s = gate_sess.clone();
            s.user_id = Some(user_id);
            s.character_id = Some(cid);
            s.ship_id = Some(sid);
            s.solar_system_id = Some(sys_id);
            let template_ch = ctx.db.with_snapshot(|snap| snap.characters[&970_001].clone());
            ctx.db.with_mut_snapshot(|snap| {
                let mut ch = template_ch;
                ch.character_id = cid;
                ch.user_id = user_id;
                ch.solar_system_id = sys_id;
                ch.active_ship_id = sid;
                snap.characters.insert(cid, ch);
                snap.items.insert(
                    sid,
                    InventoryItemRecord {
                        item_id: sid,
                        type_id: ship_tid,
                        owner_id: cid,
                        location_id: sys_id as i64,
                        quantity: 1,
                        singleton: true,
                        ..Default::default()
                    },
                );
            });
            let sh_ref = sys_h.clone();
            let cs = ctx.build_ship_combat_state(cid, sid, ship_tid);
            async move {
                sh_ref
                    .spawn_ball_with_combat(
                        Ball {
                            id: sid,
                            type_id: ship_tid,
                            position: pos,
                            velocity: DVec3::ZERO,
                            max_velocity: 200.0,
                            inertia: 0.5,
                            mass: 10_000_000.0,
                            radius: 100.0,
                            speed_fraction: 0.0,
                            mode: MovementMode::Stop,
                        },
                        cs,
                    )
                    .await
                    .unwrap();
                s
            }
        };

        // 2. Inventory & Raid withdrawal rollback + outsider/wrong-type/wrong-container guards
        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid #2");
        let hauler_sess = spawn_pilot(
            970_002,
            870_002,
            649,
            81,
            raid.site_position + DVec3::new(300.0, 0.0, 0.0),
        )
        .await;
        let _outsider_sess = spawn_pilot(
            970_099,
            870_099,
            620,
            89,
            raid.site_position + DVec3::new(300.0, 0.0, 0.0),
        )
        .await;
        activate_homefront_acceleration_gate(&ctx, &hauler_sess, raid.instance_id)
            .await
            .expect("Tayra enters Raid");
        let (depot_id, loot_tid) = ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&raid.instance_id];
            match &rec.progress {
                HomefrontProgressRecord::Raid { delivery_depot_ball_id, .. } => {
                    (
                        *delivery_depot_ball_id,
                        rec.blueprint.loot_commodity_type_id.unwrap_or(77_473),
                    )
                }
                other => panic!("expected Raid, got {other:?}"),
            }
        });
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                9_700_001,
                InventoryItemRecord {
                    item_id: 9_700_001,
                    type_id: loot_tid,
                    owner_id: 970_002,
                    location_id: depot_id,
                    flag: InventoryFlag::Cargo,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            if let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&raid.instance_id) {
                if let HomefrontProgressRecord::Raid {
                    dropped_crate_item_ids,
                    cargo_dropped,
                    ..
                } = &mut rec.progress
                {
                    dropped_crate_item_ids.push(9_700_001);
                    *cargo_dropped = (*cargo_dropped).max(1);
                }
            }
        });
        on_homefront_inventory_event(&ctx, 970_002, Some(sys_id), depot_id, loot_tid).await;
        assert!(matches!(
            get_homefront_runtime_state(&ctx, raid.instance_id).unwrap().progress,
            HomefrontArchetypeProgress::Raid { cargo_delivered: 1, .. }
        ));

        // Wrong item type + wrong container + outsider depot deposit must NOT increment cargo_delivered
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                9_700_002,
                InventoryItemRecord {
                    item_id: 9_700_002,
                    type_id: 34,
                    owner_id: 970_002,
                    location_id: depot_id,
                    flag: InventoryFlag::Cargo,
                    quantity: 10,
                    ..Default::default()
                },
            );
            snap.items.insert(
                9_700_003,
                InventoryItemRecord {
                    item_id: 9_700_003,
                    type_id: loot_tid,
                    owner_id: 970_002,
                    location_id: depot_id + 9_999,
                    flag: InventoryFlag::Cargo,
                    quantity: 5,
                    ..Default::default()
                },
            );
            snap.items.insert(
                9_700_004,
                InventoryItemRecord {
                    item_id: 9_700_004,
                    type_id: loot_tid,
                    owner_id: 970_099,
                    location_id: depot_id,
                    flag: InventoryFlag::Cargo,
                    quantity: 1,
                    ..Default::default()
                },
            );
        });
        on_homefront_inventory_event(&ctx, 970_002, Some(sys_id), depot_id, 34).await;
        on_homefront_item_moved(&ctx, 970_002, depot_id, 34, 10).await;
        on_homefront_inventory_event(&ctx, 970_002, Some(sys_id), depot_id + 9_999, loot_tid).await;
        on_homefront_inventory_event(&ctx, 970_099, Some(sys_id), depot_id, loot_tid).await;
        tick_homefront_operations_sync(&ctx);
        assert!(matches!(
            get_homefront_runtime_state(&ctx, raid.instance_id).unwrap().progress,
            HomefrontArchetypeProgress::Raid { cargo_delivered: 1, .. }
        ));

        // Removing entered pilot's loot item from depot must roll cargo_delivered back to 0 (not clamp >= 1)
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.remove(&9_700_001);
        });
        on_homefront_inventory_event(&ctx, 970_002, Some(sys_id), depot_id, loot_tid).await;
        assert!(matches!(
            get_homefront_runtime_state(&ctx, raid.instance_id).unwrap().progress,
            HomefrontArchetypeProgress::Raid { cargo_delivered: 0, .. }
        ));

        // 3. Unentered-pilot guards on ALL live hooks + Live cycle rollover (cycles.rs:1900-1938)
        let mut anchor_sess = spawn_pilot(
            970_003,
            870_003,
            16_236, // Coercer T1 Destroyer (allowed on both 3-pilot and 5-pilot sites)
            83,
            DVec3::ZERO,
        )
        .await;
        let mod_rep_id = 9_800_001_i64;
        let mod_cap_id = 9_800_002_i64;
        let mod_neut_id = 9_800_003_i64;
        fit_module_in_ctx(&ctx, 970_003, 870_003, mod_rep_id, 3586, InventoryFlag::HiSlot0, true);
        fit_module_in_ctx(&ctx, 970_003, 870_003, mod_cap_id, 529, InventoryFlag::HiSlot1, true);
        fit_module_in_ctx(&ctx, 970_003, 870_003, mod_neut_id, 533, InventoryFlag::HiSlot2, true);
        // Grant required skills for Coercer (16236) & remote/neut modules + core cap/fitting skills V
        ctx.db.with_mut_snapshot(|snap| {
            let entry = snap.skills.entry(970_003).or_default();
            for tid in [16_236_u32, 3586, 529, 533] {
                if let Some(t) = ctx.sde.types.get(&tid) {
                    for (s_a, l_a) in [
                        (attr_ids::REQUIRED_SKILL_1, attr_ids::REQUIRED_SKILL_1_LEVEL),
                        (attr_ids::REQUIRED_SKILL_2, attr_ids::REQUIRED_SKILL_2_LEVEL),
                        (attr_ids::REQUIRED_SKILL_3, attr_ids::REQUIRED_SKILL_3_LEVEL),
                    ] {
                        if let Some(&sid_f) = t.default_attributes.get(&s_a) {
                            let sid = sid_f as u32;
                            if sid > 0 {
                                let lvl = t.default_attributes.get(&l_a).copied().unwrap_or(1.0) as u8;
                                entry.insert(
                                    sid,
                                    TrainedSkillRecord {
                                        type_id: sid,
                                        level: lvl.max(5),
                                        skill_points: 256_000.0,
                                    },
                                );
                            }
                        }
                    }
                }
            }
            for sid in [3413_u32, 3417, 3418, 3422, 3423, 3424, 3426, 3427, 3428, 3429, 3431, 3432, 3433] {
                entry.insert(
                    sid,
                    TrainedSkillRecord {
                        type_id: sid,
                        level: 5,
                        skill_points: 256_000.0,
                    },
                );
            }
        });
        ctx.invalidate_ship_fitting(870_003);

        let aid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn EmergencyAid");
        let met = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_312).expect("spawn Metaliminal");
        let dread = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_320).expect("spawn DreadAssault");
        let sig = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_309).expect("spawn SuspiciousSignal");
        let sal = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_713).expect("spawn SalvageResearch");
        let rift = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_714).expect("spawn StabilizeRift");
        let traf = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_705).expect("spawn TrafficStop");

        for site in [&aid, &met, &dread, &sig, &sal, &rift, &traf] {
            sys_h
                .set_ball_position(870_003, site.site_position + DVec3::new(300.0, 0.0, 0.0))
                .await;
            activate_homefront_acceleration_gate(&ctx, &anchor_sess, site.instance_id)
                .await
                .unwrap_or_else(|e| panic!("anchor enter {:?}: {e:?}", site.blueprint.archetype));
        }

        let (aid_protectee, met_rock, dread_id, sig_relay, sig_arr0, sal_wreck0, rift_arr0, traf_smuggler0) =
            ctx.db.with_snapshot(|snap| {
                let hr = &snap.dungeon_runtime.homefront_runtimes;
                let aid_p = match &hr[&aid.instance_id].progress {
                    HomefrontProgressRecord::EmergencyAid { protectee_ball_id, .. } => *protectee_ball_id,
                    _ => unreachable!(),
                };
                let met_r = match &hr[&met.instance_id].progress {
                    HomefrontProgressRecord::MetaliminalMeteoroid { meteoroid_ball_id, .. } => *meteoroid_ball_id,
                    _ => unreachable!(),
                };
                let dread_d = match &hr[&dread.instance_id].progress {
                    HomefrontProgressRecord::DreadAssault { dread_ball_id, .. } => *dread_ball_id,
                    _ => unreachable!(),
                };
                let (sig_rel, sig_a0) = match &hr[&sig.instance_id].progress {
                    HomefrontProgressRecord::SuspiciousSignal { relay_ball_id, array_ball_ids, .. } => {
                        (*relay_ball_id, array_ball_ids[0])
                    }
                    _ => unreachable!(),
                };
                let sal_w0 = match &hr[&sal.instance_id].progress {
                    HomefrontProgressRecord::SalvageResearch { wreck_ball_ids, .. } => wreck_ball_ids[0],
                    _ => unreachable!(),
                };
                let rift_a0 = match &hr[&rift.instance_id].progress {
                    HomefrontProgressRecord::StabilizeRift { array_ball_ids, .. } => array_ball_ids[0],
                    _ => unreachable!(),
                };
                let traf_s0 = match &hr[&traf.instance_id].progress {
                    HomefrontProgressRecord::TrafficStop { smuggler_ball_ids, .. } => smuggler_ball_ids[0],
                    _ => unreachable!(),
                };
                (aid_p, met_r, dread_d, sig_rel, sig_a0, sal_w0, rift_a0, traf_s0)
            });

        // Spawn a separate disposable EmergencyAid site so unentered protectee destruction does not close `aid` before step 4a.
        let aid_unentered = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238)
            .expect("spawn disposable EmergencyAid");
        sys_h
            .set_ball_position(
                870_003,
                aid_unentered.site_position + DVec3::new(300.0, 0.0, 0.0),
            )
            .await;
        activate_homefront_acceleration_gate(&ctx, &anchor_sess, aid_unentered.instance_id)
            .await
            .expect("anchor enter disposable EmergencyAid");
        let aid_unentered_protectee = ctx.db.with_snapshot(|snap| {
            match &snap.dungeon_runtime.homefront_runtimes[&aid_unentered.instance_id].progress {
                HomefrontProgressRecord::EmergencyAid { protectee_ball_id, .. } => {
                    *protectee_ball_id
                }
                _ => unreachable!(),
            }
        });

        // Gate/salvage/hack entry guards stay strict (`GateNotEntered`), while unentered pilots
        // still advance live pocket objective state without receiving payout contributions.
        assert_eq!(
            validate_homefront_salvage_attempt(&ctx, 970_099, sys_id, sal_wreck0, 30.0, 0.0, 0.0)
                .unwrap_err()
                .code,
            "GateNotEntered"
        );
        assert_eq!(
            crate::services::pve_homefront_sites::is_homefront_hackable_structure(
                &ctx, 970_099, sys_id, sig_arr0
            )
            .unwrap_err()
            .code,
            "GateNotEntered"
        );
        on_homefront_combat_damage_event_sync(&ctx, Some(970_099), 870_099, sig_relay, 5_000.0);
        on_homefront_ore_mined(&ctx, 970_099, 870_099, sys_id, met_rock, 77_524, 500, 0, 4_500).await;
        assert!(on_homefront_structure_hacked(&ctx, 970_099, sys_id, sig_arr0).await);
        assert!(on_homefront_wreck_salvaged(&ctx, 970_099, sys_id, sal_wreck0).await);
        on_homefront_cargo_scanned(&ctx, 970_099, sys_id, traf_smuggler0, &[(81_383, 1)]).await;
        on_homefront_item_moved(&ctx, 970_099, depot_id, loot_tid, 1).await;
        // Mirror live module cycles updating ballpark CombatState before invoking Homefront hooks (`RT-38`).
        let _ = sys_h
            .modify_combat_state(dread_id, |cs| {
                cs.capacitor = (cs.capacitor + 1_000.0).min(cs.max_capacitor);
            })
            .await;
        let _ = sys_h
            .modify_combat_state(rift_arr0, |cs| {
                cs.capacitor = (cs.capacitor - 1_000.0).max(0.0);
            })
            .await;
        let _ = sys_h
            .modify_combat_state(aid_protectee, |cs| {
                cs.shield_hp = (cs.shield_hp - 1_000.0).max(0.0);
                cs.shield_hp = (cs.shield_hp + 1_000.0).min(cs.max_shield_hp);
            })
            .await;
        on_homefront_cap_warfare_event_sync(&ctx, 970_099, Some(sys_id), dread_id, 1_000.0, true);
        on_homefront_cap_warfare_event_sync(&ctx, 970_099, Some(sys_id), rift_arr0, 1_000.0, false);
        on_homefront_remote_repair_event_sync(&ctx, 970_099, Some(sys_id), aid_protectee, 1_000.0);
        assert!(
            on_homefront_entity_destroyed_core(
                &ctx.systems,
                &ctx.db,
                &ctx.sde,
                sys_id,
                aid_unentered_protectee,
                Some(970_099),
            )
            .await
            .is_some(),
            "unentered killer destroying protectee must transition EmergencyAid failure cleanly"
        );
        assert!(get_homefront_runtime_state(&ctx, aid_unentered.instance_id).unwrap().failed);
        ctx.db.with_snapshot(|snap| {
            let hr = &snap.dungeon_runtime.homefront_runtimes;
            for sid in [
                aid.instance_id,
                aid_unentered.instance_id,
                met.instance_id,
                dread.instance_id,
                sig.instance_id,
                sal.instance_id,
                rift.instance_id,
                traf.instance_id,
                raid.instance_id,
            ] {
                assert!(
                    !hr[&sid].contributions.contains_key(&970_099),
                    "outsider must have 0 contributions on instance {sid}"
                );
            }
        });
        assert!(matches!(
            get_homefront_runtime_state(&ctx, met.instance_id).unwrap().progress,
            HomefrontArchetypeProgress::MetaliminalMeteoroid { ore_mined_by_fleet: 500, .. }
        ));
        assert!(matches!(
            get_homefront_runtime_state(&ctx, sig.instance_id).unwrap().progress,
            HomefrontArchetypeProgress::SuspiciousSignal { arrays_hacked: [true, false, false], .. }
        ));
        assert!(matches!(
            get_homefront_runtime_state(&ctx, sal.instance_id).unwrap().progress,
            HomefrontArchetypeProgress::SalvageResearch { wrecks_salvaged: 1, .. }
        ));
        assert!(matches!(
            get_homefront_runtime_state(&ctx, dread.instance_id).unwrap().progress,
            HomefrontArchetypeProgress::DreadAssault { capacitor_gj, .. } if (capacitor_gj - 1_000.0).abs() < 1e-6
        ));
        assert!(matches!(
            get_homefront_runtime_state(&ctx, rift.instance_id).unwrap().progress,
            HomefrontArchetypeProgress::StabilizeRift { arrays_cap_pct, .. } if arrays_cap_pct[0] < 1.0
        ));
        ctx.db.with_snapshot(|snap| {
            let hr = &snap.dungeon_runtime.homefront_runtimes;
            assert!(matches!(
                &hr[&traf.instance_id].progress,
                HomefrontProgressRecord::TrafficStop { scanned_hauler_ball_ids, .. }
                    if scanned_hauler_ball_ids.contains(&traf_smuggler0)
            ));
        });
        // Unregistered crate `9_700_004` still fails provenance check in Raid depot:
        assert!(matches!(
            get_homefront_runtime_state(&ctx, raid.instance_id).unwrap().progress,
            HomefrontArchetypeProgress::Raid { cargo_delivered: 0, .. }
        ));

        // 4. Live dogmaIM.Activate + sys_h.step_manual + execute_pending_cycle_actions cycle rollover
        let kw = HashMap::new();
        let mut ship_cs = ctx.build_ship_combat_state(970_003, 870_003, 16_236);
        ship_cs.max_capacitor = 25_000.0;
        ship_cs.capacitor = 25_000.0;
        sys_h.set_combat_state(870_003, ship_cs).await.unwrap();

        // 4a. EmergencyAid: shipModuleRemoteShieldBooster rollover increments repair_hp
        let mut prot_cs = CombatState::default();
        prot_cs.max_shield_hp = 5_000.0;
        prot_cs.shield_hp = 100.0;
        prot_cs.max_armor_hp = 5_000.0;
        prot_cs.armor_hp = 5_000.0;
        prot_cs.max_structure_hp = 5_000.0;
        prot_cs.structure_hp = 5_000.0;
        sys_h.set_combat_state(aid_protectee, prot_cs).await.unwrap();
        let (_, prot_ball) = sys_h.get_ball_snapshot(aid_protectee).await.unwrap().unwrap();
        sys_h
            .set_ball_position(870_003, prot_ball.position + DVec3::new(400.0, 0.0, 0.0))
            .await;
        sys_h
            .add_target_lock(
                870_003,
                TargetLock {
                    target_id: aid_protectee,
                    lock_time_ms: 0.0,
                    remaining_lock_ms: 0.0,
                    locked: true,
                    max_range_m: Some(50_000.0),
                },
            )
            .await
            .unwrap();
        let rep_res = handle_module_cycles(
            &ctx,
            &mut anchor_sess,
            None,
            "dogmaIM",
            "Activate",
            &[
                PyRep::Integer(mod_rep_id),
                PyRep::String("shipModuleRemoteShieldBooster".into()),
                PyRep::Integer(aid_protectee),
            ],
            &kw,
        )
        .await
        .unwrap()
        .expect("Activate Remote Shield Booster on EmergencyAid protectee");
        let rep_dur = rep_res.dict_get("duration").and_then(PyRep::as_f64).unwrap_or(8.0);
        let rep_before_rollover = ctx.db.with_snapshot(|snap| {
            snap.dungeon_runtime.homefront_runtimes[&aid.instance_id]
                .contributions
                .get(&970_003)
                .map_or(0.0, |c| c.repair_hp)
        });
        sys_h.step_manual(rep_dur + 0.25).await.unwrap();
        execute_pending_cycle_actions(&ctx, sys_id).await;
        let rep_after_rollover = ctx.db.with_snapshot(|snap| {
            snap.dungeon_runtime.homefront_runtimes[&aid.instance_id]
                .contributions
                .get(&970_003)
                .map_or(0.0, |c| c.repair_hp)
        });
        assert!(
            rep_after_rollover > rep_before_rollover,
            "shieldTransfer rollover must credit EmergencyAid repair_hp ({rep_after_rollover} > {rep_before_rollover})"
        );
        let _ = handle_mining_and_deactivate(
            &ctx,
            &mut anchor_sess,
            None,
            "dogmaIM",
            "Deactivate",
            &[PyRep::Integer(mod_rep_id)],
            &kw,
        )
        .await;

        // 4b. DreadAssault: energyTransfer rollover increments cap_transferred + dread capacitor_gj
        let mut dread_cs = CombatState::default();
        dread_cs.max_shield_hp = 50_000.0;
        dread_cs.shield_hp = 50_000.0;
        dread_cs.max_capacitor = 50_000.0;
        dread_cs.capacitor = 100.0;
        sys_h.set_combat_state(dread_id, dread_cs).await.unwrap();
        let (_, dread_ball) = sys_h.get_ball_snapshot(dread_id).await.unwrap().unwrap();
        sys_h
            .set_ball_position(870_003, dread_ball.position + DVec3::new(400.0, 0.0, 0.0))
            .await;
        sys_h
            .add_target_lock(
                870_003,
                TargetLock {
                    target_id: dread_id,
                    lock_time_ms: 0.0,
                    remaining_lock_ms: 0.0,
                    locked: true,
                    max_range_m: Some(50_000.0),
                },
            )
            .await
            .unwrap();
        let cap_res = handle_module_cycles(
            &ctx,
            &mut anchor_sess,
            None,
            "dogmaIM",
            "Activate",
            &[
                PyRep::Integer(mod_cap_id),
                PyRep::String("energyTransfer".into()),
                PyRep::Integer(dread_id),
            ],
            &kw,
        )
        .await
        .unwrap()
        .expect("Activate Remote Cap Transmitter on DreadAssault dreadnought");
        let cap_dur = cap_res.dict_get("duration").and_then(PyRep::as_f64).unwrap_or(6.0);
        let dread_cap_pre = match get_homefront_runtime_state(&ctx, dread.instance_id)
            .unwrap()
            .progress
        {
            HomefrontArchetypeProgress::DreadAssault { capacitor_gj, .. } => capacitor_gj,
            _ => 0.0,
        };
        let contrib_cap_pre = ctx.db.with_snapshot(|snap| {
            snap.dungeon_runtime.homefront_runtimes[&dread.instance_id]
                .contributions
                .get(&970_003)
                .map_or(0.0, |c| c.cap_transferred)
        });
        sys_h.step_manual(cap_dur + 0.25).await.unwrap();
        execute_pending_cycle_actions(&ctx, sys_id).await;
        let (dread_cap_post, contrib_cap_post) = ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&dread.instance_id];
            let gj = match &rec.progress {
                HomefrontProgressRecord::DreadAssault { capacitor_gj, .. } => *capacitor_gj,
                _ => 0.0,
            };
            let cc = rec.contributions.get(&970_003).map_or(0.0, |c| c.cap_transferred);
            (gj, cc)
        });
        assert!(
            dread_cap_post > dread_cap_pre && contrib_cap_post > contrib_cap_pre,
            "energyTransfer rollover must advance DreadAssault capacitor ({dread_cap_post} > {dread_cap_pre})"
        );
        let _ = handle_mining_and_deactivate(
            &ctx,
            &mut anchor_sess,
            None,
            "dogmaIM",
            "Deactivate",
            &[PyRep::Integer(mod_cap_id)],
            &kw,
        )
        .await;

        // 4c. StabilizeRift: energyNeutralizerFalloff rollover drains StabilizeRift array cap
        let mut rift_cs = CombatState::default();
        rift_cs.max_shield_hp = 50_000.0;
        rift_cs.shield_hp = 50_000.0;
        rift_cs.max_capacitor = 5_000.0;
        rift_cs.capacitor = 2_000.0;
        rift_cs.capacitor_recharge_time_ms = 1.0e12;
        sys_h.set_combat_state(rift_arr0, rift_cs).await.unwrap();
        let (_, rift_ball) = sys_h.get_ball_snapshot(rift_arr0).await.unwrap().unwrap();
        sys_h
            .set_ball_position(870_003, rift_ball.position + DVec3::new(400.0, 0.0, 0.0))
            .await;
        sys_h
            .add_target_lock(
                870_003,
                TargetLock {
                    target_id: rift_arr0,
                    lock_time_ms: 0.0,
                    remaining_lock_ms: 0.0,
                    locked: true,
                    max_range_m: Some(50_000.0),
                },
            )
            .await
            .unwrap();
        let neut_res = handle_module_cycles(
            &ctx,
            &mut anchor_sess,
            None,
            "dogmaIM",
            "Activate",
            &[
                PyRep::Integer(mod_neut_id),
                PyRep::String("energyNeutralizerFalloff".into()),
                PyRep::Integer(rift_arr0),
            ],
            &kw,
        )
        .await
        .unwrap()
        .expect("Activate Small Energy Neutralizer on StabilizeRift array");
        let neut_dur = neut_res.dict_get("duration").and_then(PyRep::as_f64).unwrap_or(6.0);
        let arr_pct_pre = match get_homefront_runtime_state(&ctx, rift.instance_id)
            .unwrap()
            .progress
        {
            HomefrontArchetypeProgress::StabilizeRift { arrays_cap_pct, .. } => arrays_cap_pct[0],
            _ => 1.0,
        };
        let rift_contrib_pre = ctx.db.with_snapshot(|snap| {
            snap.dungeon_runtime.homefront_runtimes[&rift.instance_id]
                .contributions
                .get(&970_003)
                .map_or(0.0, |c| c.cap_transferred)
        });
        sys_h.step_manual(neut_dur + 0.25).await.unwrap();
        execute_pending_cycle_actions(&ctx, sys_id).await;
        let (arr_pct_post, rift_contrib_post) = ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&rift.instance_id];
            let pct = match &rec.progress {
                HomefrontProgressRecord::StabilizeRift { arrays_cap_pct, .. } => arrays_cap_pct[0],
                _ => 1.0,
            };
            let cc = rec.contributions.get(&970_003).map_or(0.0, |c| c.cap_transferred);
            (pct, cc)
        });
        assert!(
            arr_pct_post < arr_pct_pre && rift_contrib_post > rift_contrib_pre,
            "energyNeutralizerFalloff rollover must drain StabilizeRift array ({arr_pct_post} < {arr_pct_pre})"
        );
    }

    async fn spawn_ship_for_gate_test(
        ctx: &ServerContext,
        sys_id: SolarSystemId,
        ship_id: i64,
        ship_type_id: TypeId,
        pos: DVec3,
    ) {
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        sys_h
            .spawn_ball(Ball {
                id: ship_id,
                type_id: ship_type_id,
                position: pos,
                velocity: DVec3::ZERO,
                max_velocity: 200.0,
                inertia: 0.5,
                mass: 10_000_000.0,
                radius: 100.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            })
            .await
            .unwrap();
        sys_h
            .set_combat_state(
                ship_id,
                eve_destiny::CombatState {
                    shield_hp: 5_000_000.0,
                    max_shield_hp: 5_000_000.0,
                    armor_hp: 5_000_000.0,
                    max_armor_hp: 5_000_000.0,
                    structure_hp: 5_000_000.0,
                    max_structure_hp: 5_000_000.0,
                    ..eve_destiny::CombatState::default()
                },
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn homefront_abyssal_clear_wave_rejects_non_aar_without_mutating_contributions() {
        use crate::services::pve_homefront_sites::abyssal_clear_wave;

        let sys_id = 30_000_142_u32;
        let char_id = 971_101_i64;
        let ship_id = 871_101_i64;
        let (ctx, sess) = test_ctx_with_pilot(char_id, ship_id, 620, sys_id);
        fit_module_in_ctx(&ctx, char_id, ship_id, 871_101_01, 483, InventoryFlag::HiSlot0, true);
        let aid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn Emergency Aid");
        spawn_ship_for_gate_test(&ctx, sys_id, ship_id, 620, aid.site_position + DVec3::new(300.0, 0.0, 0.0))
            .await;

        activate_homefront_acceleration_gate(&ctx, &sess, aid.instance_id)
            .await
            .expect("enter Emergency Aid gate");

        let err = abyssal_clear_wave(&ctx, &sess, aid.instance_id, 1_500, 2_500.0, true)
            .await
            .expect_err("abyssal_clear_wave must fail on non-AAR site");
        assert_eq!(err.code, "InvalidArchetypeAction");

        ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&aid.instance_id];
            let contrib = &rec.contributions[&char_id];
            assert_eq!(contrib.ore_mined_units, 0, "error path must not mutate ore_mined_units");
            assert_eq!(contrib.damage_dealt, 0.0, "error path must not mutate damage_dealt");
            assert_eq!(contrib.objective_actions, 0, "error path must not mutate objective_actions");
        });
    }

    #[tokio::test]
    async fn homefront_raid_untackled_kill_counts_single_escape_and_respawns_without_double_count() {
        use crate::services::pve_homefront_sites::{
            on_homefront_entity_destroyed_core, tick_homefront_operations_sync,
        };
        use eve_db::HomefrontProgressRecord;

        let sys_id = 30_000_142_u32;
        let char_id = 971_102_i64;
        let ship_id = 871_102_i64;
        let (ctx, sess) = test_ctx_with_pilot(char_id, ship_id, 620, sys_id);
        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid");
        spawn_ship_for_gate_test(&ctx, sys_id, ship_id, 620, raid.site_position + DVec3::new(300.0, 0.0, 0.0))
            .await;

        activate_homefront_acceleration_gate(&ctx, &sess, raid.instance_id)
            .await
            .expect("enter Raid gate");

        let h1 = match get_homefront_runtime_state(&ctx, raid.instance_id).unwrap().progress {
            HomefrontArchetypeProgress::Raid { active_hauler_ball_id, .. } => {
                active_hauler_ball_id.expect("initial hauler spawned")
            }
            other => panic!("expected Raid progress, got {other:?}"),
        };

        // Advance near original 90s escape deadline before destroying untackled hauler h1.
        ctx.systems.get_or_spawn(sys_id).step_manual(80.0).await.unwrap();
        ctx.advance_secs(80);
        tick_homefront_operations_sync(&ctx);

        let killed_accts = on_homefront_entity_destroyed_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            sys_id,
            h1,
            Some(char_id),
        )
        .await;
        assert!(killed_accts.is_some(), "Raid hauler destruction must be handled");

        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let h2 = ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&raid.instance_id];
            assert!(!rec.spawned_ball_ids.contains(&h1), "dead hauler h1 removed from spawned_ball_ids");
            match &rec.progress {
                HomefrontProgressRecord::Raid {
                    haulers_escaped,
                    haulers_spawned,
                    haulers_destroyed,
                    cargo_dropped,
                    active_hauler_ball_id,
                    ..
                } => {
                    assert_eq!(*haulers_escaped, 1);
                    assert_eq!(*haulers_spawned, 2);
                    assert_eq!(*haulers_destroyed, 0);
                    assert_eq!(*cargo_dropped, 0);
                    let next_id = active_hauler_ball_id.expect("replacement hauler spawned");
                    assert_ne!(next_id, h1);
                    assert!(rec.spawned_ball_ids.contains(&next_id));
                    next_id
                }
                other => panic!("expected Raid, got {other:?}"),
            }
        });
        assert!(
            sys_h.get_ball_snapshot(h2).await.unwrap().is_some(),
            "replacement hauler ball must exist in SystemHandle"
        );

        // Advance past h1's original escape deadline: h1 must not double-count, and h2 keeps its fresh 90s timer.
        sys_h.step_manual(20.0).await.unwrap();
        ctx.advance_secs(20);
        tick_homefront_operations_sync(&ctx);
        ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&raid.instance_id];
            match &rec.progress {
                HomefrontProgressRecord::Raid {
                    haulers_escaped,
                    active_hauler_ball_id,
                    ..
                } => {
                    assert_eq!(*haulers_escaped, 1, "untackled kill must not double-count escape");
                    assert_eq!(*active_hauler_ball_id, Some(h2));
                }
                other => panic!("expected Raid, got {other:?}"),
            }
        });
    }

    #[tokio::test]
    async fn homefront_raid_reconciles_unentered_withdrawal_and_zero_owner_crate_moves() {
        use crate::services::pve_homefront_sites::{
            on_homefront_inventory_event_sync, on_homefront_item_moved_sync,
        };
        use eve_db::HomefrontProgressRecord;

        let sys_id = 30_000_142_u32;
        let char_entered = 971_103_i64;
        let ship_entered = 871_103_i64;
        let char_outsider = 971_199_i64;
        let (ctx, sess_entered) = test_ctx_with_pilot(char_entered, ship_entered, 649, sys_id);
        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid");
        spawn_ship_for_gate_test(
            &ctx,
            sys_id,
            ship_entered,
            649,
            raid.site_position + DVec3::new(300.0, 0.0, 0.0),
        )
        .await;

        activate_homefront_acceleration_gate(&ctx, &sess_entered, raid.instance_id)
            .await
            .expect("entered pilot passes gate");

        let (depot_id, loot_tid) = ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&raid.instance_id];
            match &rec.progress {
                HomefrontProgressRecord::Raid { delivery_depot_ball_id, .. } => (
                    *delivery_depot_ball_id,
                    rec.blueprint.loot_commodity_type_id.unwrap_or(77_473),
                ),
                other => panic!("expected Raid, got {other:?}"),
            }
        });

        // Unowned (owner_id == 0) crate moved into depot must not diverge between item_moved and inventory_event.
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                9_710_001,
                InventoryItemRecord {
                    item_id: 9_710_001,
                    type_id: loot_tid,
                    owner_id: 0,
                    location_id: depot_id,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    ..Default::default()
                },
            );
        });
        on_homefront_item_moved_sync(&ctx, char_entered, depot_id, loot_tid, 1);
        on_homefront_inventory_event_sync(&ctx, char_entered, Some(sys_id), depot_id, loot_tid);
        let st_zero = get_homefront_runtime_state(&ctx, raid.instance_id).unwrap();
        assert!(matches!(
            st_zero.progress,
            HomefrontArchetypeProgress::Raid { cargo_delivered: 0, .. }
        ));
        assert_eq!(st_zero.contributions[&char_entered].cargo_delivered, 0);

        // Entered-owned site crate deposited via item_moved reconciles cleanly and does not double-count on repeat calls.
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                9_710_002,
                InventoryItemRecord {
                    item_id: 9_710_002,
                    type_id: loot_tid,
                    owner_id: char_entered,
                    location_id: depot_id,
                    flag: InventoryFlag::Cargo,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            if let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&raid.instance_id) {
                if let HomefrontProgressRecord::Raid {
                    dropped_crate_item_ids,
                    cargo_dropped,
                    ..
                } = &mut rec.progress
                {
                    dropped_crate_item_ids.push(9_710_002);
                    *cargo_dropped = (*cargo_dropped).max(1);
                }
            }
        });
        on_homefront_item_moved_sync(&ctx, char_entered, depot_id, loot_tid, 1);
        on_homefront_item_moved_sync(&ctx, char_entered, depot_id, loot_tid, 5);
        let st_one = get_homefront_runtime_state(&ctx, raid.instance_id).unwrap();
        assert!(matches!(
            st_one.progress,
            HomefrontArchetypeProgress::Raid { cargo_delivered: 1, .. }
        ));
        assert_eq!(st_one.contributions[&char_entered].cargo_delivered, 1);

        // Unentered pilot withdrawing crate from depot must reconcile cargo_delivered and contributions back to 0.
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.remove(&9_710_002);
        });
        on_homefront_inventory_event_sync(&ctx, char_outsider, Some(sys_id), depot_id, loot_tid);
        let st_withdrawn = get_homefront_runtime_state(&ctx, raid.instance_id).unwrap();
        assert!(matches!(
            st_withdrawn.progress,
            HomefrontArchetypeProgress::Raid { cargo_delivered: 0, .. }
        ));
        assert_eq!(st_withdrawn.contributions[&char_entered].cargo_delivered, 0);
        assert!(!st_withdrawn.contributions.contains_key(&char_outsider));
    }

    fn add_pilot_to_ctx(
        ctx: &ServerContext,
        char_id: i64,
        user_id: u64,
        ship_id: i64,
        ship_type_id: TypeId,
        sys_id: SolarSystemId,
    ) -> SessionState {
        let template_ch = WorldRepository::with_demo_seed()
            .with_snapshot(|s| s.characters[&90_000_001].clone());
        ctx.db.with_mut_snapshot(|snap| {
            let mut ch = template_ch;
            ch.character_id = char_id;
            ch.user_id = user_id;
            ch.solar_system_id = sys_id;
            ch.active_ship_id = ship_id;
            ch.balance = IskCents::from_isk(500_000);
            snap.characters.insert(char_id, ch);
            snap.items.insert(
                ship_id,
                InventoryItemRecord {
                    item_id: ship_id,
                    type_id: ship_type_id,
                    owner_id: char_id,
                    location_id: char_id,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
        });
        let mut sess = SessionState::new(user_id);
        sess.user_id = Some(user_id);
        sess.character_id = Some(char_id);
        sess.solar_system_id = Some(sys_id);
        sess.ship_id = Some(ship_id);
        sess
    }

    #[tokio::test]
    async fn homefront_raid_hauler_respawns_beyond_u8_max_never_collide_with_sibling_site_balls() {
        use crate::services::pve_homefront_sites::{
            on_homefront_entity_destroyed_core, tick_homefront_operations_sync,
        };
        use eve_db::HomefrontProgressRecord;
        use std::collections::BTreeSet;

        let sys_id = 30_000_142_u32;
        let char_raid = 971_104_i64;
        let ship_raid = 871_104_i64;
        let char_sibling = 971_105_i64;
        let ship_sibling = 871_105_i64;
        let (ctx, sess_raid) = test_ctx_with_pilot(char_raid, ship_raid, 620, sys_id);
        let sess_sibling = add_pilot_to_ctx(&ctx, char_sibling, 81, ship_sibling, 620, sys_id);

        // Spawn Raid first and an adjacent Emergency Aid site immediately after so
        // `sibling.instance_id == raid.instance_id + 1` (the exact 100-ID stride boundary).
        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid");
        let sibling =
            spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_238).expect("spawn sibling Aid");
        assert_eq!(sibling.instance_id, raid.instance_id + 1);

        spawn_ship_for_gate_test(
            &ctx,
            sys_id,
            ship_raid,
            620,
            raid.site_position + DVec3::new(300.0, 0.0, 0.0),
        )
        .await;
        spawn_ship_for_gate_test(
            &ctx,
            sys_id,
            ship_sibling,
            620,
            sibling.site_position + DVec3::new(300.0, 0.0, 0.0),
        )
        .await;

        activate_homefront_acceleration_gate(&ctx, &sess_raid, raid.instance_id)
            .await
            .expect("enter Raid gate");
        activate_homefront_acceleration_gate(&ctx, &sess_sibling, sibling.instance_id)
            .await
            .expect("enter sibling Emergency Aid gate");

        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let sibling_state = get_homefront_runtime_state(&ctx, sibling.instance_id).unwrap();
        let mut sibling_ball_ids = BTreeSet::new();
        sibling_ball_ids.insert(sibling_state.beacon_ball_id);
        sibling_ball_ids.insert(sibling_state.outer_gate_ball_id);
        sibling_ball_ids.insert(sibling_state.dispatch_boss_ball_id);
        sibling_ball_ids.extend(sibling_state.spawned_ball_ids.iter().copied());
        if let HomefrontArchetypeProgress::EmergencyAid { protectee_ball_id, .. } =
            sibling_state.progress
        {
            sibling_ball_ids.insert(protectee_ball_id);
        }
        assert!(sibling_ball_ids.len() >= 4, "sibling site must own outer + pocket balls");
        for &bid in &sibling_ball_ids {
            assert!(
                sys_h.get_ball_snapshot(bid).await.unwrap().is_some(),
                "sibling ball {bid} must exist in space before Raid respawns"
            );
        }

        let mut seen_hauler_ids = BTreeSet::new();
        let mut current_hid = match get_homefront_runtime_state(&ctx, raid.instance_id).unwrap().progress
        {
            HomefrontArchetypeProgress::Raid { active_hauler_ball_id, .. } => {
                active_hauler_ball_id.expect("initial Raid hauler spawned")
            }
            other => panic!("expected Raid progress, got {other:?}"),
        };
        assert!(seen_hauler_ids.insert(current_hid));
        assert!(!sibling_ball_ids.contains(&current_hid));
        assert!(sys_h.get_ball_snapshot(current_hid).await.unwrap().is_some());

        // 1. Exercise `advance_next_raid_hauler` through live escape ticks (270s < 600s sibling timer).
        for _ in 0..3 {
            let prev_hid = current_hid;
            sys_h.step_manual(90.0).await.unwrap();
            ctx.advance_secs(90);
            tick_homefront_operations_sync(&ctx);
            let next_hid = match get_homefront_runtime_state(&ctx, raid.instance_id).unwrap().progress
            {
                HomefrontArchetypeProgress::Raid { active_hauler_ball_id, .. } => {
                    active_hauler_ball_id.expect("tick escape must respawn hauler")
                }
                other => panic!("expected Raid progress, got {other:?}"),
            };
            assert!(
                seen_hauler_ids.insert(next_hid),
                "tick escape hauler ID {next_hid} must not duplicate prior hauler IDs"
            );
            assert!(
                !sibling_ball_ids.contains(&next_hid),
                "tick escape hauler ID {next_hid} collided with sibling site balls"
            );
            assert!(sys_h.get_ball_snapshot(prev_hid).await.unwrap().is_none());
            assert!(sys_h.get_ball_snapshot(next_hid).await.unwrap().is_some());
            current_hid = next_hid;
        }

        // 2. Drive 254 untackled kills via `on_homefront_entity_destroyed_core`, crossing both
        //    the `haulers_spawned == 70` stride boundary and `u8::MAX == 255` saturation.
        for step in 0..254_usize {
            let handled = on_homefront_entity_destroyed_core(
                &ctx.systems,
                &ctx.db,
                &ctx.sde,
                sys_id,
                current_hid,
                Some(char_raid),
            )
            .await;
            assert!(handled.is_some(), "untackled kill step {step} must be handled");
            let next_hid = ctx.db.with_snapshot(|snap| {
                let rec = &snap.dungeon_runtime.homefront_runtimes[&raid.instance_id];
                match &rec.progress {
                    HomefrontProgressRecord::Raid { active_hauler_ball_id, .. } => {
                        active_hauler_ball_id.expect("untackled kill must respawn hauler")
                    }
                    other => panic!("expected Raid progress, got {other:?}"),
                }
            });
            assert!(
                seen_hauler_ids.insert(next_hid),
                "untackled kill step {step} duplicated hauler ID {next_hid}"
            );
            assert!(
                !sibling_ball_ids.contains(&next_hid),
                "untackled kill step {step} hauler ID {next_hid} collided with sibling site balls"
            );
            current_hid = next_hid;
        }

        // Confirm `haulers_spawned` has saturated at `u8::MAX`, then trigger one more tick escape
        // to verify tick respawn still allocates a brand-new ID and removes only the previous hauler.
        match get_homefront_runtime_state(&ctx, raid.instance_id).unwrap().progress {
            HomefrontArchetypeProgress::Raid { haulers_spawned, .. } => {
                assert_eq!(haulers_spawned, u8::MAX);
            }
            other => panic!("expected Raid progress, got {other:?}"),
        }
        assert!(sys_h.get_ball_snapshot(current_hid).await.unwrap().is_some());
        let pre_sat_tick_hid = current_hid;
        sys_h.step_manual(90.0).await.unwrap();
        ctx.advance_secs(90);
        tick_homefront_operations_sync(&ctx);
        let post_sat_tick_hid =
            match get_homefront_runtime_state(&ctx, raid.instance_id).unwrap().progress {
                HomefrontArchetypeProgress::Raid { active_hauler_ball_id, .. } => {
                    active_hauler_ball_id.expect("post-saturation tick escape must respawn hauler")
                }
                other => panic!("expected Raid progress, got {other:?}"),
            };
        assert!(
            seen_hauler_ids.insert(post_sat_tick_hid),
            "post-saturation tick hauler ID {post_sat_tick_hid} must remain unique"
        );
        assert!(!sibling_ball_ids.contains(&post_sat_tick_hid));
        assert!(sys_h.get_ball_snapshot(pre_sat_tick_hid).await.unwrap().is_none());
        assert!(sys_h.get_ball_snapshot(post_sat_tick_hid).await.unwrap().is_some());

        // 3. Exercise `raid_tackle_and_destroy_hauler` (both untackled escapes and tackled kills)
        //    while `haulers_spawned == u8::MAX`.
        for step in 0..5_usize {
            let err =
                raid_tackle_and_destroy_hauler(&ctx, &sess_raid, raid.instance_id, false, 0.0)
                    .expect_err("untackled hauler must escape");
            assert_eq!(err.code, "TargetEscaped");
            let next_hid = match get_homefront_runtime_state(&ctx, raid.instance_id).unwrap().progress
            {
                HomefrontArchetypeProgress::Raid { active_hauler_ball_id, .. } => {
                    active_hauler_ball_id.expect("RPC escape must spawn replacement hauler")
                }
                other => panic!("expected Raid progress, got {other:?}"),
            };
            assert!(
                seen_hauler_ids.insert(next_hid),
                "RPC untackled step {step} duplicated hauler ID {next_hid}"
            );
            assert!(!sibling_ball_ids.contains(&next_hid));
        }
        for step in 0..2_usize {
            let st =
                raid_tackle_and_destroy_hauler(&ctx, &sess_raid, raid.instance_id, true, 3_000.0)
                    .expect("tackled hauler destroy succeeds");
            let next_hid = match st.progress {
                HomefrontArchetypeProgress::Raid { active_hauler_ball_id, .. } => {
                    active_hauler_ball_id.expect("tackled kill before quota must respawn hauler")
                }
                other => panic!("expected Raid progress, got {other:?}"),
            };
            assert!(
                seen_hauler_ids.insert(next_hid),
                "RPC tackled step {step} duplicated hauler ID {next_hid}"
            );
            assert!(!sibling_ball_ids.contains(&next_hid));
        }

        assert_eq!(seen_hauler_ids.len(), 266);

        // Every sibling outer beacon, gate, boss, escort, and protectee ball must remain intact.
        for &bid in &sibling_ball_ids {
            assert!(
                sys_h.get_ball_snapshot(bid).await.unwrap().is_some(),
                "sibling ball {bid} was unexpectedly despawned after 260+ Raid hauler respawns"
            );
        }
        let sibling_final = get_homefront_runtime_state(&ctx, sibling.instance_id).unwrap();
        assert!(!sibling_final.completed && !sibling_final.failed);
    }

    #[tokio::test]
    async fn homefront_raid_cross_pilot_depot_withdrawal_preserves_withdrawing_pilots_credit() {
        use crate::services::pve_homefront_sites::{
            on_homefront_inventory_event_sync, on_homefront_item_moved_sync,
        };
        use eve_db::HomefrontProgressRecord;

        let sys_id = 30_000_142_u32;
        let char_a = 971_106_i64;
        let ship_a = 871_106_i64;
        let char_b = 971_107_i64;
        let ship_b = 871_107_i64;
        let (ctx, sess_a) = test_ctx_with_pilot(char_a, ship_a, 649, sys_id);
        let sess_b = add_pilot_to_ctx(&ctx, char_b, 82, ship_b, 649, sys_id);

        let raid = spawn_homefront_site_for_dungeon(&ctx, sys_id, 10_347).expect("spawn Raid");
        spawn_ship_for_gate_test(
            &ctx,
            sys_id,
            ship_a,
            649,
            raid.site_position + DVec3::new(300.0, 0.0, 0.0),
        )
        .await;
        spawn_ship_for_gate_test(
            &ctx,
            sys_id,
            ship_b,
            649,
            raid.site_position + DVec3::new(350.0, 0.0, 0.0),
        )
        .await;

        activate_homefront_acceleration_gate(&ctx, &sess_a, raid.instance_id)
            .await
            .expect("Pilot A enters Raid gate");
        activate_homefront_acceleration_gate(&ctx, &sess_b, raid.instance_id)
            .await
            .expect("Pilot B enters Raid gate");

        let (depot_id, loot_tid) = ctx.db.with_snapshot(|snap| {
            let rec = &snap.dungeon_runtime.homefront_runtimes[&raid.instance_id];
            match &rec.progress {
                HomefrontProgressRecord::Raid { delivery_depot_ball_id, .. } => (
                    *delivery_depot_ball_id,
                    rec.blueprint.loot_commodity_type_id.unwrap_or(77_473),
                ),
                other => panic!("expected Raid, got {other:?}"),
            }
        });

        // Pilot A deposits a crate owned by Pilot A.
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                9_710_101,
                InventoryItemRecord {
                    item_id: 9_710_101,
                    type_id: loot_tid,
                    owner_id: char_a,
                    location_id: depot_id,
                    flag: InventoryFlag::Cargo,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            if let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&raid.instance_id) {
                if let HomefrontProgressRecord::Raid {
                    dropped_crate_item_ids,
                    cargo_dropped,
                    ..
                } = &mut rec.progress
                {
                    dropped_crate_item_ids.push(9_710_101);
                    *cargo_dropped = (*cargo_dropped).max(1);
                }
            }
        });
        on_homefront_item_moved_sync(&ctx, char_a, depot_id, loot_tid, 1);

        // Pilot B deposits a crate owned by Pilot B.
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                9_710_102,
                InventoryItemRecord {
                    item_id: 9_710_102,
                    type_id: loot_tid,
                    owner_id: char_b,
                    location_id: depot_id,
                    flag: InventoryFlag::Cargo,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            if let Some(rec) = snap.dungeon_runtime.homefront_runtimes.get_mut(&raid.instance_id) {
                if let HomefrontProgressRecord::Raid {
                    dropped_crate_item_ids,
                    cargo_dropped,
                    ..
                } = &mut rec.progress
                {
                    dropped_crate_item_ids.push(9_710_102);
                    *cargo_dropped = (*cargo_dropped).max(2);
                }
            }
        });
        on_homefront_item_moved_sync(&ctx, char_b, depot_id, loot_tid, 1);

        let st_both = get_homefront_runtime_state(&ctx, raid.instance_id).unwrap();
        assert!(matches!(
            st_both.progress,
            HomefrontArchetypeProgress::Raid { cargo_delivered: 2, .. }
        ));
        assert_eq!(st_both.contributions[&char_a].cargo_delivered, 1);
        assert_eq!(st_both.contributions[&char_b].cargo_delivered, 1);

        // Pilot B withdraws Pilot A's crate from the depot: Pilot B still owns their crate in the
        // depot so Pilot B's credit must be preserved while Pilot A's credit is decremented.
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.remove(&9_710_101);
        });
        on_homefront_inventory_event_sync(&ctx, char_b, Some(sys_id), depot_id, loot_tid);

        let st_after_cross = get_homefront_runtime_state(&ctx, raid.instance_id).unwrap();
        assert!(matches!(
            st_after_cross.progress,
            HomefrontArchetypeProgress::Raid { cargo_delivered: 1, .. }
        ));
        assert_eq!(
            st_after_cross.contributions[&char_a].cargo_delivered, 0,
            "Pilot A's credit must be decremented when Pilot A's crate is withdrawn"
        );
        assert_eq!(
            st_after_cross.contributions[&char_b].cargo_delivered, 1,
            "Pilot B's own delivered credit must be preserved when withdrawing Pilot A's crate"
        );

        // When Pilot B subsequently withdraws their own crate, Pilot B's credit decrements to 0.
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.remove(&9_710_102);
        });
        on_homefront_inventory_event_sync(&ctx, char_b, Some(sys_id), depot_id, loot_tid);

        let st_empty = get_homefront_runtime_state(&ctx, raid.instance_id).unwrap();
        assert!(matches!(
            st_empty.progress,
            HomefrontArchetypeProgress::Raid { cargo_delivered: 0, .. }
        ));
        assert_eq!(st_empty.contributions[&char_a].cargo_delivered, 0);
        assert_eq!(st_empty.contributions[&char_b].cargo_delivered, 0);
    }
}
