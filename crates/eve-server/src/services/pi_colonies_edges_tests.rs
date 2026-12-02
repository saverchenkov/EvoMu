//! Edge-case behavioral unit tests for `pi_colonies` (`planetMgr`).

#![forbid(unsafe_code)]

use super::*;
use crate::router::{BoundObjectEntry, ServerContext};
use crate::services::account_services::account_services_tests::{auth_session, test_ctx};
use crate::services::industry_pi::resolve_sde_planet_p0_extraction;
use eve_db::clock::{ServerClock, VirtualServerClock};
use eve_db::{
    AccountRecord, CharacterRecord, InventoryFlag, InventoryItemRecord, IskCents,
    PlanetaryColonyRecord, TrainedSkillRecord, WorldRepository,
};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use std::collections::HashMap;
use std::sync::Arc;

fn make_pi_ctx() -> (ServerContext, Arc<VirtualServerClock>) {
    let clock = Arc::new(VirtualServerClock::with_fixed_base(1_776_000_000));
    let db = Arc::new(WorldRepository::new_empty());
    let ctx = ServerContext::with_sde_and_repository(test_ctx().sde.clone(), db);
    ctx.set_clock(clock.clone());
    (ctx, clock)
}

fn seed_char(ctx: &ServerContext, char_id: i64, sys_id: u32, ship_id: i64, isk: i64, ipc_lvl: u8, ccu_lvl: u8) {
    let uid = char_id as u64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.accounts.insert(
            format!("pi_{uid}"),
            AccountRecord {
                user_id: uid,
                username: format!("pi_{uid}"),
                password_token: "pw".into(),
                role: 0,
                banned_until_unix: None,
                ban_reason: None,
            },
        );
        snap.characters.insert(
            char_id,
            CharacterRecord {
                activity_status: None,
                character_id: char_id,
                user_id: char_id as u64,
                name: format!("PiTester_{char_id}"),
                corporation_id: 98_000_001,
                alliance_id: None,
                war_faction_id: None,
                station_id: None,
                structure_id: None,
                solar_system_id: sys_id,
                constellation_id: 20_000_020,
                region_id: 10_000_002,
                active_ship_id: ship_id,
                balance: IskCents::from_isk(isk),
                plex_balance: 0,
                loyalty_points: Default::default(),
                standings: Default::default(),
                security_status: 0.0,
                clone_grade: 2,
                home_station_id: 60_003_760,
                race_id: 1,
                bloodline_id: 1,
                ancestry_id: 1,
                school_id: 11,
                neural: eve_db::NeuralAttributes::default(),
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
        let sk = snap.skills.entry(char_id).or_default();
        sk.insert(2495, TrainedSkillRecord { type_id: 2495, level: ipc_lvl, skill_points: 256_000.0 });
        sk.insert(2505, TrainedSkillRecord { type_id: 2505, level: ccu_lvl, skill_points: 256_000.0 });
    });
    ctx.db
        .acquire_online_lock(uid, uid + 1000, Some(char_id), true, ctx.now_unix())
        .unwrap();
}

/// Finds `(sys_id, planet_id, matching_cc_tid, mismatched_cc_tid, factory_tid, schematic_id, ecu_tid, storage_tid, p0_res_tid)`
/// directly from real SDE data.
fn find_sde_pi_fixtures(ctx: &ServerContext) -> (u32, i64, u32, u32, u32, u32, u32, u32, u32) {
    let sys_id = 30_000_142_u32;
    let planet_ids = &ctx.sde.solar_systems.get(&sys_id).unwrap().planet_ids;
    let mut chosen_planet = None;
    for &pid in planet_ids {
        if let Ok((res_tid, _, _, _)) = resolve_sde_planet_p0_extraction(ctx, sys_id, pid, None) {
            if let Some(cel) = ctx
                .sde
                .celestials_in_system(sys_id)
                .into_iter()
                .find(|c| c.celestial_id == pid && c.group_id == 7)
            {
                let pt = ctx
                    .sde
                    .types
                    .get(&cel.type_id)
                    .map(|t| t.variation_parent_type_id.unwrap_or(t.type_id))
                    .unwrap_or(cel.type_id);
                chosen_planet = Some((pid, pt, res_tid));
                break;
            }
        }
    }
    let (planet_id, planet_type, p0_res) = chosen_planet.expect("Jita planet with P0 resource");

    let mut match_cc = None;
    let mut mismatch_cc = None;
    for (&tid, t) in &ctx.sde.types {
        if is_command_center_type(ctx, tid) {
            let req = t.default_attributes.get(&ATTR_PLANET_RESTRICTION).copied().unwrap_or(0.0) as u32;
            if req == planet_type && match_cc.is_none() {
                match_cc = Some(tid);
            } else if req > 0 && req != planet_type && mismatch_cc.is_none() {
                mismatch_cc = Some(tid);
            }
        }
    }
    let (schem_id, factory_tid) = ctx
        .sde
        .planet_schematics
        .iter()
        .filter_map(|(&sid, si)| {
            let ftid = si
                .pins
                .iter()
                .copied()
                .find(|pid| ctx.sde.types.get(pid).is_some_and(|t| t.group_id == 1028))?;
            Some((sid, ftid))
        })
        .min_by_key(|&(sid, _)| sid)
        .expect("SDE planet schematic with factory pin");

    let ecu_tid = ctx
        .sde
        .types
        .iter()
        .find(|(&tid, t)| tid == 2848 || t.group_id == 1026 || t.group_id == 1063)
        .map(|(&tid, _)| tid)
        .unwrap_or(2848);
    let storage_tid = ctx
        .sde
        .types
        .iter()
        .find(|(_, t)| t.group_id == 1029 && !is_command_center_type(ctx, t.type_id))
        .map(|(&tid, _)| tid)
        .unwrap_or(2257);

    (
        sys_id,
        planet_id,
        match_cc.expect("matching CC type"),
        mismatch_cc.expect("mismatched CC type"),
        factory_tid,
        schem_id,
        ecu_tid,
        storage_tid,
        p0_res,
    )
}

#[test]
fn query_methods_auth_bound_monikers_and_abandon_edges() {
    let (ctx, _) = make_pi_ctx();
    let (sys_id, planet_id, cc_tid, _, factory_tid, schem_id, ecu_tid, _, _) =
        find_sde_pi_fixtures(&ctx);
    let kw = HashMap::new();

    // Unknown service / method -> None; unauth errors across all 8 methods
    let mut unauth = SessionState::default();
    assert!(handle_pi_colonies(&ctx, &mut unauth, "other_service", "GetColony", &[], &kw, None).is_none());
    assert!(handle_pi_colonies(&ctx, &mut unauth, "planetMgr", "unknown_method_fallback", &[], &kw, None).is_none());
    for method in [
        "GetColony",
        "GetFullNetworkForOwner",
        "GetCommandPinsForPlanet",
        "GetExtractorsForPlanet",
        "GetCommandCenterLevel",
        "GetPin",
        "UserAbandonPlanet",
        "UserUpdateNetwork",
    ] {
        assert!(
            handle_pi_colonies(&ctx, &mut unauth, "planetMgr", method, &[], &kw, None)
                .unwrap()
                .is_err(),
            "{method} must reject unauth"
        );
    }

    let c1 = 90_500_001_i64;
    let c2 = 90_500_002_i64;
    seed_char(&ctx, c1, sys_id, 1_000_500_001, 10_000_000, 4, 4);
    seed_char(&ctx, c2, sys_id, 1_000_500_002, 10_000_000, 4, 4);
    let mut sess = auth_session(1, c1, 98_000_001, sys_id);

    // Seed colonies for c1 (planet_id and planet_id+1) and c2 (planet_id)
    ctx.db.with_mut_snapshot(|snap| {
        snap.planetary_colonies.insert(
            (c1, planet_id),
            PlanetaryColonyRecord {
                planet_id,
                owner_id: c1,
                solar_system_id: sys_id,
                command_center_level: 2,
                pins_count: 3,
                extracted_commodities: HashMap::new(),
                last_extracted_unix: 0,
            },
        );
        save_pi_network(
            snap,
            c1,
            planet_id,
            &PiColonyNetworkState {
                pins: vec![
                    PiPinState { pin_id: 101, type_id: cc_tid, ..Default::default() },
                    PiPinState {
                        pin_id: 102,
                        type_id: ecu_tid,
                        extractor_head_count: 2,
                        extractor_cycle_seconds: 600,
                        ..Default::default()
                    },
                    PiPinState {
                        pin_id: 103,
                        type_id: factory_tid,
                        schematic_id: Some(schem_id),
                        extractor_cycle_seconds: 0,
                        ..Default::default()
                    },
                    PiPinState {
                        pin_id: 104,
                        type_id: factory_tid,
                        schematic_id: None,
                        extractor_cycle_seconds: 0,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
        );
        snap.planetary_colonies.insert(
            (c1, planet_id + 1),
            PlanetaryColonyRecord {
                planet_id: planet_id + 1,
                owner_id: c1,
                solar_system_id: sys_id,
                command_center_level: 1,
                pins_count: 0,
                extracted_commodities: HashMap::new(),
                last_extracted_unix: 0,
            },
        );
        snap.planetary_colonies.insert(
            (c2, planet_id),
            PlanetaryColonyRecord {
                planet_id,
                owner_id: c2,
                solar_system_id: sys_id,
                command_center_level: 5,
                pins_count: 1,
                extracted_commodities: HashMap::new(),
                last_extracted_unix: 0,
            },
        );
    });

    // GetFullNetworkForOwner without planet arg aggregates c1's colonies only (ignores c2)
    let full_all = handle_pi_colonies(&ctx, &mut sess, "planetMgr", "GetFullNetworkForOwner", &[], &kw, None)
        .unwrap()
        .unwrap();
    assert_eq!(full_all.dict_get("commandCenterLevel"), Some(&PyRep::Integer(2)));
    // With specific planet arg (including non-owned planet -> sets planetID)
    let full_none = handle_pi_colonies(
        &ctx,
        &mut sess,
        "planetMgr",
        "GetFullNetworkForOwner",
        &[PyRep::Integer(planet_id + 99)],
        &kw,
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(full_none.dict_get("planetID"), Some(&PyRep::Integer(planet_id + 99)));

    // GetCommandPinsForPlanet / GetExtractorsForPlanet / GetCommandCenterLevel / GetPin
    assert_eq!(
        handle_pi_colonies(&ctx, &mut sess, "planetMgr", "GetCommandPinsForPlanet", &[], &kw, None)
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidArgument"
    );
    assert_eq!(
        handle_pi_colonies(&ctx, &mut sess, "planetMgr", "GetExtractorsForPlanet", &[], &kw, None)
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidArgument"
    );
    assert_eq!(
        handle_pi_colonies(&ctx, &mut sess, "planetMgr", "GetCommandCenterLevel", &[], &kw, None)
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidArgument"
    );
    assert_eq!(
        handle_pi_colonies(&ctx, &mut sess, "planetMgr", "GetPin", &[], &kw, None)
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidArgument"
    );
    assert_eq!(
        handle_pi_colonies(&ctx, &mut sess, "planetMgr", "UserAbandonPlanet", &[], &kw, None)
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidArgument"
    );

    let cmds = handle_pi_colonies(
        &ctx,
        &mut sess,
        "planetMgr",
        "GetCommandPinsForPlanet",
        &[PyRep::Integer(planet_id)],
        &kw,
        None,
    )
    .unwrap()
    .unwrap();
    assert!(matches!(cmds, PyRep::List(ref v) if v.len() == 1));
    let exts = handle_pi_colonies(
        &ctx,
        &mut sess,
        "planetMgr",
        "GetExtractorsForPlanet",
        &[PyRep::Integer(planet_id)],
        &kw,
        None,
    )
    .unwrap()
    .unwrap();
    assert!(matches!(exts, PyRep::List(ref v) if v.len() == 1));
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "GetCommandCenterLevel",
            &[PyRep::Integer(planet_id)],
            &kw,
            None,
        )
        .unwrap()
        .unwrap(),
        PyRep::Integer(2)
    );

    // GetPin unbound with schematic cycle fallback & bound moniker without schematic
    let bound = BoundObjectEntry {
        bound_id: 1,
        session_id: 1,
        user_id: 1,
        character_id: c1,
        service: "planetMgr".into(),
        object_id: planet_id,
        oid_str: format!("N=1:{planet_id}"),
        ref_id: 1,
        is_simulated_stub: false,
    };
    let expected_cycle = ctx.sde.planet_schematics.get(&schem_id).unwrap().cycle_time as i64;
    let pin103 = handle_pi_colonies(
        &ctx,
        &mut sess,
        "planetMgr",
        "GetPin",
        &[PyRep::Integer(planet_id), PyRep::Integer(103)],
        &kw,
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(pin103.dict_get("cycleTimeSeconds"), Some(&PyRep::Integer(expected_cycle)));
    let pin104 = handle_pi_colonies(
        &ctx,
        &mut sess,
        "planetMgr",
        "GetPin",
        &[PyRep::Integer(104)],
        &kw,
        Some(&bound),
    )
    .unwrap()
    .unwrap();
    assert_eq!(pin104.dict_get("cycleTimeSeconds"), Some(&PyRep::Integer(0)));

    // UserAbandonPlanet success + OnMajorPlanetStateUpdate notification
    let _ = ctx.drain_notifications_for_char(c1);
    let ab = handle_pi_colonies(
        &ctx,
        &mut sess,
        "planetMgr",
        "UserAbandonPlanet",
        &[PyRep::Integer(planet_id)],
        &kw,
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(ab, PyRep::Bool(true));
    assert!(ctx
        .drain_notifications_for_char(c1)
        .iter()
        .any(|n| n.event == "OnMajorPlanetStateUpdate"));
}

#[test]
fn user_update_network_validation_commands_and_atomic_rollback() {
    let (ctx, _) = make_pi_ctx();
    let (sys_id, planet_id, cc_tid, mismatch_cc_tid, factory_tid, schem_id, ecu_tid, storage_tid, p0_res) =
        find_sde_pi_fixtures(&ctx);
    let cid = 90_500_010_i64;
    let ship_id = 1_000_500_010_i64;
    let kw = HashMap::new();
    seed_char(&ctx, cid, sys_id, ship_id, 50_000_000, 0, 0);

    let mut sess = auth_session(1, cid, 98_000_001, sys_id);
    sess.ship_id = Some(ship_id);

    // Header validation errors
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "UserUpdateNetwork",
            &[PyRep::Integer(planet_id), PyRep::Integer(42)],
            &kw,
            None,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "InvalidArgument"
    );
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "UserUpdateNetwork",
            &[PyRep::Integer(planet_id)],
            &kw,
            None,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "InvalidArgument"
    );

    sess.solar_system_id = None;
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "UserUpdateNetwork",
            &[PyRep::Integer(planet_id), PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(1)])])],
            &kw,
            None,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "InvalidState"
    );
    sess.solar_system_id = Some(sys_id);

    // Bad command item inside stream
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "UserUpdateNetwork",
            &[PyRep::Integer(planet_id), PyRep::List(vec![PyRep::Integer(99)])],
            &kw,
            None,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "InvalidArgument"
    );

    // Command 1 CC errors: InvalidPinType (-1), ship_id == None, incompatible planet, missing CC item
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "UserUpdateNetwork",
            &[PyRep::Integer(planet_id), PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(1), PyRep::Integer(-1), PyRep::Real(0.0), PyRep::Real(0.0)])])],
            &kw,
            None,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "InvalidPinType"
    );
    sess.ship_id = None;
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "UserUpdateNetwork",
            &[PyRep::Integer(planet_id), PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(1), PyRep::Integer(i64::from(cc_tid)), PyRep::Real(0.0), PyRep::Real(0.0)])])],
            &kw,
            None,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CannotBuildCommandPinWithoutShip"
    );
    sess.ship_id = Some(ship_id);
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "UserUpdateNetwork",
            &[PyRep::Integer(planet_id), PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(1), PyRep::Integer(i64::from(mismatch_cc_tid)), PyRep::Real(0.0), PyRep::Real(0.0)])])],
            &kw,
            None,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CannotCreatePinWrongPlanetType"
    );

    // Give 2 CCs in cargo so first succeeds and second hits ColonyAlreadyExists / MaxColoniesReached
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            850_001,
            InventoryItemRecord {
                item_id: 850_001,
                type_id: cc_tid,
                owner_id: cid,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 2,
                ..Default::default()
            },
        );
    });

    // Same-batch rollback: place valid CC (101) + invalid command 999 -> CC item, colony, note must roll back!
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "UserUpdateNetwork",
            &[
                PyRep::Integer(planet_id),
                PyRep::List(vec![
                    PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(101), PyRep::Integer(i64::from(cc_tid)), PyRep::Real(0.1), PyRep::Real(0.1)]),
                    PyRep::Tuple(vec![PyRep::Integer(999)]),
                ]),
            ],
            &kw,
            None,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "NotSupported"
    );
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.items.get(&850_001).unwrap().quantity, 2);
        assert!(!s.planetary_colonies.contains_key(&(cid, planet_id)));
    });

    // Non-CC commands on missing colony -> ColonyNotFound across cmds 1,2,3,4,5,6,9,10,14
    for cmd in [
        PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(i64::from(storage_tid)), PyRep::Real(0.0), PyRep::Real(0.0)]),
        PyRep::Tuple(vec![PyRep::Integer(2), PyRep::Integer(1)]),
        PyRep::Tuple(vec![PyRep::Integer(3), PyRep::Integer(1), PyRep::Integer(2), PyRep::Integer(0)]),
        PyRep::Tuple(vec![PyRep::Integer(4), PyRep::Integer(1), PyRep::Integer(2)]),
        PyRep::Tuple(vec![PyRep::Integer(5), PyRep::Integer(1), PyRep::Integer(2), PyRep::Integer(1)]),
        PyRep::Tuple(vec![PyRep::Integer(6), PyRep::Integer(1), PyRep::List(vec![PyRep::Integer(1), PyRep::Integer(2)]), PyRep::Integer(i64::from(p0_res)), PyRep::Integer(1)]),
        PyRep::Tuple(vec![PyRep::Integer(9), PyRep::Integer(1)]),
        PyRep::Tuple(vec![PyRep::Integer(10), PyRep::Integer(1), PyRep::Integer(2268), PyRep::Real(0.02)]),
        PyRep::Tuple(vec![PyRep::Integer(14), PyRep::Integer(1), PyRep::Integer(0), PyRep::Real(0.0), PyRep::Real(0.0)]),
    ] {
        assert_eq!(
            handle_pi_colonies(
                &ctx,
                &mut sess,
                "planetMgr",
                "UserUpdateNetwork",
                &[PyRep::Integer(planet_id), PyRep::List(vec![cmd])],
                &kw,
                None,
            )
            .unwrap()
            .unwrap_err()
            .code,
            "CannotManagePlanetWithoutCommandCenter"
        );
    }

    // Deploy CC + place ECU (102), factory (103), storage (104), links, route, schematic, ECU program, head ops!
    let bound = BoundObjectEntry {
        bound_id: 2,
        session_id: 1,
        user_id: 1,
        character_id: cid,
        service: "planetMgr".into(),
        object_id: planet_id,
        oid_str: format!("N=2:{planet_id}"),
        ref_id: 2,
        is_simulated_stub: false,
    };
    let deploy_ok = handle_pi_colonies(
        &ctx,
        &mut sess,
        "planetMgr",
        "UserUpdateNetwork",
        &[PyRep::List(vec![
            PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(101), PyRep::Integer(i64::from(cc_tid)), PyRep::Real(0.0), PyRep::Real(0.0)]),
            PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(102), PyRep::Integer(i64::from(ecu_tid)), PyRep::Real(0.05), PyRep::Real(0.05)]),
            PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(103), PyRep::Integer(i64::from(factory_tid)), PyRep::Real(0.06), PyRep::Real(0.05)]),
            PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(104), PyRep::Integer(i64::from(storage_tid)), PyRep::Real(0.07), PyRep::Real(0.05)]),
            PyRep::Tuple(vec![PyRep::Integer(3), PyRep::Integer(102), PyRep::Integer(103), PyRep::Integer(0)]),
            PyRep::Tuple(vec![PyRep::Integer(3), PyRep::Integer(103), PyRep::Integer(104), PyRep::Integer(0)]),
            // Command 5 upgrade link to level 2
            PyRep::Tuple(vec![PyRep::Integer(5), PyRep::Integer(102), PyRep::Integer(103), PyRep::Integer(2)]),
            // Command 6 route 500 across 102->103->104, then overwrite route 500 with different qty
            PyRep::Tuple(vec![PyRep::Integer(6), PyRep::Integer(500), PyRep::List(vec![PyRep::Integer(102), PyRep::Integer(103), PyRep::Integer(104)]), PyRep::Integer(i64::from(p0_res)), PyRep::Integer(10)]),
            PyRep::Tuple(vec![PyRep::Integer(6), PyRep::Integer(500), PyRep::List(vec![PyRep::Integer(102), PyRep::Integer(103), PyRep::Integer(104)]), PyRep::Integer(i64::from(p0_res)), PyRep::Integer(5)]),
            // Command 7 with 3 args sets schematic; Command 8 overrides it
            PyRep::Tuple(vec![PyRep::Integer(7), PyRep::Integer(103), PyRep::Integer(i64::from(schem_id))]),
            PyRep::Tuple(vec![PyRep::Integer(8), PyRep::Integer(103), PyRep::Integer(i64::from(schem_id))]),
            // Command 10 with explicit 3-tuple head + explicit expiryTime
            PyRep::keyval([
                ("commandID", PyRep::Integer(10)),
                ("pinID", PyRep::Integer(102)),
                ("resourceTypeID", PyRep::Integer(i64::from(p0_res))),
                ("cycleTimeSeconds", PyRep::Integer(300)),
                ("heads", PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Real(0.06), PyRep::Real(0.06)])])),
                ("expiryTime", PyRep::Integer(1_776_003_600)),
            ]),
        ])],
        &kw,
        Some(&bound),
    )
    .unwrap()
    .unwrap();
    assert_eq!(deploy_ok.dict_get("pinsCount"), Some(&PyRep::Integer(4)));
    assert_eq!(deploy_ok.dict_get("linksCount"), Some(&PyRep::Integer(2)));

    // Fetch real server pin IDs
    let col_net = ctx.db.with_snapshot(|s| load_pi_network(s, cid, planet_id, 0));
    let ecu_id = col_net.pins[1].pin_id;
    let fac_id = col_net.pins[2].pin_id;
    let sto_id = col_net.pins[3].pin_id;

    // Duplicate CC on same planet -> CannotBuildMultipleCommandPins; CannotPlaceCommandCenterNotEnoughSkill on another planet
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "UserUpdateNetwork",
            &[PyRep::Integer(planet_id), PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(200), PyRep::Integer(i64::from(cc_tid)), PyRep::Real(0.2), PyRep::Real(0.2)])])],
            &kw,
            None,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CannotBuildMultipleCommandPins"
    );
    let other_planet = ctx
        .sde
        .solar_systems
        .get(&sys_id)
        .unwrap()
        .planet_ids
        .iter()
        .copied()
        .find(|&p| p != planet_id && resolve_sde_planet_p0_extraction(&ctx, sys_id, p, None).is_ok())
        .unwrap();
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "UserUpdateNetwork",
            &[PyRep::Integer(other_planet), PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(200), PyRep::Integer(i64::from(cc_tid)), PyRep::Real(0.2), PyRep::Real(0.2)])])],
            &kw,
            None,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CannotPlaceCommandCenterNotEnoughSkill"
    );

    // Command 9: CCU skill 0 -> CantUpgradeCommandCenterSkillRequired; InvalidArgument (0, 6); CannotBuildNotEnoughCash
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "UserUpdateNetwork",
            &[PyRep::Integer(planet_id), PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(9), PyRep::Integer(6)])])],
            &kw,
            None,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "InvalidArgument"
    );
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "UserUpdateNetwork",
            &[PyRep::Integer(planet_id), PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(9), PyRep::Integer(1)])])],
            &kw,
            None,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CantUpgradeCommandCenterSkillRequired"
    );

    // Command 5 errors: <= current level (1 on level-2 link), missing link; Command 4 prunes routes when link removed
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "UserUpdateNetwork",
            &[PyRep::Integer(planet_id), PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(5), PyRep::Integer(ecu_id), PyRep::Integer(fac_id), PyRep::Integer(1)])])],
            &kw,
            None,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "InvalidArgument"
    );
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "UserUpdateNetwork",
            &[PyRep::Integer(planet_id), PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(5), PyRep::Integer(ecu_id), PyRep::Integer(sto_id), PyRep::Integer(2)])])],
            &kw,
            None,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "NotFound"
    );

    // Command 14/15: out-of-range head, update existing head 0, add heads 1..=9, 10th new (cmd 15) -> CannotPlaceHeadLimitReached
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "UserUpdateNetwork",
            &[PyRep::Integer(planet_id), PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(14), PyRep::Integer(ecu_id), PyRep::Integer(0), PyRep::Real(1.5), PyRep::Real(1.5)])])],
            &kw,
            None,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CannotPlaceHeadTooFarAway"
    );
    let head_cmds: Vec<PyRep> = (0..10)
        .map(|hid| {
            // Head ID 1 was installed with the program above; move it with 15 and add 0, 2..=9 with 14.
            let cmd = if hid == 1 { 15 } else { 14 };
            PyRep::Tuple(vec![
                PyRep::Integer(cmd),
                PyRep::Integer(ecu_id),
                PyRep::Integer(hid),
                PyRep::Real(0.05 + 0.005 * (hid as f64)),
                PyRep::Real(0.05),
            ])
        })
        .collect();
    handle_pi_colonies(
        &ctx,
        &mut sess,
        "planetMgr",
        "UserUpdateNetwork",
        &[PyRep::Integer(planet_id), PyRep::List(head_cmds)],
        &kw,
        None,
    )
    .unwrap()
    .unwrap();
    let extra_head_cmd = vec![PyRep::Tuple(vec![
        PyRep::Integer(14),
        PyRep::Integer(ecu_id),
        PyRep::Integer(10),
        PyRep::Real(0.05),
        PyRep::Real(0.05),
    ])];
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "UserUpdateNetwork",
            &[PyRep::Integer(planet_id), PyRep::List(extra_head_cmd)],
            &kw,
            None,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CannotPlaceHeadLimitReached"
    );

    // Command 4 deletes link ecu->fac and prunes route 500; Command 2 deletes storage pin & its remaining link
    let del_res = handle_pi_colonies(
        &ctx,
        &mut sess,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(planet_id),
            PyRep::List(vec![
                PyRep::Tuple(vec![PyRep::Integer(4), PyRep::Integer(ecu_id), PyRep::Integer(fac_id)]),
                PyRep::Tuple(vec![PyRep::Integer(2), PyRep::Integer(sto_id)]),
            ]),
        ],
        &kw,
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(del_res.dict_get("linksCount"), Some(&PyRep::Integer(0)));
    let after_del = ctx.db.with_snapshot(|s| load_pi_network(s, cid, planet_id, 0));
    assert!(after_del.routes.is_empty());

    // Zero balance hits InsufficientFunds on pin placement & command 9 upgrade
    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.get_mut(&cid).unwrap().get_mut(&2505).unwrap().level = 5;
        snap.characters.get_mut(&cid).unwrap().balance = IskCents(0);
    });
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "UserUpdateNetwork",
            &[PyRep::Integer(planet_id), PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(i64::from(storage_tid)), PyRep::Real(0.08), PyRep::Real(0.05)])])],
            &kw,
            None,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CannotBuildNotEnoughCash"
    );
    assert_eq!(
        handle_pi_colonies(
            &ctx,
            &mut sess,
            "planetMgr",
            "UserUpdateNetwork",
            &[PyRep::Integer(planet_id), PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(9), PyRep::Integer(1)])])],
            &kw,
            None,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CannotBuildNotEnoughCash"
    );
}

#[test]
fn handle_pi_colonies_unknown_returns_none_and_user_update_network_dispatches_kill_mutants() {
    let (ctx, _clock) = make_pi_ctx();
    let (sys_id, planet_id, cc_tid, _, _, _, _, _, _) = find_sde_pi_fixtures(&ctx);
    let cid = 90_711_001_i64;
    let ship_id = 1_711_001_i64;
    seed_char(&ctx, cid, sys_id, ship_id, 10_000_000, 3, 3);
    let mut sess = auth_session(cid as u64, cid, 98_000_001, sys_id);
    sess.ship_id = Some(ship_id);
    let kw = HashMap::new();

    // 1. Unrelated service returns None (kills `handle_pi_colonies -> Some(Ok(Default::default()))`)
    assert!(
        handle_pi_colonies(&ctx, &mut sess, "marketProxy", "GetMarketGroups", &[], &kw, None)
            .is_none()
    );

    // 2. Empty command stream fails explicitly with InvalidCommandStream
    let empty_err = handle_pi_colonies(
        &ctx,
        &mut sess,
        "planetMgr",
        "UserUpdateNetwork",
        &[PyRep::Integer(planet_id), PyRep::List(Vec::new())],
        &kw,
        None,
    )
    .expect("UserUpdateNetwork must return Some")
    .unwrap_err();
    assert_eq!(empty_err.code, "InvalidArgument");

    // 3. Valid Command Center placement persists colony and returns populated keyval
    //    (kills `handle_pi_colonies -> None` and `delete arm ("planetMgr", "UserUpdateNetwork")`).
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            950_001,
            InventoryItemRecord {
                item_id: 950_001,
                type_id: cc_tid,
                owner_id: cid,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 1,
                ..Default::default()
            },
        );
    });
    let res = handle_pi_colonies(
        &ctx,
        &mut sess,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(planet_id),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(1),
                PyRep::Integer(101),
                PyRep::Integer(i64::from(cc_tid)),
                PyRep::Real(0.1),
                PyRep::Real(0.1),
            ])]),
        ],
        &kw,
        None,
    )
    .expect("UserUpdateNetwork must return Some")
    .expect("Command Center placement succeeds");
    assert_eq!(res.dict_get("pinsCount"), Some(&PyRep::Integer(1)));
    assert!(ctx
        .db
        .with_snapshot(|s| s.planetary_colonies.contains_key(&(cid, planet_id))));
}

#[test]
fn test_pi_extractor_reinstall_preserves_planetary_depletion_state() {
    let (ctx, clock) = make_pi_ctx();
    let (sys_id, planet_id, cc_tid, _, _, _, ecu_tid, storage_tid, p0_res) =
        find_sde_pi_fixtures(&ctx);
    let cid = 90_712_001_i64;
    let ship_id = 1_712_001_i64;
    seed_char(&ctx, cid, sys_id, ship_id, 10_000_000, 3, 5);
    let mut sess = auth_session(cid as u64, cid, 98_000_001, sys_id);
    sess.ship_id = Some(ship_id);
    let kw = HashMap::new();

    let t0 = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            950_011,
            InventoryItemRecord {
                item_id: 950_011,
                type_id: cc_tid,
                owner_id: cid,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 1,
                ..Default::default()
            },
        );
        let mut depl = load_planet_depletion(snap, planet_id);
        depl.planet_id = planet_id;
        depl.resource_depletion.insert(p0_res, 0.20);
        depl.nugget_layers.push(PiNuggetLayer {
            resource_type_id: p0_res,
            latitude: 0.05,
            longitude: 0.05,
            radius: 0.15,
            boost: 0.10,
        });
        save_planet_depletion(snap, &depl);
    });

    handle_pi_colonies(
        &ctx,
        &mut sess,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(planet_id),
            PyRep::List(vec![
                PyRep::Tuple(vec![
                    PyRep::Integer(1),
                    PyRep::Integer(101),
                    PyRep::Integer(i64::from(cc_tid)),
                    PyRep::Real(0.0),
                    PyRep::Real(0.0),
                ]),
                PyRep::Tuple(vec![
                    PyRep::Integer(1),
                    PyRep::Integer(102),
                    PyRep::Integer(i64::from(ecu_tid)),
                    PyRep::Real(0.05),
                    PyRep::Real(0.05),
                ]),
                PyRep::Tuple(vec![
                    PyRep::Integer(1),
                    PyRep::Integer(103),
                    PyRep::Integer(i64::from(storage_tid)),
                    PyRep::Real(0.07),
                    PyRep::Real(0.05),
                ]),
                PyRep::Tuple(vec![
                    PyRep::Integer(3),
                    PyRep::Integer(102),
                    PyRep::Integer(103),
                    PyRep::Integer(0),
                ]),
                PyRep::Tuple(vec![
                    PyRep::Integer(6),
                    PyRep::Integer(500),
                    PyRep::List(vec![PyRep::Integer(102), PyRep::Integer(103)]),
                    PyRep::Integer(i64::from(p0_res)),
                    PyRep::Integer(10),
                ]),
                PyRep::keyval([
                    ("commandID", PyRep::Integer(10)),
                    ("pinID", PyRep::Integer(102)),
                    ("resourceTypeID", PyRep::Integer(i64::from(p0_res))),
                    ("cycleTimeSeconds", PyRep::Integer(900)),
                    ("heads", PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Real(0.06), PyRep::Real(0.06)])])),
                    ("durationSeconds", PyRep::Integer(86_400)),
                ]),
            ]),
        ],
        &kw,
        None,
    )
    .expect("UserUpdateNetwork must return Some")
    .expect("initial colony and program setup must succeed");

    let initial_net = ctx.db.with_snapshot(|s| load_pi_network(s, cid, planet_id, 0));
    let ecu_id = initial_net.pins[1].pin_id;

    // Simulate first 6 hours (12 canonical cycles) on run #1 via unified depletion simulation.
    let first_half = ctx.db.with_mut_snapshot(|snap| {
        let mut col = snap.planetary_colonies.get(&(cid, planet_id)).cloned().unwrap();
        let mut net = load_pi_network(snap, cid, planet_id, col.command_center_level);
        let (ext, _) = crate::services::industry_pi::pi_helpers::advance_colony_and_update_depletion(
            &ctx,
            snap,
            planet_id,
            &mut col,
            &mut net,
            t0,
            21_600,
            t0 + 21_600,
            true,
        );
        snap.planetary_colonies.insert((cid, planet_id), col);
        save_pi_network(snap, cid, planet_id, &net);
        ext
    });
    assert!(first_half > 0);
    let mid_depl = ctx.db.with_snapshot(|s| load_planet_depletion(s, planet_id));
    let mid_pressure = mid_depl
        .colony_extraction_pressure
        .get(&p0_res)
        .copied()
        .unwrap_or(0.0);
    assert!(
        mid_pressure > 0.0,
        "colony_extraction_pressure must accumulate during run #1"
    );
    let expected_gm_after_6h = 0.20 * 0.5_f64.powf(21_600.0 / 43_200.0);
    let mid_gm = mid_depl.resource_depletion.get(&p0_res).copied().unwrap_or(0.0);
    assert!(
        (mid_gm - expected_gm_after_6h).abs() < 1e-6 && mid_gm < 0.20,
        "normal colony simulation must let GM resource_depletion decay naturally (~{expected_gm_after_6h}) without adding extraction depletion, got {mid_gm}"
    );

    // Re-install the extractor program after 6 hours; unified planetary pressure must persist monotonically without double-depletion.
    clock.advance_secs(21_600);
    handle_pi_colonies(
        &ctx,
        &mut sess,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(planet_id),
            PyRep::List(vec![PyRep::keyval([
                ("commandID", PyRep::Integer(10)),
                ("pinID", PyRep::Integer(ecu_id)),
                ("resourceTypeID", PyRep::Integer(i64::from(p0_res))),
                ("cycleTimeSeconds", PyRep::Integer(900)),
                ("heads", PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Real(0.06), PyRep::Real(0.06)])])),
                ("durationSeconds", PyRep::Integer(86_400)),
            ])]),
        ],
        &kw,
        None,
    )
    .expect("UserUpdateNetwork must return Some")
    .expect("extractor reinstall succeeds");

    let (post_reinstall_net, depl_after) = ctx.db.with_snapshot(|s| {
        (
            load_pi_network(s, cid, planet_id, 0),
            load_planet_depletion(s, planet_id),
        )
    });
    assert!(
        post_reinstall_net.pins[1].extractor_depletion_cycles >= 11.9,
        "pin must retain canonical depletion cycles across reinstall, got {}",
        post_reinstall_net.pins[1].extractor_depletion_cycles
    );
    assert!(
        post_reinstall_net
            .resource_depletion_cycles
            .get(&p0_res)
            .copied()
            .unwrap_or(0.0)
            >= 11.9
    );
    let after_gm = depl_after.resource_depletion.get(&p0_res).copied().unwrap_or(0.0);
    assert!(
        (after_gm - mid_gm).abs() < 1e-6,
        "reinstall must not inflate GM resource_depletion (expected ~{mid_gm}, got {after_gm})"
    );
    let post_reinstall_pressure = depl_after
        .colony_extraction_pressure
        .get(&p0_res)
        .copied()
        .unwrap_or(0.0);
    assert!(
        (post_reinstall_pressure - mid_pressure).abs() < 1e-6,
        "reinstalling after settling run #1 must preserve exact colony_extraction_pressure ({mid_pressure}) without double-depletion, got {post_reinstall_pressure}"
    );
    assert_eq!(depl_after.nugget_layers.len(), 1);
    assert!(!depl_after.local_depletion.is_empty());

    // Simulate 6 hours on the reinstalled program; depleted unified pressure must yield less than fresh run #1.
    let second_half = ctx.db.with_mut_snapshot(|snap| {
        let mut col = snap.planetary_colonies.get(&(cid, planet_id)).cloned().unwrap();
        let mut net = load_pi_network(snap, cid, planet_id, col.command_center_level);
        // Clear storage contents so storage cap never masks yield comparison.
        for p in &mut net.pins {
            p.contents.clear();
        }
        let now_u = ctx.now_unix();
        let (ext, _) = crate::services::industry_pi::pi_helpers::advance_colony_and_update_depletion(
            &ctx,
            snap,
            planet_id,
            &mut col,
            &mut net,
            now_u,
            21_600,
            now_u + 21_600,
            true,
        );
        snap.planetary_colonies.insert((cid, planet_id), col);
        save_pi_network(snap, cid, planet_id, &net);
        ext
    });
    assert!(
        second_half < first_half,
        "reinstalled program yield ({second_half}) must reflect prior planetary depletion (< {first_half})"
    );
}

#[test]
fn test_pi_reinstall_no_double_depletion_cap_bypass_or_lost_recovery() {
    let (ctx, clock) = make_pi_ctx();
    let (sys_id, planet_id, cc_tid, _, _, _, ecu_tid, storage_tid, p0_res) =
        find_sde_pi_fixtures(&ctx);
    let cid = 90_712_002_i64;
    let ship_id = 1_712_002_i64;
    seed_char(&ctx, cid, sys_id, ship_id, 10_000_000, 3, 5);
    let mut sess = auth_session(cid as u64, cid, 98_000_002, sys_id);
    sess.ship_id = Some(ship_id);
    let kw = HashMap::new();
    let t0 = ctx.now_unix();

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            950_012,
            InventoryItemRecord {
                item_id: 950_012,
                type_id: cc_tid,
                owner_id: cid,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 1,
                ..Default::default()
            },
        );
        // GM baseline = 0.0; seed an idle colony_extraction_pressure with an older GM timestamp so
        // pre-install idle recovery uses `colony_pressure_last_unix` independently of `last_updated_unix`.
        let mut depl = load_planet_depletion(snap, planet_id);
        depl.planet_id = planet_id;
        depl.colony_extraction_pressure.insert(p0_res, 40_000.0); // 0.40 cap
        depl.colony_pressure_last_unix = t0;
        depl.last_updated_unix = t0;
        save_planet_depletion(snap, &depl);
    });

    // Advance 12h idle (43,200s): if GM `last_updated_unix` moved closer via an uncoupled refresh,
    // `colony_pressure_last_unix` must still recover the full 12h half-life (0.40 -> 0.20).
    ctx.db.with_mut_snapshot(|snap| {
        let mut depl = load_planet_depletion(snap, planet_id);
        depl.last_updated_unix = t0 + 40_000;
        save_planet_depletion(snap, &depl);
    });
    clock.advance_secs(43_200);

    handle_pi_colonies(
        &ctx,
        &mut sess,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(planet_id),
            PyRep::List(vec![
                PyRep::Tuple(vec![
                    PyRep::Integer(1),
                    PyRep::Integer(101),
                    PyRep::Integer(i64::from(cc_tid)),
                    PyRep::Real(0.0),
                    PyRep::Real(0.0),
                ]),
                PyRep::Tuple(vec![
                    PyRep::Integer(1),
                    PyRep::Integer(102),
                    PyRep::Integer(i64::from(ecu_tid)),
                    PyRep::Real(0.05),
                    PyRep::Real(0.05),
                ]),
                PyRep::Tuple(vec![
                    PyRep::Integer(1),
                    PyRep::Integer(103),
                    PyRep::Integer(i64::from(storage_tid)),
                    PyRep::Real(0.07),
                    PyRep::Real(0.05),
                ]),
                PyRep::Tuple(vec![
                    PyRep::Integer(3),
                    PyRep::Integer(102),
                    PyRep::Integer(103),
                    PyRep::Integer(0),
                ]),
                PyRep::Tuple(vec![
                    PyRep::Integer(6),
                    PyRep::Integer(500),
                    PyRep::List(vec![PyRep::Integer(102), PyRep::Integer(103)]),
                    PyRep::Integer(i64::from(p0_res)),
                    PyRep::Integer(10),
                ]),
                PyRep::keyval([
                    ("commandID", PyRep::Integer(10)),
                    ("pinID", PyRep::Integer(102)),
                    ("resourceTypeID", PyRep::Integer(i64::from(p0_res))),
                    ("cycleTimeSeconds", PyRep::Integer(1_800)),
                    ("heads", PyRep::List(vec![
                        PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Real(0.06), PyRep::Real(0.06)]),
                        PyRep::Tuple(vec![PyRep::Integer(2), PyRep::Real(0.10), PyRep::Real(0.10)]),
                    ])),
                    ("durationSeconds", PyRep::Integer(86_400)),
                ]),
            ]),
        ],
        &kw,
        None,
    )
    .expect("UserUpdateNetwork handled")
    .expect("initial colony and program succeed");

    let initial_net = ctx.db.with_snapshot(|s| load_pi_network(s, cid, planet_id, 0));
    let ecu_id = initial_net.pins[1].pin_id;
    let recovered_pressure = ctx.db.with_snapshot(|s| {
        load_planet_depletion(s, planet_id)
            .colony_extraction_pressure
            .get(&p0_res)
            .copied()
            .unwrap_or(0.0)
    });
    assert!(
        (recovered_pressure - 20_000.0).abs() < 1e-3,
        "12h idle recovery must use colony_pressure_last_unix independently of last_updated_unix (expected ~20000, got {recovered_pressure})"
    );

    // Run 3h (6 cycles * 1,800s) WITHOUT manually calling advance_colony_and_update_depletion first,
    // then immediately reinstall via UserUpdateNetwork cmd 10.
    // Reinstall must settle those 6 cycles into pending_login_extracted ONCE (no double-depletion on GetColony)
    // and never mutate GM resource_depletion or bypass the 0.40 cap.
    clock.advance_secs(10_800);
    handle_pi_colonies(
        &ctx,
        &mut sess,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(planet_id),
            PyRep::List(vec![PyRep::keyval([
                ("commandID", PyRep::Integer(10)),
                ("pinID", PyRep::Integer(ecu_id)),
                ("resourceTypeID", PyRep::Integer(i64::from(p0_res))),
                ("cycleTimeSeconds", PyRep::Integer(1_800)),
                ("heads", PyRep::List(vec![
                    PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Real(0.16), PyRep::Real(0.16)]),
                    PyRep::Tuple(vec![PyRep::Integer(2), PyRep::Real(0.20), PyRep::Real(0.20)]),
                ])),
                ("durationSeconds", PyRep::Integer(86_400)),
            ])]),
        ],
        &kw,
        None,
    )
    .expect("reinstall cmd 10 handled")
    .expect("reinstall cmd 10 ok");

    let (pressure_right_after_reinstall, col_after_reinstall) = ctx.db.with_snapshot(|s| {
        (
            load_planet_depletion(s, planet_id)
                .colony_extraction_pressure
                .get(&p0_res)
                .copied()
                .unwrap_or(0.0),
            s.planetary_colonies.get(&(cid, planet_id)).cloned().unwrap(),
        )
    });
    assert!(
        col_after_reinstall.extracted_commodities.get(&p0_res).copied().unwrap_or(0) > 0,
        "reinstall must settle elapsed 6 cycles prior to overwriting program_install_unix"
    );

    // Calling GetColony immediately at the same timestamp must not settle those 6 cycles a second time.
    handle_pi_colonies(
        &ctx,
        &mut sess,
        "planetMgr",
        "GetColony",
        &[PyRep::Integer(planet_id)],
        &kw,
        None,
    )
    .expect("GetColony handled")
    .expect("GetColony ok");

    let (depl_after_get, scale_after_get) = ctx.db.with_snapshot(|s| {
        (
            load_planet_depletion(s, planet_id),
            crate::services::industry_pi::pi_resource_helpers::planet_resource_yield_scale(
                &ctx.sde,
                s,
                planet_id,
                p0_res,
                ctx.now_unix(),
            ),
        )
    });
    assert!(
        (depl_after_get
            .colony_extraction_pressure
            .get(&p0_res)
            .copied()
            .unwrap_or(0.0)
            - pressure_right_after_reinstall)
            .abs()
            < 1e-6,
        "GetColony after reinstall must not double-count already-settled extraction pressure"
    );
    assert!(
        depl_after_get.resource_depletion.is_empty(),
        "reinstall must not write into GM resource_depletion"
    );

    // Heavy 10-head extraction over 24h cannot breach the 0.40 colony depletion cap (`yield_scale >= 0.60`).
    clock.advance_secs(86_400);
    handle_pi_colonies(
        &ctx,
        &mut sess,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(planet_id),
            PyRep::List(vec![PyRep::keyval([
                ("commandID", PyRep::Integer(10)),
                ("pinID", PyRep::Integer(ecu_id)),
                ("resourceTypeID", PyRep::Integer(i64::from(p0_res))),
                ("cycleTimeSeconds", PyRep::Integer(1_800)),
                ("heads", PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Real(0.25), PyRep::Real(0.25)])])),
                ("durationSeconds", PyRep::Integer(86_400)),
            ])]),
        ],
        &kw,
        None,
    )
    .expect("heavy reinstall handled")
    .expect("heavy reinstall ok");

    let (depl_heavy, scale_heavy) = ctx.db.with_snapshot(|s| {
        (
            load_planet_depletion(s, planet_id),
            crate::services::industry_pi::pi_resource_helpers::planet_resource_yield_scale(
                &ctx.sde,
                s,
                planet_id,
                p0_res,
                ctx.now_unix(),
            ),
        )
    });
    assert!(
        scale_after_get >= 0.60 - 1e-9 && scale_heavy >= 0.60 - 1e-9,
        "repeated reinstall + heavy extraction must obey the 0.40 colony cap (scale >= 0.60, got {scale_after_get} / {scale_heavy})"
    );
    assert!(depl_heavy.resource_depletion.is_empty());
}
