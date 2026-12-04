//! Unit tests for `station_structure` (station queries, guests, service standing checks, undock/dock, mobile deployable anchoring).

#![forbid(unsafe_code)]

use super::*;
use crate::services::fleet_social::fleet_social_fleet_ops::fleet_social_fleet_ops_tests::{
    clone_char_with, test_ctx_with_clock,
};
use crate::services::npc_runtime_test_helpers::{
    contains_self_destruct, seed_self_destruct,
};
use eve_db::{CorporationRecord, InventoryItemRecord, SystemDynamicState, UpwellStructureRecord};

#[tokio::test]
async fn station_queries_guests_standing_check_and_undock_dock_cycle() {
    let ctx = test_ctx_with_clock(1_800_000_000);
    let jita_station = 60_003_760_i64;
    let jita_sys = 30_000_142_u32;
    let char_id = 910_601_i64;
    let corp_id = 98_600_601_i64;
    let ally_id = 99_600_601_i64;
    let ship_id = 910_602_i64;
    let st_id = 1_000_000_960_001_i64;

    assert!(npc_station_offers_service(&ctx.sde, jita_station, 5));
    assert!(npc_station_offers_service(&ctx.sde, 60_003_466, 13));
    assert!(!npc_station_offers_service(&ctx.sde, jita_station, -1));
    assert!(!npc_station_offers_service(&ctx.sde, 999_999_999, 5));
    assert!(!npc_station_offers_service(&ctx.sde, 999_999_999, 13));
    if let Some(lowsec_no_repair) = ctx.sde.stations.values().find(|st| {
        ctx.sde.solar_systems.get(&st.solar_system_id).is_some_and(|sys| (sys.security_status * 10.0).round() / 10.0 < 0.5)
            && ctx.sde.station_operations.get(&st.operation_id).is_some_and(|op| !op.services.contains(&13))
    }) {
        assert!(!npc_station_offers_service(&ctx.sde, lowsec_no_repair.station_id, 13));
    }

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = clone_char_with(snap, char_id, "Station Pilot", corp_id, jita_sys, ship_id);
        ch.alliance_id = Some(ally_id);
        ch.station_id = Some(jita_station);
        snap.characters.insert(char_id, ch);
        snap.corporations.insert(
            corp_id,
            { let mut __corp = CorporationRecord::default();
                __corp.corporation_id = corp_id;
                __corp.alliance_id = Some(ally_id);
                __corp },
        );
        snap.system_states.insert(
            30_000_144,
            SystemDynamicState {
                solar_system_id: 30_000_144,
                sov_alliance_id: Some(ally_id),
                ..Default::default()
            },
        );
        snap.structures.insert(
            st_id,
            UpwellStructureRecord {
                structure_id: st_id,
                type_id: 35_832,
                owner_corp_id: corp_id,
                solar_system_id: jita_sys,
                name: "Corp Citadel".into(),
                position: [50_000.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 500,
                shield_hp: 1.0,
                armor_hp: 1.0,
                hull_hp: 1.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: jita_station,
                flag: InventoryFlag::Hangar,
                quantity: 1,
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

    let mut session = SessionState::new(1);
    session.user_id = Some(char_id as u64);
    session.character_id = Some(char_id);
    session.corporation_id = Some(corp_id);
    session.alliance_id = Some(ally_id);
    session.solar_system_id = Some(jita_sys);
    session.station_id = Some(jita_station);
    session.ship_id = Some(ship_id);
    let kw = HashMap::new();

    // GetAllianceSystems returns Rowset(solarSystemID, allianceID); GetSystemsForAlliance returns List<Integer>
    let PyRep::Rowset { columns: ally_cols, rows: ally_rows } = handle(&ctx, &mut session, "stationSvc", "GetAllianceSystems", &[PyRep::Integer(ally_id)], &kw)
        .await
        .unwrap()
        .unwrap()
    else {
        panic!("expected Rowset from GetAllianceSystems");
    };
    assert_eq!(ally_cols, vec!["solarSystemID", "allianceID"]);
    assert!(ally_rows.contains(&vec![PyRep::Integer(30_000_144), PyRep::Integer(ally_id)]));
    assert!(ally_rows.contains(&vec![PyRep::Integer(jita_sys as i64), PyRep::Integer(ally_id)]));

    let PyRep::List(ally_sys) = handle(&ctx, &mut session, "stationSvc", "GetSystemsForAlliance", &[PyRep::Integer(ally_id)], &kw)
        .await
        .unwrap()
        .unwrap()
    else {
        panic!("expected list from GetSystemsForAlliance");
    };
    assert!(ally_sys.contains(&PyRep::Integer(30_000_144)));
    assert!(ally_sys.contains(&PyRep::Integer(jita_sys as i64)));

    // GetStationsForOwner returns corp structure
    let PyRep::List(owner_stations) = handle(&ctx, &mut session, "stationSvc", "GetStationsForOwner", &[PyRep::Integer(corp_id)], &kw)
        .await
        .unwrap()
        .unwrap()
    else {
        panic!("expected list");
    };
    assert_eq!(owner_stations.len(), 1);

    // GetSolarSystem for station ID vs solarSystemID vs missing
    let st_sys = handle(&ctx, &mut session, "stationSvc", "GetSolarSystem", &[PyRep::Integer(jita_station)], &kw)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        st_sys,
        PyRep::keyval([
            ("solarSystemID", PyRep::Integer(jita_sys as i64)),
            ("factionID", PyRep::None),
        ])
    );
    let PyRep::KeyVal(sys_kv) = handle(&ctx, &mut session, "stationSvc", "GetSolarSystem", &[PyRep::Integer(jita_sys as i64)], &kw)
        .await
        .unwrap()
        .unwrap()
    else {
        panic!("expected keyval");
    };
    assert_eq!(sys_kv.get("solarSystemID").and_then(|v| v.as_i64()), Some(jita_sys as i64));
    assert_eq!(sys_kv.get("factionID"), Some(&PyRep::None));
    assert_eq!(
        handle(&ctx, &mut session, "stationSvc", "GetSolarSystem", &[PyRep::Integer(69_999_999)], &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "StationNotFound"
    );

    // GetStation and GetStationItemBits
    let PyRep::KeyVal(st_kv) = handle(&ctx, &mut session, "stationSvc", "GetStation", &[PyRep::Integer(jita_station)], &kw)
        .await
        .unwrap()
        .unwrap()
    else {
        panic!("expected keyval");
    };
    assert_eq!(st_kv.get("stationID").and_then(|v| v.as_i64()), Some(jita_station));
    let PyRep::Tuple(bits) = handle(&ctx, &mut session, "stationSvc", "GetStationItemBits", &[PyRep::Integer(jita_station)], &kw)
        .await
        .unwrap()
        .unwrap()
    else {
        panic!("expected 4-tuple");
    };
    assert_eq!(bits.len(), 4);
    assert_eq!(bits[1], PyRep::Integer(jita_station));

    // station.GetGuests and stationSvc.GetGuests return docked caller without duplicates
    let PyRep::List(guests) = handle(&ctx, &mut session, "station", "GetGuests", &[], &kw)
        .await
        .unwrap()
        .unwrap()
    else {
        panic!("expected list");
    };
    assert_eq!(
        guests
            .iter()
            .filter(|g| matches!(g, PyRep::Tuple(t) if t.first() == Some(&PyRep::Integer(char_id))))
            .count(),
        1
    );
    let PyRep::List(svc_guests) = handle(&ctx, &mut session, "stationSvc", "GetGuests", &[], &kw)
        .await
        .unwrap()
        .unwrap()
    else {
        panic!("expected list");
    };
    assert_eq!(svc_guests, guests);

    // DoStandingCheckForStationService
    assert_eq!(
        handle(&ctx, &mut session, "corpStationMgr", "DoStandingCheckForStationService", &[PyRep::Integer(0)], &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidStationService"
    );
    assert_eq!(
        handle(&ctx, &mut session, "corpStationMgr", "DoStandingCheckForStationService", &[PyRep::Integer(5)], &kw)
            .await
            .unwrap()
            .unwrap(),
        PyRep::Bool(true)
    );

    // Undock from Jita 4-4 into space, then Dock back into Jita 4-4
    let PyRep::KeyVal(undock_kv) = handle(&ctx, &mut session, "stationSvc", "Undock", &[], &kw)
        .await
        .unwrap()
        .unwrap()
    else {
        panic!("expected undock keyval");
    };
    assert_eq!(undock_kv.get("shipID").and_then(|v| v.as_i64()), Some(ship_id));
    assert_eq!(session.station_id, None);

    let PyRep::KeyVal(dock_kv) = handle(
        &ctx,
        &mut session,
        "stationSvc",
        "Dock",
        &[PyRep::Integer(jita_station)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap() else {
        panic!("expected dock keyval");
    };
    assert_eq!(dock_kv.get("locationID").and_then(|v| v.as_i64()), Some(jita_station));
    assert_eq!(dock_kv.get("isStructure").and_then(|v| v.as_bool()), Some(false));
    assert_eq!(session.station_id, Some(jita_station));
}

#[tokio::test]
async fn pos_mgr_anchor_structure_validates_legacy_pos_and_deploys_mobile_depot() {
    let ctx = test_ctx_with_clock(1_800_000_000);
    let sys_id = 30_000_144_u32;
    let char_id = 910_610_i64;
    let ship_id = 910_611_i64;
    let depot_id = 910_612_i64;

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let _ = sys_handle
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 587,
            position: DVec3::new(200_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 2.0,
            mass: 1e6,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;

    ctx.db.with_mut_snapshot(|snap| {
        let ch = clone_char_with(snap, char_id, "Deployer", 98_000_001, sys_id, ship_id);
        snap.characters.insert(char_id, ch);
        snap.items.insert(
            depot_id,
            InventoryItemRecord {
                item_id: depot_id,
                type_id: 33_474, // Mobile Depot
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 1,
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

    let mut session = SessionState::new(1);
    session.user_id = Some(char_id as u64);
    session.character_id = Some(char_id);
    session.corporation_id = Some(98_000_001);
    session.solar_system_id = Some(sys_id);
    session.ship_id = Some(ship_id);
    let kw = HashMap::new();

    // Missing item -> StarbaseRemoved
    assert_eq!(
        handle(&ctx, &mut session, "posMgr", "AnchorStructure", &[PyRep::Integer(999_888_777)], &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "StarbaseRemoved"
    );

    // Valid Mobile Depot in cargo -> anchors in space
    let PyRep::KeyVal(dep_kv) = handle(&ctx, &mut session, "posMgr", "AnchorStructure", &[PyRep::Integer(depot_id)], &kw)
        .await
        .unwrap()
        .unwrap()
    else {
        panic!("expected keyval");
    };
    assert_eq!(dep_kv.get("itemID").and_then(|v| v.as_i64()), Some(depot_id));
    assert_eq!(dep_kv.get("state").and_then(|v| v.as_str()), Some("Anchoring"));
}

#[tokio::test]
async fn criminal_undocking_in_highsec_schedules_concord() {
    let ctx = test_ctx_with_clock(1_800_000_000);
    let jita_station = 60_003_760_i64;
    let jita_sys = 30_000_142_u32;
    let char_id = 910_691_i64;
    let corp_id = 98_600_691_i64;
    let ship_id = 910_692_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = clone_char_with(snap, char_id, "Crim Undock", corp_id, jita_sys, ship_id);
        ch.station_id = Some(jita_station);
        snap.characters.insert(char_id, ch);
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: jita_station,
                flag: InventoryFlag::Hangar,
                quantity: 1,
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
    let now_u = ctx.now_unix();
    {
        let mut cw = ctx.crimewatch.write().unwrap();
        cw.get_or_create(char_id).criminal_flag_until_unix = now_u + 900;
    }

    let mut session = SessionState::new(1);
    session.user_id = Some(char_id as u64);
    session.character_id = Some(char_id);
    session.corporation_id = Some(corp_id);
    session.solar_system_id = Some(jita_sys);
    session.station_id = Some(jita_station);
    session.ship_id = Some(ship_id);

    handle(&ctx, &mut session, "stationSvc", "Undock", &[], &HashMap::new())
        .await
        .expect("handled")
        .expect("undock ok");

    let pending = ctx.crimewatch.read().unwrap().states[&char_id].pending_concord_arrival;
    assert_eq!(pending.map(|p| (p.0, p.2)), Some((jita_sys, ship_id)));
}

#[tokio::test]
async fn docking_aborts_active_self_destruct_countdown() {
    let ctx = test_ctx_with_clock(1_800_000_000);
    let jita_station = 60_003_760_i64;
    let jita_sys = 30_000_142_u32;
    let char_id = 910_695_i64;
    let corp_id = 98_600_695_i64;
    let ship_id = 910_696_i64;
    let station_pos = ctx.sde.stations.get(&jita_station).unwrap().position;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = clone_char_with(snap, char_id, "Dock Abort Pilot", corp_id, jita_sys, ship_id);
        ch.station_id = None;
        snap.characters.insert(char_id, ch);
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: jita_sys as i64,
                flag: InventoryFlag::None,
                quantity: 1,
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
    ctx.systems
        .get_or_spawn(jita_sys)
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 587,
            position: station_pos + DVec3::new(100.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 2.0,
            mass: 1e6,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await
        .expect("spawn ball");
    let now_u = ctx.now_unix();
    crate::sp6_lifecycle::register_self_destruct_countdown(&ctx, ship_id, char_id, jita_sys, now_u, now_u + 120);
    seed_self_destruct(
        &ctx,
        ship_id,
        crate::services::combat_crimewatch::SelfDestructCountdown {
            ship_id,
            char_id,
            solar_system_id: jita_sys,
            started_unix: now_u,
            detonate_at_unix: now_u + 120,
        },
    );

    let mut session = SessionState::new(1);
    session.user_id = Some(char_id as u64);
    session.character_id = Some(char_id);
    session.corporation_id = Some(corp_id);
    session.solar_system_id = Some(jita_sys);
    session.ship_id = Some(ship_id);
    handle(&ctx, &mut session, "stationSvc", "Dock", &[PyRep::Integer(jita_station)], &HashMap::new())
        .await
        .expect("handled")
        .expect("dock ok");

    crate::sp6_lifecycle::with_sp6_state(&ctx.db, |st| {
        assert!(!st.self_destructs.contains_key(&ship_id));
    });
    assert!(!contains_self_destruct(&ctx, ship_id));
}

#[tokio::test]
async fn corp_station_mgr_standing_check_accepts_service_id_and_bitmask_695() {
    let ctx = ServerContext::new();
    let station_id = 60_003_466_i64;
    let station = ctx
        .sde
        .stations
        .get(&station_id)
        .expect("NPC station 60003466 in SDE");
    assert!(
        crate::services::station_structure::npc_station_offers_service(&ctx.sde, station_id, 13),
        "Station 60003466 must offer service 13 (bit 4096)"
    );

    let char_id = 90_000_001_i64;
    let mut session = SessionState::new(1);
    session.user_id = Some(char_id as u64);
    session.character_id = Some(char_id);
    session.corporation_id = Some(1_000_009);
    session.solar_system_id = Some(station.solar_system_id);
    session.station_id = Some(station_id);

    let kw = HashMap::new();
    for arg in [13_i64, 4096_i64] {
        let res = handle(
            &ctx,
            &mut session,
            "corpStationMgr",
            "DoStandingCheckForStationService",
            &[PyRep::Integer(arg)],
            &kw,
        )
        .await
        .expect("handled")
        .unwrap_or_else(|e| panic!("service arg {arg} at {station_id} should succeed, got {e:?}"));
        assert_eq!(res, PyRep::Bool(true));
    }
}

async fn seed_controlled_structure_undock_fixture(
    ctx: &ServerContext,
    jita_sys: u32,
    struct_id: i64,
    char_id: i64,
    corp_id: i64,
    ship_id: i64,
) -> SessionState {
    let ship_type_id = ctx
        .sde
        .types
        .values()
        .find(|t| t.category_id == 6 && t.group_id == 25)
        .or_else(|| ctx.sde.types.values().find(|t| t.category_id == 6 && t.type_id != 670))
        .map(|t| t.type_id)
        .unwrap_or(587);

    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.ceo_id = char_id;
        snap.corporations.insert(corp_id, corp);

        let mut ch = clone_char_with(snap, char_id, "Struct Undock Rollback", corp_id, jita_sys, ship_id);
        ch.station_id = None;
        ch.structure_id = Some(struct_id);
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);

        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35_832,
                owner_corp_id: corp_id,
                solar_system_id: jita_sys,
                name: "Rollback Astrahus".into(),
                position: [50_000.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: 10_000.0,
                armor_hp: 10_000.0,
                hull_hp: 10_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: ship_type_id,
                owner_id: char_id,
                location_id: struct_id,
                flag: eve_db::InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });

    let mut session = SessionState::new(71);
    session.user_id = Some(char_id as u64);
    session.character_id = Some(char_id);
    session.corporation_id = Some(corp_id);
    session.solar_system_id = Some(jita_sys);
    session.structure_id = Some(struct_id);
    session.ship_id = Some(ship_id);

    crate::services::structure_control_ops::handle_take_control(
        ctx,
        &mut session,
        &[PyRep::Integer(struct_id)],
    )
    .await
    .expect("take structure control before undock");
    assert_eq!(session.ship_id, Some(struct_id));
    session
}

fn assert_controlled_structure_undock_rolled_back(
    ctx: &ServerContext,
    session: &SessionState,
    struct_id: i64,
    char_id: i64,
    ship_id: i64,
) {
    ctx.db.with_snapshot(|snap| {
        let ch = &snap.characters[&char_id];
        assert_eq!(
            ch.structure_id,
            Some(struct_id),
            "failed structure undock must restore structure_id"
        );
        assert_eq!(
            ch.station_id, None,
            "failed structure undock must keep station_id None"
        );
        assert_eq!(
            ch.active_ship_id, struct_id,
            "failed undock while controlling structure must restore structure control"
        );
        let ship = &snap.items[&ship_id];
        assert_eq!(ship.location_id, struct_id);
        assert_eq!(ship.flag, eve_db::InventoryFlag::Hangar);
        assert!(
            !snap.item_positions.contains_key(&ship_id),
            "rolled-back ship should not retain stale space item_positions entry"
        );
    });
    assert_eq!(session.structure_id, Some(struct_id));
    assert_eq!(session.station_id, None);
    assert_eq!(session.ship_id, Some(struct_id));
}

#[tokio::test]
async fn structure_undock_spawn_failure_rolls_back_structure_id_and_control() {
    let ctx = test_ctx_with_clock(1_800_000_000);
    let jita_sys = 30_000_142_u32;
    let struct_id = 1_000_000_970_001_i64;
    let char_id = 910_701_i64;
    let corp_id = 98_600_701_i64;
    let ship_id = 910_702_i64;
    let mut session = seed_controlled_structure_undock_fixture(
        &ctx, jita_sys, struct_id, char_id, corp_id, ship_id,
    )
    .await;

    let sys_handle = ctx.systems.get_or_spawn(jita_sys);
    // Drain startup stargate commands, then arm countdown=1 to fail `spawn_ball_with_meta` (#1)
    // before `finish_deactivate_ship_modules_effects` or `apply_fit_projection` runs.
    let _ = sys_handle.get_ball_snapshot(0).await;
    sys_handle
        .panic_on_command_countdown_for_test
        .store(1, std::sync::atomic::Ordering::SeqCst);

    let kw = HashMap::new();
    let err = handle(&ctx, &mut session, "structureDocking", "Undock", &[], &kw)
        .await
        .expect("handled")
        .expect_err("spawn_ball_with_meta failure must reject Undock");
    assert_eq!(err.code, "SystemActorError");
    assert!(
        sys_handle.latest_fit_projection(ship_id).is_none(),
        "failed undock spawn_ball_with_meta must not install a stray FitProjection"
    );

    assert_controlled_structure_undock_rolled_back(&ctx, &session, struct_id, char_id, ship_id);

    // Subsequent undock once actor recovers must succeed cleanly.
    handle(&ctx, &mut session, "structureDocking", "Undock", &[], &kw)
        .await
        .expect("handled")
        .expect("structure undock must succeed after rollback preserved clean docked state");
    assert_eq!(session.structure_id, None);
    assert_eq!(session.station_id, None);
    assert_eq!(session.ship_id, Some(ship_id));
}

#[tokio::test]
async fn structure_undock_wake_failure_rolls_back_structure_id_and_control() {
    struct FailingWakeProvider {
        target_sys: u32,
        should_fail: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }
    impl crate::system_actor::SystemContentProvider for FailingWakeProvider {
        fn name(&self) -> &'static str {
            "structure_undock_wake_fail_provider"
        }

        fn seed(
            &self,
            seed_ctx: &mut crate::system_actor::SystemContentSeedContext<'_>,
        ) -> Result<(), String> {
            if seed_ctx.solar_system_id == self.target_sys
                && self.should_fail.load(std::sync::atomic::Ordering::Acquire)
            {
                return Err("simulated undock wake failure".to_string());
            }
            Ok(())
        }
    }

    let ctx = test_ctx_with_clock(1_800_000_000);
    let jita_sys = 30_000_142_u32;
    let struct_id = 1_000_000_970_011_i64;
    let char_id = 910_721_i64;
    let corp_id = 98_600_721_i64;
    let ship_id = 910_722_i64;
    let mut session = seed_controlled_structure_undock_fixture(
        &ctx, jita_sys, struct_id, char_id, corp_id, ship_id,
    )
    .await;
    assert!(
        ctx.systems.get_handle(jita_sys).is_none(),
        "solar system must remain cold after taking docked structure control"
    );

    let should_fail = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    ctx.systems
        .register_content_provider(std::sync::Arc::new(FailingWakeProvider {
            target_sys: jita_sys,
            should_fail: std::sync::Arc::clone(&should_fail),
        }))
        .expect("register failing wake provider");

    let kw = HashMap::new();
    let err = handle(&ctx, &mut session, "structureDocking", "Undock", &[], &kw)
        .await
        .expect("handled")
        .expect_err("wake_for_session_arrival_async failure must reject Undock");
    assert_eq!(err.code, "SystemActorError");
    assert!(
        ctx.systems.get_handle(jita_sys).is_none(),
        "failed undock wake must keep solar system cold"
    );
    assert_controlled_structure_undock_rolled_back(&ctx, &session, struct_id, char_id, ship_id);

    // Subsequent undock once wake succeeds must complete cleanly and populate FitProjection.
    should_fail.store(false, std::sync::atomic::Ordering::Release);
    handle(&ctx, &mut session, "structureDocking", "Undock", &[], &kw)
        .await
        .expect("handled")
        .expect("structure undock must succeed once system wake recovers");
    assert_eq!(session.structure_id, None);
    assert_eq!(session.station_id, None);
    assert_eq!(session.ship_id, Some(ship_id));
    assert!(
        ctx.systems
            .get_handle(jita_sys)
            .expect("woken solar system")
            .latest_fit_projection(ship_id)
            .is_some(),
        "recovered cold-system structure undock must populate FitProjection"
    );
}

#[tokio::test]
async fn cold_system_undock_wakes_actor_and_populates_fit_projection() {
    let ctx = test_ctx_with_clock(1_800_000_000);
    let jita_station = 60_003_760_i64;
    let jita_sys = 30_000_142_u32;
    let char_id = 910_711_i64;
    let corp_id = 98_600_711_i64;
    let ship_id = 910_712_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = clone_char_with(snap, char_id, "Cold Undock Pilot", corp_id, jita_sys, ship_id);
        ch.station_id = Some(jita_station);
        ch.structure_id = None;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: jita_station,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });

    // Docked fitting invalidation must keep the cold solar system cold (#1542, #1667).
    ctx.invalidate_ship_fitting(ship_id);
    assert!(
        ctx.systems.get_handle(jita_sys).is_none(),
        "solar system must remain cold before Undock"
    );

    let mut session = SessionState::new(72);
    session.user_id = Some(char_id as u64);
    session.character_id = Some(char_id);
    session.corporation_id = Some(corp_id);
    session.solar_system_id = Some(jita_sys);
    session.station_id = Some(jita_station);
    session.ship_id = Some(ship_id);

    let kw = HashMap::new();
    let PyRep::KeyVal(undock_kv) = handle(&ctx, &mut session, "stationSvc", "Undock", &[], &kw)
        .await
        .expect("handled")
        .expect("cold-system Undock must succeed")
    else {
        panic!("expected undock keyval");
    };
    assert_eq!(undock_kv.get("shipID").and_then(|v| v.as_i64()), Some(ship_id));
    assert_eq!(session.station_id, None);

    let sys_handle = ctx
        .systems
        .get_handle(jita_sys)
        .expect("Undock must wake cold solar system");
    let proj = sys_handle
        .latest_fit_projection(ship_id)
        .expect("cold-system Undock must populate SystemActor fit_projections immediately");
    assert_eq!(proj.ship_id, ship_id);
    assert_eq!(proj.ship_type_id, 587);
    assert_eq!(proj.rev, ctx.current_fit_rev(ship_id));
    assert!(proj.baseline.max_velocity > 0.0);
    let cs = sys_handle
        .get_combat_state(ship_id)
        .await
        .expect("query combat state")
        .expect("undocked ship combat state must exist");
    assert_eq!(cs.undock_invulnerable_remaining_ticks, 30);
}

#[tokio::test]
async fn undock_validates_sde_before_write_rolls_back_module_states_and_uses_one_structure_predicate() {
    use eve_db::{CharacterRecord, InventoryFlag, InventoryItemRecord};

    let ctx = test_ctx_with_clock(1_800_000_000);
    let jita_sys = 30_000_142_u32;
    let jita_station = 60_003_760_i64;
    let char_id = 910_801_i64;
    let corp_id = 98_600_801_i64;
    let bad_ship_id = 910_802_i64;
    let good_ship_id = 910_803_i64;
    let mod_offline_id = 910_804_i64;
    let mod_active_id = 910_805_i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.insert(
            char_id,
            CharacterRecord {
                character_id: char_id,
                user_id: char_id as u64,
                name: "UndockAtomicityPilot".into(),
                corporation_id: corp_id,
                solar_system_id: jita_sys,
                station_id: Some(jita_station),
                home_station_id: jita_station,
                active_ship_id: bad_ship_id,
                ..Default::default()
            },
        );
        snap.items.insert(
            bad_ship_id,
            InventoryItemRecord {
                item_id: bad_ship_id,
                type_id: 999_999_999,
                owner_id: char_id,
                location_id: jita_station,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            good_ship_id,
            InventoryItemRecord {
                item_id: good_ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: jita_station,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_offline_id,
            InventoryItemRecord {
                item_id: mod_offline_id,
                type_id: 2889,
                owner_id: char_id,
                location_id: bad_ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_active_id,
            InventoryItemRecord {
                item_id: mod_active_id,
                type_id: 2889,
                owner_id: char_id,
                location_id: bad_ship_id,
                flag: InventoryFlag::HiSlot1,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(mod_offline_id, false);
        snap.module_active_states.insert(mod_active_id);
    });

    let mut session = SessionState::new(73);
    session.user_id = Some(char_id as u64);
    session.character_id = Some(char_id);
    session.corporation_id = Some(corp_id);
    session.solar_system_id = Some(jita_sys);
    session.station_id = Some(jita_station);
    session.ship_id = Some(bad_ship_id);

    let mut online_kw = HashMap::new();
    online_kw.insert("onlineModules".into(), PyRep::Bool(true));

    // 1. Unknown ship type must reject BEFORE any DB commit or system wake.
    let e0 = ctx.db.state_epoch();
    let c0 = ctx.db.tx_commit_count();
    let err_sde = handle(&ctx, &mut session, "stationSvc", "Undock", &[], &online_kw)
        .await
        .expect("handled")
        .expect_err("unknown ship type must fail before any DB write");
    assert_eq!(err_sde.code, "UnknownShipType");
    assert_eq!(ctx.db.state_epoch(), e0, "UnknownShipType must commit zero DB mutations");
    assert_eq!(ctx.db.tx_commit_count(), c0);
    assert!(
        ctx.systems.get_handle(jita_sys).is_none(),
        "UnknownShipType must reject before waking cold system"
    );
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.characters[&char_id].station_id, Some(jita_station));
        assert_eq!(snap.module_online_states.get(&mod_offline_id), Some(&false));
        assert!(snap.module_active_states.contains(&mod_active_id));
    });

    // 2. Switch to valid ship, move modules onto it, and fail spawn_ball_with_meta:
    //    both `module_online_states` and `module_active_states` must roll back cleanly.
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().active_ship_id = good_ship_id;
        snap.items.get_mut(&mod_offline_id).unwrap().location_id = good_ship_id;
        snap.items.get_mut(&mod_active_id).unwrap().location_id = good_ship_id;
    });
    session.ship_id = Some(good_ship_id);

    let sys_handle = ctx.systems.get_or_spawn(jita_sys);
    let _ = sys_handle.get_ball_snapshot(0).await;
    sys_handle
        .panic_on_command_countdown_for_test
        .store(1, std::sync::atomic::Ordering::SeqCst);

    let err_spawn = handle(&ctx, &mut session, "stationSvc", "Undock", &[], &online_kw)
        .await
        .expect("handled")
        .expect_err("spawn_ball_with_meta failure must fail Undock");
    assert_eq!(err_spawn.code, "SystemActorError");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.characters[&char_id].station_id, Some(jita_station));
        assert_eq!(snap.items[&good_ship_id].location_id, jita_station);
        assert_eq!(
            snap.module_online_states.get(&mod_offline_id),
            Some(&false),
            "failed undock spawn must restore module_online_states"
        );
        assert!(
            snap.module_active_states.contains(&mod_active_id),
            "failed undock spawn must restore module_active_states"
        );
        assert!(!snap.item_positions.contains_key(&good_ship_id));
    });

    // Also verify prior `item_positions` entry is preserved (not erased by `leave_space_in_snap`)
    // when `spawn_ball_with_meta` fails on undock.
    let prior_pos = [123.0, 456.0, 789.0];
    ctx.db.with_mut_snapshot(|snap| {
        snap.item_positions.insert(good_ship_id, prior_pos);
    });
    sys_handle
        .panic_on_command_countdown_for_test
        .store(1, std::sync::atomic::Ordering::SeqCst);
    let err_spawn2 = handle(&ctx, &mut session, "stationSvc", "Undock", &[], &online_kw)
        .await
        .expect("handled")
        .expect_err("second spawn_ball_with_meta failure must fail Undock");
    assert_eq!(err_spawn2.code, "SystemActorError");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            snap.item_positions.get(&good_ship_id).copied(),
            Some(prior_pos),
            "failed undock must preserve prior item_positions across leave_space_in_snap"
        );
    });

    // 3. AUTHZ-122: single structure predicate depends solely on `snap.structures` (no ID threshold or service-name drift).
    ctx.db.with_snapshot(|snap| {
        assert!(!is_structure_location_in_snap(snap, jita_station));
        assert!(
            !is_structure_location_in_snap(snap, 1_000_000_999_999),
            "unregistered high ID must not be treated as a structure"
        );
    });

    // 4. AUTHZ-125: Upwell structure `Dock` fails closed with `ShipWarpScrambled` when
    //    `handle.is_ball_scrambled(ship_id).await` returns an actor error.
    let dock_struct_id = 1_000_000_998_001_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            dock_struct_id,
            eve_db::UpwellStructureRecord {
                structure_id: dock_struct_id,
                type_id: 35_832,
                owner_corp_id: corp_id,
                solar_system_id: jita_sys,
                name: "FailClosedDockCitadel".into(),
                state: "ShieldVulnerable".into(),
                position: [0.0, 0.0, 0.0],
                ..Default::default()
            },
        );
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
        }
        if let Some(ship) = snap.items.get_mut(&good_ship_id) {
            ship.location_id = i64::from(jita_sys);
            ship.flag = InventoryFlag::None;
        }
    });
    session.station_id = None;
    session.structure_id = None;
    let _ = sys_handle
        .spawn_ball(eve_destiny::Ball {
            id: dock_struct_id,
            type_id: 35_832,
            position: glam::DVec3::ZERO,
            velocity: glam::DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1_000_000_000.0,
            radius: 1_000.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await;
    let _ = sys_handle
        .spawn_ball(eve_destiny::Ball {
            id: good_ship_id,
            type_id: 587,
            position: glam::DVec3::ZERO,
            velocity: glam::DVec3::ZERO,
            max_velocity: 350.0,
            inertia: 2.5,
            mass: 1_200_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await;
    // Dock actor commands: #1 get_ball_snapshot(ship_id), #2 get_ball_snapshot(dock_id),
    // #3 is_ball_scrambled(ship_id).
    sys_handle
        .panic_on_command_countdown_for_test
        .store(3, std::sync::atomic::Ordering::SeqCst);
    let dock_err = handle(
        &ctx,
        &mut session,
        "structureDocking",
        "Dock",
        &[PyRep::Integer(dock_struct_id)],
        &HashMap::new(),
    )
    .await
    .expect("Dock handled")
    .expect_err("Upwell Dock must fail closed on is_ball_scrambled actor error");
    assert_eq!(dock_err.code, "ShipWarpScrambled");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.characters[&char_id].structure_id, None);
    });
}
