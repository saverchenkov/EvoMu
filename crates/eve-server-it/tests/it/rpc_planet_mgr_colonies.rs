//! Integration tests for Planet Manager (`planetMgr`) colony networks, pins, and resource surveys:
//! UserUpdateNetwork, GetCommandCenterLevel, GetPin, GetExtractorsForPlanet,
//! GetCommandPinsForPlanet, GetColony, GetFullNetworkForOwner, UserAbandonPlanet,
//! GetPlanetInfo, GetPlanetResourceInfo, GetResourceData, GetPlanetsForChar,
//! GetProgramResultInfo, GetLocalDistributionReport, id, planetID.

use crate::common;
use eve_db::{InventoryFlag, InventoryItemRecord, IskCents, TrainedSkillRecord, TypeId};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_server::router::ServerContext;
use eve_server_economy::services::industry_pi::MAX_DISPLAY_QUALITY;
use std::collections::HashMap;

const JITA_SOLAR_SYSTEM_ID: u32 = 30_000_142;
const JITA_PLANET_ID: i64 = 40_009_082;

const COMMAND_CENTER_UPGRADES_SKILL: TypeId = 2505;
const INTERPLANETARY_CONSOLIDATION_SKILL: TypeId = 2495;
const REMOTE_SENSING_SKILL: TypeId = 13279;
const PLANETOLOGY_SKILL: TypeId = 2406;
const ADV_PLANETOLOGY_SKILL: TypeId = 2403;

const GAS_COMMAND_CENTER_TYPE_ID: TypeId = 2534;
const GAS_EXTRACTOR_TYPE_ID: TypeId = 2848;
const GAS_BASIC_FACILITY_TYPE_ID: TypeId = 2492;
const GAS_LAUNCHPAD_TYPE_ID: TypeId = 2543;

async fn setup_pilot(ctx: &ServerContext, session_id: u64, username: &str, password: &str, char_id: i64) -> SessionState {
    let mut sess = SessionState::new(session_id);
    common::login_pilot(ctx, &mut sess, username, password).await;
    ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(char_id)], &HashMap::new(), None)
        .await
        .expect("SelectCharacterID");
    sess
}

async fn rpc(ctx: &ServerContext, sess: &mut SessionState, service: &str, method: &str, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    ctx.dispatch_rpc(sess, service, None, method, args, &HashMap::new(), None).await
}

fn seed_cargo_item(snap: &mut eve_db::WorldStateSnapshot, type_id: TypeId, owner_id: i64, location_id: i64, quantity: i32) -> i64 {
    snap.next_entity_id += 1;
    let item_id = snap.next_entity_id;
    snap.items.insert(
        item_id,
        InventoryItemRecord {
            item_id,
            type_id,
            owner_id,
            location_id,
            flag: InventoryFlag::Cargo,
            quantity,
            singleton: false,
            version: 1,
            dynamic_attributes: HashMap::new(),
            source_mutaplasmid_id: None,
            insured_payout_isk: 0.0,
            is_blueprint_copy: false,
            blueprint_runs_remaining: None,
        },
    );
    item_id
}

fn grant_pi_skills(snap: &mut eve_db::WorldStateSnapshot, char_id: i64) {
    if let Some(ch) = snap.characters.get_mut(&char_id) {
        ch.balance = IskCents::from_isk(100_000_000);
        ch.station_id = None;
        ch.structure_id = None;
        ch.solar_system_id = JITA_SOLAR_SYSTEM_ID;
    }
    let sk = snap.skills.entry(char_id).or_default();
    for (stid, lvl) in [
        (COMMAND_CENTER_UPGRADES_SKILL, 5),
        (INTERPLANETARY_CONSOLIDATION_SKILL, 4),
        (REMOTE_SENSING_SKILL, 4),
        (PLANETOLOGY_SKILL, 3),
        (ADV_PLANETOLOGY_SKILL, 2),
    ] {
        sk.insert(stid, TrainedSkillRecord { type_id: stid, level: lvl, skill_points: 256_000.0 });
    }
}

fn get_i64(rep: &PyRep, key: &str) -> Option<i64> {
    rep.dict_get(key).and_then(|v| v.as_i64())
}

fn get_bool(rep: &PyRep, key: &str) -> Option<bool> {
    rep.dict_get(key).and_then(|v| v.as_bool())
}

fn cmd_pin(id: i64, tid: TypeId, lat: f64, lon: f64) -> PyRep {
    PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(id), PyRep::Integer(tid as i64), PyRep::Real(lat), PyRep::Real(lon)])
}

fn cmd_link(a: i64, b: i64) -> PyRep {
    PyRep::Tuple(vec![PyRep::Integer(3), PyRep::Integer(a), PyRep::Integer(b), PyRep::Integer(0)])
}

fn cmd_upgrade_link(a: i64, b: i64, lvl: i64) -> PyRep {
    PyRep::Tuple(vec![PyRep::Integer(5), PyRep::Integer(a), PyRep::Integer(b), PyRep::Integer(lvl)])
}

fn cmd_upgrade_cc(id: i64, lvl: i64) -> PyRep {
    PyRep::Tuple(vec![PyRep::Integer(9), PyRep::Integer(id), PyRep::Integer(lvl)])
}

fn cmd_schematic(id: i64, sid: i64) -> PyRep {
    PyRep::Tuple(vec![PyRep::Integer(7), PyRep::Integer(id), PyRep::Integer(sid)])
}

fn cmd_route(id: i64, path: &[i64], tid: TypeId, qty: i64) -> PyRep {
    PyRep::Tuple(vec![
        PyRep::Integer(6),
        PyRep::Integer(id),
        PyRep::List(path.iter().map(|&p| PyRep::Integer(p)).collect()),
        PyRep::Integer(tid as i64),
        PyRep::Integer(qty),
    ])
}

fn cmd_extractor_program(id: i64, tid: TypeId, radius: f64, heads: i64) -> PyRep {
    let heads_list: Vec<PyRep> = (1..=heads)
        .map(|hid| {
            PyRep::Tuple(vec![
                PyRep::Integer(hid),
                PyRep::Real(0.15 + 0.005 * (hid as f64)),
                PyRep::Real(0.15),
            ])
        })
        .collect();
    PyRep::keyval([
        ("commandID", PyRep::Integer(10)),
        ("pinID", PyRep::Integer(id)),
        ("resourceTypeID", PyRep::Integer(tid as i64)),
        ("headRadius", PyRep::Real(radius)),
        ("heads", PyRep::List(heads_list)),
    ])
}

/// Test colony queries and network lifecycle:
/// UserUpdateNetwork, GetCommandCenterLevel, GetPin, GetExtractorsForPlanet,
/// GetCommandPinsForPlanet, GetColony, GetFullNetworkForOwner, UserAbandonPlanet.
#[tokio::test]
async fn test_planet_mgr_colony_queries_and_network_updates() {
    // parity: rpc:planetMgr.GetColony, rpc:planetMgr.GetCommandCenterLevel, rpc:planetMgr.GetCommandPinsForPlanet, rpc:planetMgr.GetExtractorsForPlanet, rpc:planetMgr.GetFullNetworkForOwner, rpc:planetMgr.GetPin, rpc:planetMgr.UserAbandonPlanet, rpc:planetMgr.UserUpdateNetwork
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);
    let char_id = 90_000_001;
    let mut sess = setup_pilot(&ctx, 1101, "demo", "demo-secret", char_id).await;
    let ship_id = sess.ship_id.expect("Active ship");

    ctx.db.with_mut_snapshot(|snap| {
        grant_pi_skills(snap, char_id);
        seed_cargo_item(snap, GAS_COMMAND_CENTER_TYPE_ID, char_id, ship_id, 1);
    });

    let res_info = rpc(&ctx, &mut sess, "planetMgr", "GetPlanetResourceInfo", &[PyRep::Integer(JITA_PLANET_ID)])
        .await
        .expect("GetPlanetResourceInfo");
    let PyRep::Dict(res_entries) = res_info else {
        panic!("Expected PyRep::Dict from GetPlanetResourceInfo");
    };
    let first_p0_tid = res_entries[0].0.as_i64().expect("first P0 typeID") as TypeId;

    let p1_schem_id = ctx
        .sde
        .planet_schematics
        .iter()
        .find(|(_, s)| {
            s.cycle_time == 1800
                && s.pins.contains(&GAS_BASIC_FACILITY_TYPE_ID)
                && s.types.iter().any(|t| t.is_input && t.type_id == first_p0_tid)
        })
        .map(|(&id, _)| i64::from(id))
        .expect("P1 schematic for first_p0_tid on GAS_BASIC_FACILITY_TYPE_ID");

    // 1. UserUpdateNetwork: build full colony network
    let update_commands = vec![
        cmd_pin(101, GAS_COMMAND_CENTER_TYPE_ID, 0.10, 0.10),
        cmd_upgrade_cc(101, 3),
        cmd_pin(102, GAS_EXTRACTOR_TYPE_ID, 0.11, 0.11),
        cmd_pin(103, GAS_BASIC_FACILITY_TYPE_ID, 0.12, 0.12),
        cmd_pin(104, GAS_LAUNCHPAD_TYPE_ID, 0.13, 0.13),
        cmd_link(101, 102),
        cmd_link(102, 103),
        cmd_link(103, 104),
        cmd_upgrade_link(102, 103, 1),
        cmd_schematic(103, p1_schem_id),
        cmd_route(501, &[102, 103], first_p0_tid, 3_000),
        cmd_extractor_program(102, first_p0_tid, 0.02, 3),
    ];

    let net_rep = rpc(&ctx, &mut sess, "planetMgr", "UserUpdateNetwork", &[PyRep::Integer(JITA_PLANET_ID), PyRep::List(update_commands)])
        .await
        .expect("UserUpdateNetwork full colony setup");

    assert_eq!(get_i64(&net_rep, "commandCenterLevel"), Some(3));
    assert_eq!(get_i64(&net_rep, "pinsCount"), Some(4));
    assert_eq!(get_i64(&net_rep, "planetID"), Some(JITA_PLANET_ID));
    let PyRep::List(pins) = net_rep.dict_get("pins").expect("pins list") else { panic!("expected pins list"); };
    assert_eq!(pins.len(), 4);
    let PyRep::List(links) = net_rep.dict_get("links").expect("links list") else { panic!("expected links list"); };
    assert_eq!(links.len(), 3);

    let cc_pin = pins.iter().find(|p| get_i64(p, "typeID") == Some(GAS_COMMAND_CENTER_TYPE_ID as i64)).expect("cc pin");
    let cc_pin_id = get_i64(cc_pin, "pinID").expect("cc pin id");
    let ext_pin = pins.iter().find(|p| get_i64(p, "typeID") == Some(GAS_EXTRACTOR_TYPE_ID as i64)).expect("ext pin");
    let ext_pin_id = get_i64(ext_pin, "pinID").expect("ext pin id");
    let proc_pin = pins.iter().find(|p| get_i64(p, "typeID") == Some(GAS_BASIC_FACILITY_TYPE_ID as i64)).expect("proc pin");
    let proc_pin_id = get_i64(proc_pin, "pinID").expect("proc pin id");

    // 2. GetCommandCenterLevel
    let cc_lvl = rpc(&ctx, &mut sess, "planetMgr", "GetCommandCenterLevel", &[PyRep::Integer(JITA_PLANET_ID)])
        .await
        .expect("GetCommandCenterLevel");
    assert_eq!(cc_lvl.as_i64(), Some(3));

    // 3. GetPin queries across pin types
    let pin_cc = rpc(&ctx, &mut sess, "planetMgr", "GetPin", &[PyRep::Integer(JITA_PLANET_ID), PyRep::Integer(cc_pin_id)])
        .await
        .expect("GetPin CC");
    assert_eq!(get_i64(&pin_cc, "pinID"), Some(cc_pin_id));
    assert_eq!(get_i64(&pin_cc, "typeID"), Some(GAS_COMMAND_CENTER_TYPE_ID as i64));

    let pin_ext = rpc(&ctx, &mut sess, "planetMgr", "GetPin", &[PyRep::Integer(JITA_PLANET_ID), PyRep::Integer(ext_pin_id)])
        .await
        .expect("GetPin Extractor");
    assert_eq!(get_i64(&pin_ext, "pinID"), Some(ext_pin_id));
    assert_eq!(get_i64(&pin_ext, "typeID"), Some(GAS_EXTRACTOR_TYPE_ID as i64));
    assert_eq!(get_i64(&pin_ext, "headCount"), Some(3));
    assert_eq!(get_i64(&pin_ext, "resourceTypeID"), Some(first_p0_tid as i64));

    let pin_proc = rpc(&ctx, &mut sess, "planetMgr", "GetPin", &[PyRep::Integer(JITA_PLANET_ID), PyRep::Integer(proc_pin_id)])
        .await
        .expect("GetPin Processor");
    assert_eq!(get_i64(&pin_proc, "schematicID"), Some(p1_schem_id));
    assert_eq!(get_i64(&pin_proc, "cycleTimeSeconds"), Some(1800));

    let missing_pin = rpc(&ctx, &mut sess, "planetMgr", "GetPin", &[PyRep::Integer(JITA_PLANET_ID), PyRep::Integer(999_999)])
        .await
        .expect_err("PinDoesNotExist");
    assert_eq!(missing_pin.code, "PinDoesNotExist");

    // 4. GetExtractorsForPlanet
    let ext_rep = rpc(&ctx, &mut sess, "planetMgr", "GetExtractorsForPlanet", &[PyRep::Integer(JITA_PLANET_ID)])
        .await
        .expect("GetExtractorsForPlanet");
    let PyRep::List(ext_pins) = ext_rep else { panic!("Expected list from GetExtractorsForPlanet"); };
    assert_eq!(ext_pins.len(), 1);
    assert_eq!(get_i64(&ext_pins[0], "pinID"), Some(ext_pin_id));
    assert_eq!(get_i64(&ext_pins[0], "typeID"), Some(GAS_EXTRACTOR_TYPE_ID as i64));
    assert_eq!(get_i64(&ext_pins[0], "headCount"), Some(3));

    // 5. GetCommandPinsForPlanet
    let cmd_pins_rep = rpc(&ctx, &mut sess, "planetMgr", "GetCommandPinsForPlanet", &[PyRep::Integer(JITA_PLANET_ID)])
        .await
        .expect("GetCommandPinsForPlanet");
    let PyRep::List(cmd_pins) = cmd_pins_rep else { panic!("Expected list from GetCommandPinsForPlanet"); };
    assert_eq!(cmd_pins.len(), 1);
    assert_eq!(get_i64(&cmd_pins[0], "pinID"), Some(cc_pin_id));
    assert_eq!(get_i64(&cmd_pins[0], "typeID"), Some(GAS_COMMAND_CENTER_TYPE_ID as i64));
    assert_eq!(get_i64(&cmd_pins[0], "level"), Some(3));

    // 6. GetColony
    let col_rep = rpc(&ctx, &mut sess, "planetMgr", "GetColony", &[PyRep::Integer(JITA_PLANET_ID)])
        .await
        .expect("GetColony");
    assert_eq!(get_i64(&col_rep, "planetID"), Some(JITA_PLANET_ID));
    assert_eq!(get_i64(&col_rep, "ownerID"), Some(char_id));
    assert_eq!(get_i64(&col_rep, "solarSystemID"), Some(JITA_SOLAR_SYSTEM_ID as i64));
    assert_eq!(get_i64(&col_rep, "pinsCount"), Some(4));
    let PyRep::List(col_pins) = col_rep.dict_get("pins").expect("pins") else { panic!("expected pins"); };
    assert_eq!(col_pins.len(), 4);
    let PyRep::List(col_routes) = col_rep.dict_get("routes").expect("routes") else { panic!("expected routes"); };
    assert_eq!(col_routes.len(), 1);

    // 7. GetFullNetworkForOwner
    let full_net_rep = rpc(&ctx, &mut sess, "planetMgr", "GetFullNetworkForOwner", &[PyRep::Integer(JITA_PLANET_ID)])
        .await
        .expect("GetFullNetworkForOwner");
    assert_eq!(get_i64(&full_net_rep, "planetID"), Some(JITA_PLANET_ID));
    assert_eq!(get_i64(&full_net_rep, "ownerID"), Some(char_id));
    assert_eq!(get_i64(&full_net_rep, "commandCenterLevel"), Some(3));
    let PyRep::List(full_routes) = full_net_rep.dict_get("routes").expect("routes") else { panic!("expected routes"); };
    assert_eq!(full_routes.len(), 1);

    // 8. UserAbandonPlanet: teardown and verify state cleared
    let abandon_rep = rpc(&ctx, &mut sess, "planetMgr", "UserAbandonPlanet", &[PyRep::Integer(JITA_PLANET_ID)])
        .await
        .expect("UserAbandonPlanet");
    assert_eq!(abandon_rep.as_bool(), Some(true));

    let has_colony = ctx.db.with_snapshot(|snap| snap.planetary_colonies.contains_key(&(char_id, JITA_PLANET_ID)));
    assert!(!has_colony);

    let err_after = rpc(&ctx, &mut sess, "planetMgr", "GetColony", &[PyRep::Integer(JITA_PLANET_ID)])
        .await
        .expect_err("NotFound after abandon");
    assert_eq!(err_after.code, "NotFound");

    let cc_lvl_after = rpc(&ctx, &mut sess, "planetMgr", "GetCommandCenterLevel", &[PyRep::Integer(JITA_PLANET_ID)])
        .await
        .expect("GetCommandCenterLevel after abandon");
    assert_eq!(cc_lvl_after.as_i64(), Some(0));
}

/// Test planetary resource surveying, spherical harmonics heatmap, extraction simulation, and planet accessors:
/// GetPlanetInfo, GetPlanetResourceInfo, GetResourceData, GetPlanetsForChar,
/// GetProgramResultInfo, GetLocalDistributionReport, id, planetID.
#[tokio::test]
async fn test_planet_mgr_resource_info_and_planet_queries() {
    // parity: rpc:planetMgr.GetLocalDistributionReport, rpc:planetMgr.GetPlanetInfo, rpc:planetMgr.GetPlanetResourceInfo, rpc:planetMgr.GetPlanetsForChar, rpc:planetMgr.GetProgramResultInfo, rpc:planetMgr.GetResourceData, rpc:planetMgr.id, rpc:planetMgr.planetID
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);
    let char_id = 90_000_001;
    let mut sess = setup_pilot(&ctx, 1102, "demo", "demo-secret", char_id).await;

    // Undock character
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = JITA_SOLAR_SYSTEM_ID;
        }
    });

    // 1. Both GetPlanetResourceInfo and GetResourceData require Remote Sensing (13279) >= 1
    let res_info_unlearned = rpc(&ctx, &mut sess, "planetMgr", "GetPlanetResourceInfo", &[PyRep::Integer(JITA_PLANET_ID)])
        .await
        .expect_err("GetPlanetResourceInfo must require Remote Sensing");
    assert_eq!(res_info_unlearned.code, "PISkillRequiredToSurveyPlanetResources");

    let unlearned_err = rpc(&ctx, &mut sess, "planetMgr", "GetResourceData", &[PyRep::Integer(JITA_PLANET_ID), PyRep::Integer(2268)])
        .await
        .expect_err("PISkillRequiredToSurveyPlanetResources");
    assert_eq!(unlearned_err.code, "PISkillRequiredToSurveyPlanetResources");

    // Train skills for survey: Remote Sensing 4, Planetology 3, Advanced Planetology 2
    ctx.db.with_mut_snapshot(|snap| {
        grant_pi_skills(snap, char_id);
    });

    // 2. GetPlanetResourceInfo returns {resourceTypeID: quality} scaled by V24 MAX_DISPLAY_QUALITY
    // (`appConst.py:1897`), consumed as `quality / MAX_DISPLAY_QUALITY` in `resourceController.py`.
    let res_info = rpc(&ctx, &mut sess, "planetMgr", "GetPlanetResourceInfo", &[PyRep::Integer(JITA_PLANET_ID)])
        .await
        .expect("GetPlanetResourceInfo");
    let PyRep::Dict(res_dict) = res_info else {
        panic!("expected PyRep::Dict from GetPlanetResourceInfo, got {res_info:?}");
    };
    assert!(!res_dict.is_empty());
    let valid_p0_tid = res_dict[0].0.as_i64().expect("resourceTypeID");
    assert!(
        res_dict[0]
            .1
            .as_f64()
            .is_some_and(|q| q > 0.0 && q <= MAX_DISPLAY_QUALITY && (q / MAX_DISPLAY_QUALITY) <= 1.0)
    );
    for (k, v) in &res_dict {
        assert!(k.as_i64().unwrap_or(0) > 0);
        let q = v.as_f64().unwrap_or(0.0);
        assert!(
            q > 0.0 && q <= MAX_DISPLAY_QUALITY,
            "unexpected V24 wire quality {q} (expected (0, {MAX_DISPLAY_QUALITY}])"
        );
        let normalized = q / MAX_DISPLAY_QUALITY;
        assert!(normalized > 0.0 && normalized <= 1.0, "normalized quality {normalized}");
    }

    // Verify Barren planet (Jita I, 40009077) returns distinct P0 resources from Gas planet (Jita IV)
    let jita_i_info = rpc(&ctx, &mut sess, "planetMgr", "GetPlanetResourceInfo", &[PyRep::Integer(40_009_077)])
        .await
        .expect("GetPlanetResourceInfo Jita I Barren");
    let PyRep::Dict(jita_i_dict) = jita_i_info else { panic!("expected Dict for Jita I"); };
    let gas_tids: Vec<i64> = res_dict.iter().filter_map(|(k, _)| k.as_i64()).collect();
    let barren_tids: Vec<i64> = jita_i_dict.iter().filter_map(|(k, _)| k.as_i64()).collect();
    assert_ne!(gas_tids, barren_tids, "Barren and Gas planets must expose distinct SDE resource distributions");

    // 3. GetResourceData: test tuple arguments, KeyVal arguments, Dict arguments, and SH float decode
    let data_tuple = rpc(&ctx, &mut sess, "planetMgr", "GetResourceData", &[PyRep::Integer(JITA_PLANET_ID), PyRep::Integer(valid_p0_tid)])
        .await
        .expect("GetResourceData tuple");
    assert_eq!(get_i64(&data_tuple, "numBands"), Some(17));
    assert_eq!(data_tuple.dict_get("proximity"), Some(&PyRep::Integer(3)));
    assert!(data_tuple.dict_get("inRange").is_none(), "inRange is computed client-side, not sent");
    let PyRep::Bytes(sh_bytes) = data_tuple.dict_get("data").expect("spherical harmonics data") else { panic!("expected bytes"); };
    assert_eq!(sh_bytes.len(), 17 * 17 * 4);
    let sh_coeffs: Vec<f32> = sh_bytes
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    assert_eq!(sh_coeffs.len(), 17 * 17);
    assert!(sh_coeffs.iter().all(|v| v.is_finite()));
    assert!(sh_coeffs[0] > 0.0, "SH l=0 monopole must be positive");
    assert!(sh_coeffs[1..9].iter().any(|c| c.abs() > 1e-5), "SH l=1..2 harmonics must be non-degenerate");

    let kv_arg = PyRep::keyval([("planetID", PyRep::Integer(JITA_PLANET_ID)), ("resourceTypeID", PyRep::Integer(valid_p0_tid))]);
    let data_kv = rpc(&ctx, &mut sess, "planetMgr", "GetResourceData", &[kv_arg]).await.expect("GetResourceData KeyVal");
    assert_eq!(get_i64(&data_kv, "numBands"), Some(17));

    let dict_arg = PyRep::Dict(vec![
        (PyRep::String("planetID".into()), PyRep::Integer(JITA_PLANET_ID)),
        (PyRep::String("resourceTypeID".into()), PyRep::Integer(valid_p0_tid)),
    ]);
    let data_dict = rpc(&ctx, &mut sess, "planetMgr", "GetResourceData", &[dict_arg]).await.expect("GetResourceData Dict");
    assert_eq!(get_i64(&data_dict, "numBands"), Some(17));

    let invalid_res = rpc(&ctx, &mut sess, "planetMgr", "GetResourceData", &[PyRep::Integer(JITA_PLANET_ID), PyRep::Integer(99999)])
        .await
        .expect_err("InvalidArgument");
    assert_eq!(invalid_res.code, "InvalidArgument");

    // 4. GetPlanetInfo before colony deployment
    let planet_info_before = rpc(&ctx, &mut sess, "planetMgr", "GetPlanetInfo", &[PyRep::Integer(JITA_PLANET_ID)])
        .await
        .expect("GetPlanetInfo before");
    assert_eq!(get_i64(&planet_info_before, "planetID"), Some(JITA_PLANET_ID));
    assert_eq!(get_i64(&planet_info_before, "solarSystemID"), Some(JITA_SOLAR_SYSTEM_ID as i64));
    assert_eq!(get_bool(&planet_info_before, "hasColony"), Some(false));
    assert_eq!(get_i64(&planet_info_before, "commandCenterLevel"), Some(0));
    assert_eq!(get_i64(&planet_info_before, "pinsCount"), Some(0));
    let PyRep::List(res_types) = planet_info_before.dict_get("resourceTypes").expect("resourceTypes") else { panic!("expected list"); };
    assert!(!res_types.is_empty());

    // 5. Deploy a small colony (Command Center 201 + Extractor 202)
    let ship_id = sess.ship_id.expect("Ship ID");
    ctx.db.with_mut_snapshot(|snap| {
        seed_cargo_item(snap, GAS_COMMAND_CENTER_TYPE_ID, char_id, ship_id, 1);
    });

    let dep_rep = rpc(
        &ctx,
        &mut sess,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(JITA_PLANET_ID),
            PyRep::List(vec![
                cmd_pin(201, GAS_COMMAND_CENTER_TYPE_ID, 0.1, 0.1),
                cmd_pin(202, GAS_EXTRACTOR_TYPE_ID, 0.2, 0.2),
                cmd_link(201, 202),
                cmd_extractor_program(202, valid_p0_tid as TypeId, 0.02, 4),
            ]),
        ],
    )
    .await
    .expect("Deploy 2-pin colony");

    let PyRep::List(dep_pins) = dep_rep.dict_get("pins").expect("pins list") else { panic!("expected pins"); };
    let ext_pin = dep_pins.iter().find(|p| get_i64(p, "typeID") == Some(GAS_EXTRACTOR_TYPE_ID as i64)).expect("ext pin");
    let ext_pin_id = get_i64(ext_pin, "pinID").expect("ext pin id");

    // Re-query GetPlanetInfo with colony active
    let planet_info_after = rpc(&ctx, &mut sess, "planetMgr", "GetPlanetInfo", &[PyRep::Integer(JITA_PLANET_ID)])
        .await
        .expect("GetPlanetInfo after");
    assert_eq!(get_bool(&planet_info_after, "hasColony"), Some(true));
    assert_eq!(get_i64(&planet_info_after, "pinsCount"), Some(2));

    // 6. GetPlanetsForChar
    let char_planets = rpc(&ctx, &mut sess, "planetMgr", "GetPlanetsForChar", &[]).await.expect("GetPlanetsForChar");
    let PyRep::List(planet_rows) = char_planets else {
        panic!("expected PyRep::List from GetPlanetsForChar, got {char_planets:?}");
    };
    assert!(!planet_rows.is_empty());
    let jita_col = planet_rows
        .iter()
        .find(|row| get_i64(row, "planetID") == Some(JITA_PLANET_ID))
        .expect("Jita colony row in GetPlanetsForChar");
    assert_eq!(get_i64(jita_col, "planetID"), Some(JITA_PLANET_ID));
    assert_eq!(get_i64(jita_col, "solarSystemID"), Some(JITA_SOLAR_SYSTEM_ID as i64));
    assert!(get_i64(jita_col, "planetTypeID").unwrap_or(0) > 0);
    assert!(get_i64(jita_col, "celestialIndex").unwrap_or(0) >= 1);
    assert_eq!(get_i64(jita_col, "numberOfPins"), Some(2));
    let PyRep::List(col_pins) = jita_col
        .dict_get("colonyData")
        .and_then(|c| c.dict_get("pins"))
        .expect("colonyData.pins")
    else {
        panic!("expected colonyData.pins list");
    };
    assert_eq!(col_pins.len(), 2);

    // 7. GetProgramResultInfo
    let prog_info = rpc(
        &ctx,
        &mut sess,
        "planetMgr",
        "GetProgramResultInfo",
        &[
            PyRep::Integer(JITA_PLANET_ID),
            PyRep::Integer(ext_pin_id),
            PyRep::Integer(valid_p0_tid),
            PyRep::List(vec![PyRep::Integer(1), PyRep::Integer(2), PyRep::Integer(3), PyRep::Integer(4)]),
            PyRep::Real(0.02),
        ],
    )
    .await
    .expect("GetProgramResultInfo");
    let PyRep::Tuple(prog_tuple) = &prog_info else {
        panic!("expected (qtyToDistribute, cycleTime, numCycles) 3-tuple from GetProgramResultInfo");
    };
    assert_eq!(prog_tuple.len(), 3);
    assert!(prog_tuple[0].as_i64().unwrap_or(0) > 0);
    assert!(prog_tuple[1].as_i64().unwrap_or(0) >= 300 * 10_000_000);
    assert_eq!(prog_tuple[2].as_i64(), Some(10));

    // 8. GetLocalDistributionReport
    let dist_rep = rpc(&ctx, &mut sess, "planetMgr", "GetLocalDistributionReport", &[PyRep::Integer(JITA_PLANET_ID), PyRep::Integer(ext_pin_id)])
        .await
        .expect("GetLocalDistributionReport");
    assert_eq!(get_i64(&dist_rep, "planetID"), Some(JITA_PLANET_ID));
    assert_eq!(get_i64(&dist_rep, "pinID"), Some(ext_pin_id));
    let PyRep::Dict(dist_rep_dict) = dist_rep.dict_get("report").expect("report dict") else { panic!("expected report dict"); };
    assert!(!dist_rep_dict.is_empty());
    let density_pos1 = dist_rep_dict[0].1.as_f64().unwrap_or(0.0);

    // Verify coordinate-driven distribution changes when pin location moves
    ctx.db.with_mut_snapshot(|snap| {
        let mut net = eve_server_economy::services::industry_pi::load_pi_network(snap, char_id, JITA_PLANET_ID, 3);
        if let Some(pin) = net.pins.iter_mut().find(|p| p.pin_id == ext_pin_id) {
            pin.latitude = 1.25;
            pin.longitude = -2.15;
            pin.extractor_heads.clear();
        }
        eve_server_economy::services::industry_pi::save_pi_network(snap, char_id, JITA_PLANET_ID, &net);
    });
    let dist_rep2 = rpc(&ctx, &mut sess, "planetMgr", "GetLocalDistributionReport", &[PyRep::Integer(JITA_PLANET_ID), PyRep::Integer(ext_pin_id)])
        .await
        .expect("GetLocalDistributionReport pos2");
    let PyRep::Dict(dist_rep_dict2) = dist_rep2.dict_get("report").expect("report dict pos2") else { panic!("expected report dict pos2"); };
    let density_pos2 = dist_rep_dict2[0].1.as_f64().unwrap_or(0.0);
    assert!((density_pos1 - density_pos2).abs() > 1e-6, "Local distribution report must be coordinate-driven");

    // 9. id and planetID accessors
    let id_rep = rpc(&ctx, &mut sess, "planetMgr", "id", &[PyRep::Integer(JITA_PLANET_ID)]).await.expect("id");
    assert_eq!(id_rep.as_i64(), Some(JITA_PLANET_ID));

    let pid_rep = rpc(&ctx, &mut sess, "planetMgr", "planetID", &[PyRep::Integer(JITA_PLANET_ID)]).await.expect("planetID");
    assert_eq!(pid_rep.as_i64(), Some(JITA_PLANET_ID));
}
