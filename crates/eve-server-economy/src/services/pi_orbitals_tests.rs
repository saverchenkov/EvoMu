use super::*;
use crate::router::ServerContext;
use eve_db::{
    InventoryFlag, InventoryItemRecord, PlanetaryColonyRecord, TrainedSkillRecord, WorldRepository,
};
use eve_sde::SdeRegistry;
use std::collections::HashMap;
use std::sync::Arc;

const ERR_INVALID_PLANET_ID: &str = "InvalidArgument";

fn make_ctx() -> ServerContext {
    let sde = SdeRegistry::with_canonical_seed();
    let db = Arc::new(WorldRepository::with_demo_seed());
    db.acquire_online_lock(1, 501, Some(90_000_001), true, 1_775_400_000)
        .unwrap();
    ServerContext::with_sde_and_repository(Arc::new(sde), db)
        .with_service_layer_bundle(crate::service_layer_bundle())
}

#[test]
fn test_pi_commodity_tier_base_cost_and_parse_extractor_heads() {
    let ctx = make_ctx();
    assert_eq!(pi_commodity_tier_base_cost(&ctx.sde, 2268), 5.0);
    assert_eq!(pi_commodity_tier_base_cost(&ctx.sde, 3645), 400.0);
    assert_eq!(pi_commodity_tier_base_cost(&ctx.sde, 2329), 7_200.0);
    assert_eq!(pi_commodity_tier_base_cost(&ctx.sde, 2344), 60_000.0);
    assert_eq!(pi_commodity_tier_base_cost(&ctx.sde, 2867), 1_200_000.0);
    assert_eq!(pi_commodity_tier_base_cost(&ctx.sde, 999_999), 400.0);

    let rep = PyRep::List(vec![
        PyRep::Tuple(vec![PyRep::Integer(10), PyRep::Real(0.1), PyRep::Real(0.2)]),
        PyRep::Tuple(vec![PyRep::Real(0.3), PyRep::Real(0.4)]),
        PyRep::Integer(25),
    ]);
    let parsed = parse_extractor_heads_rep(Some(&rep)).unwrap();
    assert_eq!(parsed, vec![(10, 0.1, 0.2), (1, 0.3, 0.4), (25, 0.0, 0.0)]);
    assert!(parse_extractor_heads_rep(None).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_pi_orbitals_flush_launch_import_and_program_rpcs() {
    let ctx = make_ctx();
    let char_id = 90_000_001;
    let planet_id = 40_009_082;
    let sys_id = 30_000_142;

    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(char_id).or_default().insert(
            2505,
            TrainedSkillRecord {
                type_id: 2505,
                level: 5,
                skill_points: 256_000.0,
            },
        );
        snap.planetary_colonies.insert(
            (char_id, planet_id),
            PlanetaryColonyRecord {
                planet_id,
                owner_id: char_id,
                solar_system_id: sys_id,
                command_center_level: 1,
                pins_count: 2,
                extracted_commodities: HashMap::from([(3645, 200)]),
                last_extracted_unix: 0,
            },
        );
        let net = PiColonyNetworkState {
            cpu_max: 7_057.0,
            pg_max: 9_000.0,
            pins: vec![
                PiPinState {
                    pin_id: 301,
                    type_id: 2254, // Command Center
                    contents: HashMap::from([(3645, 200)]),
                    ..Default::default()
                },
                PiPinState {
                    pin_id: 302,
                    type_id: 2848, // ECU
                    extractor_resource_type_id: Some(2268),
                    extractor_head_count: 3,
                    extractor_cycle_seconds: 300,
                    extractor_head_radius: 0.02,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        save_pi_network(snap, char_id, planet_id, &net);
    });

    let mut session = SessionState::default();
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.solar_system_id = Some(sys_id);

    // Flush
    let flush = handle_pi_orbitals(
        &ctx,
        &mut session,
        "planetMgr",
        "Flush",
        &[PyRep::Integer(planet_id)],
        &HashMap::new(),
        None,
    )
    .unwrap()
    .expect("Flush should succeed");
    assert_eq!(flush.dict_get("planetID").and_then(|v| v.as_i64()), Some(planet_id));
    assert!(flush.dict_get("producedQuantity").and_then(|v| v.as_i64()).unwrap_or(0) > 0);

    // UpgradeCommandCenter
    let upg = handle_pi_orbitals(
        &ctx,
        &mut session,
        "planetMgr",
        "UpgradeCommandCenter",
        &[PyRep::Integer(planet_id), PyRep::Integer(3)],
        &HashMap::new(),
        None,
    )
    .unwrap()
    .expect("UpgradeCommandCenter should succeed");
    assert_eq!(upg.dict_get("commandCenterLevel").and_then(|v| v.as_i64()), Some(3));

    // UserLaunchCommodities (V24 signature: commandPinID + commodities dict) -> creates canister & returns lastLaunchTime
    let last_launch_time = handle_pi_orbitals(
        &ctx,
        &mut session,
        "planetMgr",
        "UserLaunchCommodities",
        &[
            PyRep::Integer(planet_id),
            PyRep::Integer(301),
            PyRep::Dict(vec![(PyRep::Integer(3645), PyRep::Integer(50))]),
        ],
        &HashMap::new(),
        None,
    )
    .unwrap()
    .expect("UserLaunchCommodities V24 should succeed");
    assert!(
        last_launch_time.as_i64().unwrap_or(0) > 0,
        "V24 UserLaunchCommodities must return scalar Blue FileTime lastLaunchTime, got {last_launch_time:?}"
    );
    assert!(
        ctx.systems.get_handle(sys_id).is_none(),
        "PI orbital launch must keep Cold system Cold"
    );
    let cd_err = handle_pi_orbitals(
        &ctx,
        &mut session,
        "planetMgr",
        "UserLaunchCommodities",
        &[
            PyRep::Integer(planet_id),
            PyRep::Integer(301),
            PyRep::Dict(vec![(PyRep::Integer(3645), PyRep::Integer(10))]),
        ],
        &HashMap::new(),
        None,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(cd_err.code, "CannotLaunchCommandPinNotReady");
    assert_eq!(
        cd_err.to_client_error("planetMgr", "UserLaunchCommodities"),
        eve_proto::ClientError::user(eve_proto::UserErrorKey::CannotLaunchCommandPinNotReady)
    );

    // GetMyLaunchesDetails & DeleteLaunch
    let details = handle_pi_orbitals(
        &ctx,
        &mut session,
        "planetMgr",
        "GetMyLaunchesDetails",
        &[PyRep::Integer(planet_id)],
        &HashMap::new(),
        None,
    )
    .unwrap()
    .unwrap();
    let PyRep::List(launch_rows) = details else {
        panic!("expected launches list");
    };
    assert_eq!(launch_rows.len(), 1);
    let launch_id = launch_rows[0]
        .dict_get("launchID")
        .and_then(|v| v.as_i64())
        .expect("launchID in GetMyLaunchesDetails");
    assert!(launch_id > 0);

    let del = handle_pi_orbitals(
        &ctx,
        &mut session,
        "planetMgr",
        "DeleteLaunch",
        &[PyRep::Integer(launch_id)],
        &HashMap::new(),
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(del, PyRep::Bool(true));

    // ImportToColony
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            777_001,
            InventoryItemRecord {
                item_id: 777_001,
                type_id: 3645,
                owner_id: char_id,
                location_id: planet_id,
                flag: InventoryFlag::Hangar,
                quantity: 40,
                ..Default::default()
            },
        );
    });
    let imp = handle_pi_orbitals(
        &ctx,
        &mut session,
        "planetMgr",
        "UserLaunchCommodities",
        &[
            PyRep::Integer(planet_id),
            PyRep::Integer(3645),
            PyRep::Integer(25),
            PyRep::String("ImportToColony".into()),
        ],
        &HashMap::new(),
        None,
    )
    .unwrap()
    .expect("ImportToColony should succeed");
    assert_eq!(imp.dict_get("routedQuantity").and_then(|v| v.as_i64()), Some(25));

    // GetProgramResultInfo, GetLocalDistributionReport, StartTicking, RevertChanges, CancelInstallProgram
    let prog = handle_pi_orbitals(
        &ctx,
        &mut session,
        "planetMgr",
        "GetProgramResultInfo",
        &[
            PyRep::Integer(planet_id),
            PyRep::Integer(302),
            PyRep::Integer(2268),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(1),
                PyRep::Real(0.1),
                PyRep::Real(0.2),
            ])]),
            PyRep::Real(0.02),
        ],
        &HashMap::new(),
        None,
    )
    .unwrap()
    .unwrap();
    assert!(matches!(prog, PyRep::Tuple(v) if v.len() == 3));

    let dist = handle_pi_orbitals(
        &ctx,
        &mut session,
        "planetMgr",
        "GetLocalDistributionReport",
        &[PyRep::Integer(planet_id), PyRep::Integer(302)],
        &HashMap::new(),
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(dist.dict_get("planetID").and_then(|v| v.as_i64()), Some(planet_id));

    for m in ["StartTicking", "RevertChanges", "CancelInstallProgram"] {
        let r = handle_pi_orbitals(
            &ctx,
            &mut session,
            "planetMgr",
            m,
            &[PyRep::Integer(planet_id)],
            &HashMap::new(),
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(r, PyRep::Bool(true));
    }

    assert_eq!(
        handle_pi_orbitals(
            &ctx,
            &mut session,
            "planetMgr",
            "celestialIndex",
            &[PyRep::Integer(planet_id)],
            &HashMap::new(),
            None
        )
        .unwrap()
        .unwrap(),
        PyRep::Integer(4)
    );
    assert_eq!(
        handle_pi_orbitals(
            &ctx,
            &mut session,
            "planetMgr",
            "planetID",
            &[PyRep::Integer(planet_id)],
            &HashMap::new(),
            None
        )
        .unwrap()
        .unwrap(),
        PyRep::Integer(planet_id)
    );
    let forged_err = handle_pi_orbitals(
        &ctx,
        &mut session,
        "planetMgr",
        "planetID",
        &[PyRep::Integer(99_999_999)],
        &HashMap::new(),
        None,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(forged_err.code, ERR_INVALID_PLANET_ID);
    assert_eq!(
        handle_pi_orbitals(&ctx, &mut session, "planetMgr", "append", &[], &HashMap::new(), None)
            .unwrap()
            .unwrap(),
        PyRep::None
    );
    assert!(handle_pi_orbitals(
        &ctx,
        &mut session,
        "planetMgr",
        "remoteHandler",
        &[],
        &HashMap::new(),
        None,
    )
    .is_none());
}

#[test]
fn test_pi_orbitals_rejects_non_pi_types_and_overflow_quantities() {
    let ctx = make_ctx();
    let char_id = 90_000_001_i64;
    let planet_id = 40_009_082_i64;
    let sys_id = 30_000_142_u32;

    ctx.db.with_mut_snapshot(|snap| {
        snap.planetary_colonies.insert(
            (char_id, planet_id),
            PlanetaryColonyRecord {
                planet_id,
                owner_id: char_id,
                solar_system_id: sys_id,
                command_center_level: 2,
                pins_count: 1,
                extracted_commodities: HashMap::new(),
                last_extracted_unix: 0,
            },
        );
        let net = PiColonyNetworkState {
            cpu_max: 7_057.0,
            pg_max: 9_000.0,
            pins: vec![PiPinState {
                pin_id: 401,
                type_id: 2543, // Gas Launchpad
                contents: HashMap::from([(3645, 100)]),
                ..Default::default()
            }],
            ..Default::default()
        };
        save_pi_network(snap, char_id, planet_id, &net);
    });

    let mut session = SessionState::default();
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.solar_system_id = Some(sys_id);

    for bad_type in [683_i64, 587, 380, 2543, 999_999] {
        for dest in ["Import", "ImportToColony", "CustomsOffice", "Storage"] {
            let err = handle_pi_orbitals(
                &ctx,
                &mut session,
                "planetMgr",
                "UserLaunchCommodities",
                &[
                    PyRep::Integer(planet_id),
                    PyRep::Integer(bad_type),
                    PyRep::Integer(1),
                    PyRep::String(dest.into()),
                ],
                &HashMap::new(),
                None,
            )
            .unwrap()
            .unwrap_err();
            assert_eq!(err.code, "InvalidArgument", "type {bad_type} dest {dest}");
        }
    }

    let err_overflow = handle_pi_orbitals(
        &ctx,
        &mut session,
        "planetMgr",
        "UserLaunchCommodities",
        &[
            PyRep::Integer(planet_id),
            PyRep::Integer(3645),
            PyRep::Integer(i64::from(i32::MAX) + 1),
            PyRep::String("CustomsOffice".into()),
        ],
        &HashMap::new(),
        None,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err_overflow.code, "InvalidArgument");

    ctx.db.with_snapshot(|snap| {
        let net = load_pi_network(snap, char_id, planet_id, 2);
        assert_eq!(net.pins[0].contents.get(&3645).copied(), Some(100));
    });
}

fn make_sde_with_extra_types(extra: Vec<eve_sde::InvType>) -> Arc<SdeRegistry> {
    let mut sde = SdeRegistry::with_canonical_seed();
    for t in extra {
        sde.types.insert(t.type_id, t);
    }
    Arc::new(sde)
}

fn make_test_inv_type(
    sde: &SdeRegistry,
    type_id: u32,
    group_id: u32,
    category_id: u32,
    name: &str,
    volume: f64,
) -> eve_sde::InvType {
    let mut t = sde
        .types
        .get(&587)
        .expect("canonical Rifter type")
        .clone();
    t.type_id = type_id;
    t.group_id = group_id;
    t.category_id = category_id;
    t.name = name.to_string();
    t.volume = volume;
    t.capacity = 1000.0;
    t.default_attributes.clear();
    t
}

fn make_poco_ctx_and_session(
    char_id: i64,
    ship_id: i64,
    sde: Arc<SdeRegistry>,
) -> (ServerContext, SessionState) {
    let ctx = ServerContext::with_sde_and_repository(sde, Arc::new(WorldRepository::with_demo_seed()))
        .with_service_layer_bundle(crate::service_layer_bundle());
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = 98_000_001;
            ch.station_id = Some(60_003_760);
            ch.solar_system_id = 30_000_142;
            ch.balance = IskCents::from_isk(100_000_000);
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: 60_003_760,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });
    let mut sess = SessionState::new(97_300);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(98_000_001);
    sess.station_id = Some(60_003_760);
    sess.solar_system_id = Some(30_000_142);
    sess.ship_id = Some(ship_id);
    (ctx, sess)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_export_with_planet_covers_validations_capacity_tax_and_roundtrip() {
    let char_id = 90_000_001i64;
    let ship_id = 97_300_300i64;
    let co_id = 40_000_100i64;
    let planet_id = 40_000_005i64;
    let spaceport_pin_id = 5_555_001i64;
    let base_sde = SdeRegistry::with_canonical_seed();
    let co_type = make_test_inv_type(&base_sde, 2233, 1025, 40, "Customs Office", 100.0);
    let lp_type = make_test_inv_type(&base_sde, 2256, 1030, 41, "Barren Launchpad", 100.0);
    let comm_a = make_test_inv_type(&base_sde, 950_201, 1035, 42, "Bacteria", 1.0);
    let comm_b = make_test_inv_type(&base_sde, 950_202, 1035, 42, "Biofuels", 2.0);
    let big_comm = make_test_inv_type(&base_sde, 950_203, 1035, 42, "Heavy Commodity", 6_000.0);
    let sde = make_sde_with_extra_types(vec![co_type, lp_type, comm_a, comm_b, big_comm]);
    let (ctx, mut sess) = make_poco_ctx_and_session(char_id, ship_id, sde);
    sess.station_id = None;
    let kw = HashMap::new();

    assert_eq!(
        parse_pi_xfer_entries(Some(&PyRep::Integer(1)), "import")
            .unwrap_err()
            .code,
        "InvalidTransferArguments"
    );
    assert_eq!(
        parse_pi_xfer_entries(
            Some(&PyRep::Dict(vec![(PyRep::Integer(0), PyRep::Integer(1))])),
            "import"
        )
        .unwrap_err()
        .code,
        "InvalidCommodity"
    );
    assert_eq!(
        parse_pi_xfer_entries(
            Some(&PyRep::Dict(vec![(PyRep::Integer(10), PyRep::Integer(0))])),
            "import"
        )
        .unwrap_err()
        .code,
        "InvalidCommodityQuantity"
    );

    let bound_co = crate::router::BoundObjectEntry {
        bound_id: 1,
        session_id: sess.session_id,
        user_id: 1,
        character_id: char_id,
        service: "invbroker".into(),
        object_id: co_id,
        oid_str: co_id.to_string(),
        ref_id: 1,
        is_simulated_stub: false,
    };

    // Empty import & export -> InvalidTransferArguments; missing pin -> PinNotFound
    assert_eq!(
        handle_import_export_with_planet(&ctx, &sess, None, &[], &kw)
            .unwrap_err()
            .code,
        "PinNotFound"
    );
    let empty_err = handle_import_export_with_planet(
        &ctx,
        &sess,
        Some(&bound_co),
        &[
            PyRep::Integer(spaceport_pin_id),
            PyRep::Dict(vec![]),
            PyRep::Dict(vec![]),
            PyRep::Real(0.0),
        ],
        &kw,
    )
    .unwrap_err();
    assert_eq!(empty_err.code, "InvalidTransferArguments");

    let imp_item_id = 97_300_301i64;
    let exp_existing_co_id = 97_300_302i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(corp) = snap.corporations.get_mut(&98_000_001) {
            corp.ceo_id = 90_000_099;
            corp.member_roles.remove(&char_id);
        }
        snap.items.insert(
            co_id,
            InventoryItemRecord {
                item_id: co_id,
                type_id: 2233,
                owner_id: 98_000_002,
                location_id: 30_000_142,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.structures.insert(
            co_id,
            eve_db::UpwellStructureRecord {
                structure_id: co_id,
                type_id: 2233,
                owner_corp_id: 98_000_002,
                solar_system_id: 30_000_142,
                name: format!("Orbital:{planet_id}"),
                position: [0.0; 3],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: false,
                fuel_blocks: 0,
                shield_hp: 100.0,
                armor_hp: 100.0,
                hull_hp: 100.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        snap.corp_customs_offices.insert(
            98_000_002,
            vec![eve_db::CustomsOfficeRecord {
                office_id: co_id,
                system_id: 30_000_142,
                reinforce_exit_start: 0,
                reinforce_exit_end: 1,
                allow_alliance_access: true,
                allow_access_with_standings: true,
                standing_level: None,
                corporation_tax_rate: Some(0.10),
                alliance_tax_rate: None,
                excellent_standing_tax_rate: None,
                good_standing_tax_rate: None,
                neutral_standing_tax_rate: Some(0.10),
                bad_standing_tax_rate: None,
                terrible_standing_tax_rate: None,
            }],
        );
        snap.planetary_colonies.insert(
            (char_id, planet_id),
            PlanetaryColonyRecord {
                planet_id,
                owner_id: char_id,
                solar_system_id: 30_000_142,
                command_center_level: 1,
                pins_count: 1,
                extracted_commodities: HashMap::new(),
                last_extracted_unix: 0,
            },
        );
        snap.planetary_colony_layouts.insert(
            (char_id, planet_id),
            eve_db::PlanetaryColonyLayoutRecord {
                pins: vec![eve_db::PlanetaryPinRecord {
                    pin_id: spaceport_pin_id,
                    type_id: 2256,
                    latitude: 0.0,
                    longitude: 0.0,
                    schematic_id: None,
                    install_time_unix: None,
                    expiry_time_unix: None,
                    last_cycle_start_unix: None,
                    contents: vec![eve_db::PlanetaryPinContentRecord {
                        type_id: 950_202,
                        amount: 10,
                    }],
                }],
                links: vec![],
                routes: vec![],
            },
        );
        snap.items.insert(
            imp_item_id,
            InventoryItemRecord {
                item_id: imp_item_id,
                type_id: 950_201,
                owner_id: char_id,
                location_id: co_id,
                flag: InventoryFlag::Hangar,
                quantity: 5,
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            exp_existing_co_id,
            InventoryItemRecord {
                item_id: exp_existing_co_id,
                type_id: 950_202,
                owner_id: char_id,
                location_id: co_id,
                flag: InventoryFlag::Hangar,
                quantity: 4,
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            97_300_303,
            InventoryItemRecord {
                item_id: 97_300_303,
                type_id: 950_203,
                owner_id: char_id,
                location_id: co_id,
                flag: InventoryFlag::Hangar,
                quantity: 2,
                singleton: false,
                ..Default::default()
            },
        );
    });

    // Launchpad capacity exceeded (2 * 6000m3 = 12,000 > 10,000)
    let lp_cap = handle_import_export_with_planet(
        &ctx,
        &sess,
        Some(&bound_co),
        &[
            PyRep::Integer(spaceport_pin_id),
            PyRep::Dict(vec![(PyRep::Integer(97_300_303), PyRep::Integer(2))]),
            PyRep::Dict(vec![]),
            PyRep::Real(0.0),
        ],
        &kw,
    )
    .unwrap_err();
    assert_eq!(lp_cap.code, "LaunchpadCapacityExceeded");

    // Roundtrip via live RPC registry (`pi_orbitals::RPCS` -> `handle_import_export_with_planet`):
    // import 3 of comm_a (by type_id) & export 4 of comm_b (merges into exp_existing_co_id)
    let bal_before = ctx.db.with_snapshot(|s| s.characters[&char_id].balance.0);
    let res = ctx
        .dispatch_rpc(
            &mut sess,
            "invbroker",
            None,
            "ImportExportWithPlanet",
            &[
                PyRep::Integer(co_id),
                PyRep::Integer(spaceport_pin_id),
                PyRep::Dict(vec![(PyRep::Integer(950_201), PyRep::Integer(3))]),
                PyRep::Dict(vec![(PyRep::Integer(950_202), PyRep::Integer(4))]),
            ],
            &kw,
            None,
        )
        .await
        .expect("ImportExportWithPlanet via dispatch_rpc");
    assert_eq!(res, PyRep::None);

    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&imp_item_id].quantity, 2);
        assert_eq!(snap.items[&exp_existing_co_id].quantity, 8);
        let pin = &snap.planetary_colony_layouts[&(char_id, planet_id)].pins[0];
        let a_amt = pin.contents.iter().find(|c| c.type_id == 950_201).unwrap().amount;
        let b_amt = pin.contents.iter().find(|c| c.type_id == 950_202).unwrap().amount;
        assert_eq!(a_amt, 3);
        assert_eq!(b_amt, 6);
        assert!(snap.characters[&char_id].balance.0 < bal_before);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_export_with_planet_by_item_id_and_multistack_by_type_id_exact_consumption() {
    let char_id = 90_000_001i64;
    let ship_id = 97_300_500i64;
    let co_id = 40_000_500i64;
    let planet_id = 40_000_505i64;
    let spaceport_pin_id = 5_555_501i64;
    let base_sde = SdeRegistry::with_canonical_seed();
    let co_type = make_test_inv_type(&base_sde, 2233, 1025, 40, "Customs Office", 100.0);
    let lp_type = make_test_inv_type(&base_sde, 2256, 1030, 41, "Barren Launchpad", 100.0);
    let comm_a = make_test_inv_type(&base_sde, 950_501, 1035, 42, "Bacteria", 1.0);
    let sde = make_sde_with_extra_types(vec![co_type, lp_type, comm_a]);
    let (ctx, mut sess) = make_poco_ctx_and_session(char_id, ship_id, sde);
    sess.station_id = None;
    let kw = HashMap::new();

    let item_by_id = 97_300_510i64;
    let stack1 = 97_300_511i64;
    let stack2 = 97_300_512i64;
    let stack3 = 97_300_513i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            co_id,
            InventoryItemRecord {
                item_id: co_id,
                type_id: 2233,
                owner_id: 98_000_002,
                location_id: 30_000_142,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.structures.insert(
            co_id,
            eve_db::UpwellStructureRecord {
                structure_id: co_id,
                type_id: 2233,
                owner_corp_id: 98_000_002,
                solar_system_id: 30_000_142,
                name: format!("Orbital:{planet_id}"),
                position: [0.0; 3],
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
        snap.corp_customs_offices.insert(
            98_000_002,
            vec![eve_db::CustomsOfficeRecord {
                office_id: co_id,
                system_id: 30_000_142,
                reinforce_exit_start: 0,
                reinforce_exit_end: 1,
                allow_alliance_access: true,
                allow_access_with_standings: true,
                standing_level: None,
                corporation_tax_rate: Some(0.05),
                alliance_tax_rate: None,
                excellent_standing_tax_rate: None,
                good_standing_tax_rate: None,
                neutral_standing_tax_rate: Some(0.05),
                bad_standing_tax_rate: None,
                terrible_standing_tax_rate: None,
            }],
        );
        snap.planetary_colonies.insert(
            (char_id, planet_id),
            PlanetaryColonyRecord {
                planet_id,
                owner_id: char_id,
                solar_system_id: 30_000_142,
                command_center_level: 1,
                pins_count: 1,
                extracted_commodities: HashMap::new(),
                last_extracted_unix: 0,
            },
        );
        snap.planetary_colony_layouts.insert(
            (char_id, planet_id),
            eve_db::PlanetaryColonyLayoutRecord {
                pins: vec![eve_db::PlanetaryPinRecord {
                    pin_id: spaceport_pin_id,
                    type_id: 2256,
                    latitude: 0.0,
                    longitude: 0.0,
                    schematic_id: None,
                    install_time_unix: None,
                    expiry_time_unix: None,
                    last_cycle_start_unix: None,
                    contents: vec![eve_db::PlanetaryPinContentRecord {
                        type_id: 950_501,
                        amount: 10,
                    }],
                }],
                links: vec![],
                routes: vec![],
            },
        );
        for (iid, qty) in [(item_by_id, 5), (stack1, 10), (stack2, 20), (stack3, 15)] {
            snap.items.insert(
                iid,
                InventoryItemRecord {
                    item_id: iid,
                    type_id: 950_501,
                    owner_id: char_id,
                    location_id: co_id,
                    flag: InventoryFlag::Hangar,
                    quantity: qty,
                    singleton: false,
                    ..Default::default()
                },
            );
        }
    });

    let bound_co = crate::router::BoundObjectEntry {
        bound_id: 1,
        session_id: sess.session_id,
        user_id: 1,
        character_id: char_id,
        service: "invbroker".into(),
        object_id: co_id,
        oid_str: co_id.to_string(),
        ref_id: 1,
        is_simulated_stub: false,
    };

    // 1. Import ByItemId into pin already holding 10 units -> 10 + 3 = 13
    handle_import_export_with_planet(
        &ctx,
        &sess,
        Some(&bound_co),
        &[
            PyRep::Integer(spaceport_pin_id),
            PyRep::Dict(vec![(PyRep::Integer(item_by_id), PyRep::Integer(3))]),
            PyRep::Dict(vec![]),
        ],
        &kw,
    )
    .unwrap();
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&item_by_id].quantity, 2);
        let pin = &snap.planetary_colony_layouts[&(char_id, planet_id)].pins[0];
        let amt = pin.contents.iter().find(|c| c.type_id == 950_501).unwrap().amount;
        assert_eq!(amt, 13);
    });

    // 2. Import ByTypeId qty=18 across sorted stacks [item_by_id=2, stack1=10, stack2=20, stack3=15]
    handle_import_export_with_planet(
        &ctx,
        &sess,
        Some(&bound_co),
        &[
            PyRep::Integer(spaceport_pin_id),
            PyRep::Dict(vec![(PyRep::Integer(950_501), PyRep::Integer(18))]),
            PyRep::Dict(vec![]),
        ],
        &kw,
    )
    .unwrap();
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&item_by_id));
        assert!(!snap.items.contains_key(&stack1));
        assert_eq!(snap.items[&stack2].quantity, 14);
        assert_eq!(snap.items[&stack3].quantity, 15);
        let pin = &snap.planetary_colony_layouts[&(char_id, planet_id)].pins[0];
        let amt = pin.contents.iter().find(|c| c.type_id == 950_501).unwrap().amount;
        assert_eq!(amt, 31);
    });
}

#[tokio::test]
async fn import_export_planet_multi_stack_tax_skill_corp_payout_and_capacity_errors() {
    let char_id = 90_000_001i64;
    let ship_id = 9_620_011i64;
    let (ctx, mut sess) =
        make_poco_ctx_and_session(char_id, ship_id, Arc::new(SdeRegistry::with_canonical_seed()));
    let kw = HashMap::new();
    let planet_id = 40_000_005i64;
    let poco_id = 97_620_301i64;
    let spaceport_pin_id = 500_201i64;
    let bad_pin_id = 500_202i64;
    let stack1_id = 97_620_302i64;
    let stack2_id = 97_620_303i64;
    let poco_owner_corp_id = 98_620_009i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.balance = IskCents(10_000_000_00);
            ch.corporation_id = 98_620_099;
        }
        snap.skills.entry(char_id).or_default().insert(
            33467,
            TrainedSkillRecord {
                type_id: 33467,
                level: 5,
                skill_points: 256_000.0,
            },
        );
        let mut corp = eve_db::CorporationRecord::default();
        corp.corporation_id = poco_owner_corp_id;
        corp.name = "PocoTaxCorp".into();
        corp.ticker = "PTC".into();
        corp.ensure_wallet_divisions();
        snap.corporations.insert(poco_owner_corp_id, corp);
        snap.structures.insert(
            poco_id,
            eve_db::UpwellStructureRecord {
                structure_id: poco_id,
                type_id: 2233,
                owner_corp_id: poco_owner_corp_id,
                solar_system_id: 30_000_142,
                name: format!("Orbital:{planet_id}"),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
        save_orbital_settings(
            snap,
            poco_id,
            &OrbitalCustomsSettings {
                planet_id,
                orbital_type_id: 2233,
                owner_corp_id: poco_owner_corp_id,
                corporation_tax_rate: 0.10,
                alliance_tax_rate: 0.10,
                standing_high_tax_rate: 0.10,
                standing_good_tax_rate: 0.10,
                standing_neutral_tax_rate: 0.10,
                allow_alliance: true,
                allow_standings: true,
                minimum_standing: -10.0,
                ..Default::default()
            },
        );
        snap.planetary_colonies.insert(
            (char_id, planet_id),
            PlanetaryColonyRecord {
                planet_id,
                owner_id: char_id,
                solar_system_id: 30_000_142,
                command_center_level: 2,
                pins_count: 2,
                extracted_commodities: HashMap::new(),
                last_extracted_unix: 1_775_400_000,
            },
        );
        let net = PiColonyNetworkState {
            pins: vec![
                PiPinState {
                    pin_id: spaceport_pin_id,
                    type_id: 2256,
                    latitude: 0.1,
                    longitude: 0.2,
                    contents: HashMap::from([(2268u32, 5)]),
                    ..Default::default()
                },
                PiPinState {
                    pin_id: bad_pin_id,
                    type_id: 2254,
                    latitude: 0.3,
                    longitude: 0.4,
                    contents: HashMap::new(),
                    ..Default::default()
                },
            ],
            cpu_max: 5_000.0,
            pg_max: 9_000.0,
            ..Default::default()
        };
        save_pi_network(snap, char_id, planet_id, &net);

        snap.items.insert(
            stack1_id,
            InventoryItemRecord {
                item_id: stack1_id,
                type_id: 2268,
                owner_id: char_id,
                location_id: poco_id,
                flag: InventoryFlag::Hangar,
                quantity: 4,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            stack2_id,
            InventoryItemRecord {
                item_id: stack2_id,
                type_id: 2268,
                owner_id: char_id,
                location_id: poco_id,
                flag: InventoryFlag::Hangar,
                quantity: 6,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    let poco_bound = crate::router::BoundObjectEntry {
        bound_id: 88,
        session_id: sess.session_id,
        user_id: 1,
        character_id: char_id,
        service: "invbroker".into(),
        object_id: poco_id,
        oid_str: format!("N=1:{poco_id}"),
        ref_id: 88,
        is_simulated_stub: false,
    };

    assert_eq!(
        handle_import_export_with_planet(
            &ctx,
            &sess,
            Some(&poco_bound),
            &[
                PyRep::Integer(bad_pin_id),
                PyRep::Dict(vec![]),
                PyRep::Dict(vec![(PyRep::Integer(2268), PyRep::Integer(1))]),
            ],
            &kw,
        )
        .unwrap_err()
        .code,
        "InvalidPinTypeForLaunch"
    );

    assert_eq!(
        handle_import_export_with_planet(
            &ctx,
            &sess,
            Some(&poco_bound),
            &[
                PyRep::Integer(spaceport_pin_id),
                PyRep::Dict(vec![]),
                PyRep::Dict(vec![(PyRep::Integer(2268), PyRep::Integer(99))]),
            ],
            &kw,
        )
        .unwrap_err()
        .code,
        "InsufficientCommoditiesForRouting"
    );

    assert_eq!(
        handle_import_export_with_planet(
            &ctx,
            &sess,
            Some(&poco_bound),
            &[
                PyRep::Integer(spaceport_pin_id),
                PyRep::Dict(vec![(PyRep::Integer(2268), PyRep::Integer(99))]),
                PyRep::Dict(vec![]),
            ],
            &kw,
        )
        .unwrap_err()
        .code,
        "InsufficientCommodityQuantity"
    );

    let corp_bal_before = ctx
        .db
        .with_snapshot(|s| s.corporations[&poco_owner_corp_id].division_balance(1).0);
    dispatch_rpc(
        &ctx,
        &mut sess,
        Some(&poco_bound),
        "invbroker",
        "ImportExportWithPlanet",
        &[
            PyRep::Integer(spaceport_pin_id),
            PyRep::Dict(vec![(PyRep::Integer(2268), PyRep::Integer(6))]),
            PyRep::Dict(vec![(PyRep::Integer(2268), PyRep::Integer(2))]),
        ],
        &kw,
    )
    .await
    .unwrap()
    .expect("multi-stack ByTypeId ImportExportWithPlanet");

    assert!(ctx.db.get_item(stack1_id).is_none());
    assert_eq!(ctx.db.get_item(stack2_id).unwrap().quantity, 6);
    let corp_bal_after = ctx
        .db
        .with_snapshot(|s| s.corporations[&poco_owner_corp_id].division_balance(1).0);
    assert!(
        corp_bal_after > corp_bal_before,
        "POCO owner corp division 1 should receive tax share"
    );

    sess.solar_system_id = Some(30_002_187);
    assert_eq!(
        handle_import_export_with_planet(
            &ctx,
            &sess,
            Some(&poco_bound),
            &[
                PyRep::Integer(spaceport_pin_id),
                PyRep::Dict(vec![]),
                PyRep::Dict(vec![(PyRep::Integer(2268), PyRep::Integer(1))]),
            ],
            &kw,
        )
        .unwrap_err()
        .code,
        "ColonyNotInCurrentSystem"
    );
}
