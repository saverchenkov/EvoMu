//! Extra unit and mutation-killing tests for `services::industry_pi::pi_orbitals`.

#![forbid(unsafe_code)]

use eve_server::router::{BoundObjectEntry, ServerContext};
use eve_server_economy::services::industry_pi::pi_orbitals::*;
use eve_db::{
    CorporationRecord, InventoryFlag, InventoryItemRecord, IskCents, PlanetaryColonyRecord,
    TrainedSkillRecord, VirtualServerClock, WorldRepository,
};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::{InvType, SdeRegistry};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn make_ctx_with_sde<F: FnOnce(&mut SdeRegistry)>(mutate_sde: F) -> ServerContext {
    let mut sde = (*shared_sde()).clone();
    mutate_sde(&mut sde);
    let db = Arc::new(WorldRepository::with_demo_seed());
    let _ = db.acquire_online_lock(1, 501, Some(90_000_001), true, 1_775_400_000);
    let ctx = ServerContext::with_sde_and_repository(Arc::new(sde), db).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_400_000)));
    ctx
}

fn make_ctx() -> ServerContext {
    make_ctx_with_sde(|_| {})
}

fn char_session(char_id: i64, sys_id: u32) -> SessionState {
    let mut s = SessionState::default();
    s.user_id = Some(1);
    s.character_id = Some(char_id);
    s.solar_system_id = Some(sys_id);
    s
}

fn make_bound(char_id: i64, planet_id: i64) -> BoundObjectEntry {
    BoundObjectEntry::new(
        1,
        1,
        1,
        char_id,
        "planetMgr".into(),
        planet_id,
        "N=1:1".into(),
        1,
    )
}

fn call_pi(
    ctx: &ServerContext,
    sess: &mut SessionState,
    method: &str,
    args: &[PyRep],
    bound: Option<&BoundObjectEntry>,
) -> Result<PyRep, BridgeRpcError> {
    handle_pi_orbitals(ctx, sess, "planetMgr", method, args, &HashMap::new(), bound).unwrap()
}

#[test]
fn pi_commodity_tier_base_cost_covers_all_groups_attributes_and_fallbacks() {
    let ctx = make_ctx_with_sde(|sde| {
        let seed = sde.types.get(&2268).expect("seed type").clone();
        for (tid, gid) in [(990_001, 1032), (990_002, 1033), (990_003, 1035), (990_004, 426)] {
            sde.types.insert(tid, InvType { type_id: tid, group_id: gid, ..seed.clone() });
        }
        for (tid, aid, val, bp) in [
            (990_010, 1641, 1_500.0, 999.0),
            (990_011, 1640, 2_500.0, 999.0),
            (990_012, 1641, 0.0, 3_250.0),
            (990_013, 1641, 0.0, 0.0),
        ] {
            let mut t = InvType { type_id: tid, group_id: 9999, base_price: bp, ..seed.clone() };
            t.default_attributes.clear();
            t.default_attributes.insert(aid, val);
            sde.types.insert(tid, t);
        }
    });

    for tid in [990_001, 990_002, 990_003, 990_004] {
        assert_eq!(pi_commodity_tier_base_cost(&ctx.sde, tid), 5.0);
    }
    assert_eq!(pi_commodity_tier_base_cost(&ctx.sde, 3645), 400.0);
    assert_eq!(pi_commodity_tier_base_cost(&ctx.sde, 2329), 7_200.0);
    assert_eq!(pi_commodity_tier_base_cost(&ctx.sde, 2344), 60_000.0);
    assert_eq!(pi_commodity_tier_base_cost(&ctx.sde, 2867), 1_200_000.0);
    assert_eq!(pi_commodity_tier_base_cost(&ctx.sde, 990_010), 1_500.0);
    assert_eq!(pi_commodity_tier_base_cost(&ctx.sde, 990_011), 2_500.0);
    assert_eq!(pi_commodity_tier_base_cost(&ctx.sde, 990_012), 3_250.0);
    assert_eq!(pi_commodity_tier_base_cost(&ctx.sde, 990_013), 400.0);
    assert_eq!(pi_commodity_tier_base_cost(&ctx.sde, 888_888_888), 400.0);
}

#[test]
fn flush_validation_errors_cooldown_poco_tax_and_bound_moniker_routing() {
    let ctx = make_ctx();
    let char_id = 90_000_001_i64;
    let planet_id = 40_009_082_i64;
    let sys_id = 30_000_142_u32;
    let poco_corp_id = 98_500_001_i64;
    let kw = HashMap::new();

    let mut unauth = SessionState::default();
    for m in [
        "Flush", "UpgradeCommandCenter", "UserTransferCommodities", "UserLaunchCommodities",
        "GetMyLaunchesDetails", "DeleteLaunch", "CancelInstallProgram", "RevertChanges",
        "StartTicking", "GetProgramResultInfo", "GetLocalDistributionReport", "append",
        "colonies", "id", "planetID",
    ] {
        assert!(call_pi(&ctx, &mut unauth, m, &[], None).is_err());
    }
    assert!(handle_pi_orbitals(&ctx, &mut unauth, "planetMgr", "remoteHandler", &[], &kw, None).is_none());
    assert!(handle_pi_orbitals(&ctx, &mut unauth, "config", "Flush", &[], &kw, None).is_none());
    assert!(handle_pi_orbitals(&ctx, &mut unauth, "planetMgr", "", &[], &kw, None).is_none());

    let mut sess = char_session(char_id, sys_id);
    assert_eq!(
        call_pi(&ctx, &mut sess, "Flush", &[PyRep::Integer(planet_id), PyRep::Integer(2268), PyRep::Integer(1)], None).unwrap_err().code,
        "InvalidArgument"
    );
    assert_eq!(call_pi(&ctx, &mut sess, "Flush", &[], None).unwrap_err().code, "InvalidArgument");
    assert_eq!(
        call_pi(&ctx, &mut sess, "Flush", &[PyRep::Integer(planet_id), PyRep::Integer(34)], None).unwrap_err().code,
        "InvalidArgument"
    );
    assert_eq!(
        call_pi(&ctx, &mut sess, "Flush", &[PyRep::Integer(planet_id)], None).unwrap_err().code,
        "NotFound"
    );

    // Seed colony with NO pins so Flush takes the direct orbital export tax path (`ext_idx.is_none()`)
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.balance = IskCents::from_isk(1_000_000);
        }
        snap.planetary_colonies.insert(
            (char_id, planet_id),
            PlanetaryColonyRecord {
                planet_id, owner_id: char_id, solar_system_id: sys_id,
                command_center_level: 2, pins_count: 0,
                extracted_commodities: HashMap::new(), last_extracted_unix: 0,
            },
        );
        save_pi_network(snap, char_id, planet_id, &PiColonyNetworkState {
            cpu_max: 7057.0,
            pg_max: 9000.0,
            pins: vec![PiPinState { pin_id: 701, type_id: 2469, ..Default::default() }],
            ..Default::default()
        });
        let mut corp = { let mut __corp = CorporationRecord::default();
            __corp.corporation_id = poco_corp_id;
            __corp.name = "POCO Owners".into();
            __corp.ticker = "POCO".into();
            __corp.ceo_id = char_id;
            __corp.set_division_balance(1, IskCents::from_isk(1_000));
            __corp };
        corp.ensure_wallet_divisions();
        snap.corporations.insert(poco_corp_id, corp);
        save_orbital_settings(snap, planet_id, &OrbitalCustomsSettings {
            planet_id,
            orbital_type_id: 2233,
            owner_corp_id: poco_corp_id,
            corporation_tax_rate: 0.05,
            alliance_tax_rate: 0.05,
            standing_high_tax_rate: 0.05,
            standing_good_tax_rate: 0.05,
            standing_neutral_tax_rate: 0.08,
            standing_bad_tax_rate: 0.10,
            standing_horrible_tax_rate: 0.15,
            allow_alliance: true,
            allow_standings: true,
            minimum_standing: -10.0,
        });
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.balance = IskCents(0);
        }
    });

    sess.solar_system_id = Some(30_000_144);
    assert_eq!(
        call_pi(&ctx, &mut sess, "Flush", &[PyRep::Integer(planet_id)], None).unwrap_err().code,
        "CannotExportNotInSameSolarSystem"
    );
    sess.solar_system_id = Some(sys_id);
    assert_eq!(
        call_pi(&ctx, &mut sess, "Flush", &[PyRep::Integer(planet_id)], None).unwrap_err().code,
        "NotEnoughMoney"
    );

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.balance = IskCents::from_isk(100_000);
        }
        snap.skills.entry(char_id).or_default().insert(
            33467,
            TrainedSkillRecord { type_id: 33467, level: 3, skill_points: 40_000.0 },
        );
    });
    let bound = make_bound(char_id, planet_id);
    let flush_ok = call_pi(&ctx, &mut sess, "Flush", &[PyRep::Integer(2268)], Some(&bound)).expect("bound Flush");
    assert!(flush_ok.dict_get("pocoExportTaxISK").and_then(|v| v.as_f64()).unwrap_or(0.0) > 0.0);
    assert_eq!(flush_ok.dict_get("deliveredItemID").and_then(|v| v.as_i64()), Some(planet_id));
    assert!(ctx.db.with_snapshot(|s| s.corporations[&poco_corp_id].master_wallet_balance()) > IskCents::from_isk(1_000));
    assert_eq!(call_pi(&ctx, &mut sess, "Flush", &[], Some(&bound)).unwrap_err().code, "CannotInstallExtractorNotReady");
}

#[test]
fn upgrade_transfer_launch_import_and_delete_launch_edge_cases() {
    let ctx = make_ctx();
    let char_id = 90_000_001_i64;
    let other_char = 90_000_002_i64;
    let planet_id = 40_009_082_i64;
    let other_planet = 40_009_083_i64;
    let sys_id = 30_000_142_u32;
    let mut sess = char_session(char_id, sys_id);
    let bound = make_bound(char_id, planet_id);

    assert_eq!(call_pi(&ctx, &mut sess, "UpgradeCommandCenter", &[], None).unwrap_err().code, "InvalidArgument");
    assert_eq!(
        call_pi(&ctx, &mut sess, "UpgradeCommandCenter", &[PyRep::Integer(planet_id)], None).unwrap_err().code,
        "InvalidArgument"
    );
    for bad_lvl in [0, 6] {
        assert_eq!(
            call_pi(&ctx, &mut sess, "UpgradeCommandCenter", &[PyRep::Integer(bad_lvl)], Some(&bound)).unwrap_err().code,
            "InvalidArgument"
        );
    }
    assert_eq!(call_pi(&ctx, &mut sess, "UserTransferCommodities", &[], None).unwrap_err().code, "InvalidArgument");
    assert_eq!(call_pi(&ctx, &mut sess, "UserLaunchCommodities", &[], None).unwrap_err().code, "InvalidArgument");
    assert_eq!(
        call_pi(&ctx, &mut sess, "UserLaunchCommodities", &[PyRep::Integer(0), PyRep::Integer(10), PyRep::String("Hangar".into())], Some(&bound)).unwrap_err().code,
        "InvalidArgument"
    );

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.balance = IskCents::from_isk(10_000_000);
        }
        snap.planetary_colonies.insert(
            (char_id, planet_id),
            PlanetaryColonyRecord {
                planet_id, owner_id: char_id, solar_system_id: sys_id,
                command_center_level: 3, pins_count: 2,
                extracted_commodities: HashMap::new(), last_extracted_unix: 0,
            },
        );
        save_pi_network(snap, char_id, planet_id, &PiColonyNetworkState {
            cpu_max: 15_000.0, pg_max: 15_000.0,
            pins: vec![
                PiPinState {
                    pin_id: 401, type_id: 2254, contents: HashMap::from([(3645, 500)]), ..Default::default()
                },
                PiPinState {
                    pin_id: 402, type_id: 2848, extractor_resource_type_id: Some(2268),
                    extractor_head_count: 2, extractor_heads: vec![(1, 0.1, 0.2), (2, 0.12, 0.22)],
                    extractor_head_radius: 0.03, extractor_cycle_seconds: 600, program_install_unix: 100,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
    });

    assert_eq!(
        call_pi(&ctx, &mut sess, "UserLaunchCommodities", &[PyRep::Integer(999), PyRep::Integer(3645), PyRep::Integer(10)], Some(&bound)).unwrap_err().code,
        "PinDoesNotExist"
    );
    assert_eq!(
        call_pi(&ctx, &mut sess, "UserLaunchCommodities", &[PyRep::Integer(402), PyRep::Integer(3645), PyRep::Integer(10)], Some(&bound)).unwrap_err().code,
        "InvalidPinType"
    );
    assert_eq!(
        call_pi(&ctx, &mut sess, "UserLaunchCommodities", &[PyRep::Integer(401), PyRep::Integer(3645), PyRep::Integer(5_000)], Some(&bound)).unwrap_err().code,
        "CannotExportNotEnoughSpace"
    );
    assert_eq!(
        call_pi(&ctx, &mut sess, "UserLaunchCommodities", &[PyRep::Integer(3645), PyRep::Integer(100_000), PyRep::String("CustomsOffice".into())], Some(&bound)).unwrap_err().code,
        "CannotExportNotEnoughSpace"
    );
    assert_eq!(
        call_pi(&ctx, &mut sess, "UserLaunchCommodities", &[PyRep::Integer(3645), PyRep::Integer(600), PyRep::String("Hangar".into())], Some(&bound)).unwrap_err().code,
        "CannotExportCommodityNotEnough"
    );

    let hangar_launch = call_pi(
        &ctx, &mut sess, "UserLaunchCommodities",
        &[PyRep::Integer(3645), PyRep::Integer(100), PyRep::String("Hangar".into())],
        Some(&bound),
    ).expect("Hangar export");
    assert!(hangar_launch.dict_get("launchID").and_then(|v| v.as_i64()).unwrap_or(0) > 0);

    assert_eq!(
        call_pi(&ctx, &mut sess, "UserLaunchCommodities", &[PyRep::Integer(3645), PyRep::Integer(5_000), PyRep::String("ImportToColony".into())], Some(&bound)).unwrap_err().code,
        "CannotImportNotEnoughWarehouseSpace"
    );

    // DeleteLaunch error cases: invalid ID, not found, wrong owner, non-planetary item, wrong bound planet
    assert_eq!(call_pi(&ctx, &mut sess, "DeleteLaunch", &[PyRep::Integer(0)], None).unwrap_err().code, "InvalidArgument");
    assert_eq!(call_pi(&ctx, &mut sess, "DeleteLaunch", &[PyRep::Integer(999_999_999)], None).unwrap_err().code, "NotFound");

    ctx.db.with_mut_snapshot(|snap| {
        for (iid, tid, owner, loc) in [
            (888_101, 27_912, other_char, planet_id),
            (888_102, 34, char_id, 60_003_760),
            (888_104, 3645, char_id, planet_id),
        ] {
            snap.items.insert(iid, InventoryItemRecord {
                item_id: iid, type_id: tid, owner_id: owner, location_id: loc,
                flag: InventoryFlag::Hangar, quantity: 1, ..Default::default()
            });
        }
        snap.items.insert(888_103, InventoryItemRecord {
            item_id: 888_103, type_id: 2263, owner_id: char_id, location_id: i64::from(sys_id),
            flag: InventoryFlag::None, quantity: 1, ..Default::default()
        });
        snap.sp6_lifecycle
            .space_object_meta
            .entry(888_103)
            .or_default()
            .planet_id = Some(other_planet);
        snap.items.insert(888_105, InventoryItemRecord {
            item_id: 888_105, type_id: 2233, owner_id: char_id, location_id: planet_id,
            flag: InventoryFlag::None, quantity: 1, singleton: true, ..Default::default()
        });
        snap.structures.insert(
            888_105,
            eve_db::UpwellStructureRecord {
                structure_id: 888_105,
                type_id: 2233,
                owner_corp_id: 98_000_001,
                solar_system_id: sys_id,
                name: format!("Orbital:{planet_id}"),
                ..Default::default()
            },
        );
        snap.items.insert(888_106, InventoryItemRecord {
            item_id: 888_106, type_id: 2263, owner_id: char_id, location_id: i64::from(sys_id),
            flag: InventoryFlag::Locked, quantity: 1, ..Default::default()
        });
        snap.sp6_lifecycle
            .space_object_meta
            .entry(888_106)
            .or_default()
            .planet_id = Some(planet_id);
    });
    assert_eq!(call_pi(&ctx, &mut sess, "DeleteLaunch", &[PyRep::Integer(888_101)], None).unwrap_err().code, "CannotDestroyLaunchNotYours");
    assert_eq!(call_pi(&ctx, &mut sess, "DeleteLaunch", &[PyRep::Integer(888_102)], None).unwrap_err().code, "InvalidArgument");
    assert_eq!(call_pi(&ctx, &mut sess, "DeleteLaunch", &[PyRep::Integer(888_103)], Some(&bound)).unwrap_err().code, "NotFound");
    assert_eq!(call_pi(&ctx, &mut sess, "DeleteLaunch", &[PyRep::Integer(888_104)], Some(&bound)).unwrap_err().code, "InvalidArgument");
    assert_eq!(call_pi(&ctx, &mut sess, "DeleteLaunch", &[PyRep::Integer(888_105)], Some(&bound)).unwrap_err().code, "InvalidArgument");
    assert_eq!(call_pi(&ctx, &mut sess, "DeleteLaunch", &[PyRep::Integer(888_106)], Some(&bound)).unwrap_err().code, "ItemLocked");
    let launches_bound = call_pi(&ctx, &mut sess, "GetMyLaunchesDetails", &[], Some(&bound)).unwrap();
    let launches_text = format!("{launches_bound:?}");
    assert!(!launches_text.contains("888104"), "POCO hangar commodity stack must not appear in GetMyLaunchesDetails");
    assert!(!launches_text.contains("888105"), "Orbital Customs Office structure must not appear in GetMyLaunchesDetails");
}

#[test]
fn program_result_cancel_revert_ticking_and_moniker_properties() {
    let ctx = make_ctx();
    let char_id = 90_000_001_i64;
    let planet_id = 40_009_082_i64;
    let sys_id = 30_000_142_u32;
    let mut sess = char_session(char_id, sys_id);
    let bound = make_bound(char_id, planet_id);

    for m in [
        "CancelInstallProgram", "RevertChanges", "StartTicking", "GetProgramResultInfo",
        "GetLocalDistributionReport", "celestialIndex", "id",
    ] {
        assert_eq!(call_pi(&ctx, &mut sess, m, &[], None).unwrap_err().code, "InvalidArgument");
    }
    for m in ["CancelInstallProgram", "RevertChanges", "StartTicking"] {
        assert_eq!(call_pi(&ctx, &mut sess, m, &[], Some(&bound)).unwrap_err().code, "NotFound");
    }

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.balance = IskCents::from_isk(1_000_000);
        }
        snap.planetary_colonies.insert(
            (char_id, planet_id),
            PlanetaryColonyRecord {
                planet_id, owner_id: char_id, solar_system_id: sys_id,
                command_center_level: 2, pins_count: 1,
                extracted_commodities: HashMap::new(), last_extracted_unix: 1_775_399_000,
            },
        );
        save_pi_network(snap, char_id, planet_id, &PiColonyNetworkState {
            cpu_max: 7_057.0, pg_max: 9_000.0,
            pins: vec![PiPinState {
                pin_id: 502, type_id: 2848, extractor_resource_type_id: Some(2268),
                extractor_head_count: 2, extractor_heads: vec![(1, 0.0, 0.0), (2, 0.2, 0.2)],
                extractor_head_radius: 0.02, extractor_cycle_seconds: 600,
                program_install_unix: 1_775_399_000, ..Default::default()
            }],
            ..Default::default()
        });
    });

    let prog = call_pi(
        &ctx, &mut sess, "GetProgramResultInfo",
        &[
            PyRep::Integer(502), PyRep::Integer(2268),
            PyRep::List(vec![
                PyRep::Tuple(vec![PyRep::Real(0.0), PyRep::Real(0.0)]),
                PyRep::Tuple(vec![PyRep::Real(0.5), PyRep::Real(0.5)]),
            ]),
        ],
        None,
    ).expect("3-arg GetProgramResultInfo");
    if let PyRep::Tuple(vals) = prog {
        assert_eq!(vals[0].as_i64(), Some(2000));
        assert_eq!(vals[1].as_i64(), Some(600 * 10_000_000));
        assert_eq!(vals[2].as_i64(), Some(10));
    } else {
        panic!("expected Tuple");
    }

    assert_eq!(
        call_pi(&ctx, &mut sess, "CancelInstallProgram", &[PyRep::Integer(999)], Some(&bound)).unwrap_err().code,
        "PinDoesNotExist"
    );
    assert_eq!(
        call_pi(&ctx, &mut sess, "CancelInstallProgram", &[PyRep::Integer(502)], Some(&bound)).unwrap(),
        PyRep::Bool(true)
    );
    assert!(matches!(call_pi(&ctx, &mut sess, "colonies", &[], Some(&bound)).unwrap(), PyRep::Dict(_)));
    assert_eq!(call_pi(&ctx, &mut sess, "id", &[], Some(&bound)).unwrap(), PyRep::Integer(planet_id));
}

#[tokio::test]
async fn transfer_launch_import_export_and_sim_remaining_branches() {
    let ctx = make_ctx();
    let char_id = 90_000_001_i64;
    let planet_id = 40_009_082_i64;
    let missing_planet = 40_999_999_i64;
    let sys_id = 30_000_142_u32;
    let mut sess = char_session(char_id, sys_id);
    let ship_id = sess.ship_id.unwrap_or(100_000_001);
    sess.ship_id = Some(ship_id);
    let bound = make_bound(char_id, planet_id);

    // 1. UserTransferCommodities unbound success (`L457-460`) + Launch ColonyNotFound (`L529-534`)
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.balance = IskCents::from_isk(1_000_000);
        }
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
        save_pi_network(
            snap,
            char_id,
            planet_id,
            &PiColonyNetworkState {
                cpu_max: 7_057.0,
                pg_max: 9_000.0,
                last_simulated_unix: 1_775_399_000,
                pins: vec![
                    PiPinState {
                        pin_id: 701,
                        type_id: 2254, // Launchpad
                        contents: HashMap::from([(2268, 50)]),
                        ..Default::default()
                    },
                    PiPinState {
                        pin_id: 702,
                        type_id: 2541, // Storage
                        ..Default::default()
                    },
                ],
                links: vec![PiLinkState {
                    source_pin_id: 701,
                    dest_pin_id: 702,
                    level: 1,
                    bandwidth: 2500.0,
                    ..Default::default()
                }],
                ..Default::default()
            },
        );
    });
    assert!(call_pi(
        &ctx,
        &mut sess,
        "UserTransferCommodities",
        &[
            PyRep::Integer(planet_id),
            PyRep::List(vec![PyRep::Integer(701), PyRep::Integer(702)]),
            PyRep::Dict(vec![(PyRep::Integer(2268), PyRep::Integer(5))]),
        ],
        None,
    )
    .is_ok());

    // ColonyNotFound on UserLaunchCommodities + Import PinNotFound + Launch PinNotFound
    assert_eq!(
        call_pi(
            &ctx,
            &mut sess,
            "UserLaunchCommodities",
            &[PyRep::Integer(missing_planet), PyRep::Integer(2268), PyRep::Integer(5), PyRep::String("Storage".into())],
            None,
        )
        .unwrap_err()
        .code,
        "CannotExportNoColony"
    );

    // CannotExportNotInSameSolarSystem on bound CustomsOffice launch, whereas V24 Command Center rocket launches succeed remotely & while docked
    sess.solar_system_id = Some(30_000_144);
    assert_eq!(
        call_pi(
            &ctx,
            &mut sess,
            "UserLaunchCommodities",
            &[PyRep::Integer(planet_id), PyRep::Integer(2268), PyRep::Integer(2), PyRep::String("CustomsOffice".into())],
            Some(&bound),
        )
        .unwrap_err()
        .code,
        "CannotExportNotInSameSolarSystem"
    );
    // Remote + docked V24 Command Center multi-commodity launch succeeds & populates Blue FileTime + commodities dict in GetMyLaunchesDetails
    ctx.db.with_mut_snapshot(|snap| {
        let mut net = load_pi_network(snap, char_id, planet_id, 3);
        net.pins[0].contents.insert(2268, 200);
        net.pins[0].contents.insert(3645, 200);
        net.pins.push(PiPinState { pin_id: 703, type_id: 2543, contents: HashMap::from([(2268, 100)]), ..Default::default() });
        save_pi_network(snap, char_id, planet_id, &net);
    });
    sess.station_id = Some(60_003_760);
    // Docked CustomsOffice / Launchpad in same system is rejected with InvalidState
    sess.solar_system_id = Some(sys_id);
    for docked_call in [
        vec![PyRep::Integer(3645), PyRep::Integer(5), PyRep::String("CustomsOffice".into())],
        vec![PyRep::Integer(2268), PyRep::Integer(5), PyRep::String("Skyhook".into())],
        vec![PyRep::Integer(703), PyRep::Dict(vec![(PyRep::Integer(2268), PyRep::Integer(5))])],
    ] {
        assert_eq!(
            call_pi(&ctx, &mut sess, "UserLaunchCommodities", &docked_call, Some(&bound)).unwrap_err().code,
            "InvalidState"
        );
    }
    // Docked + remote V24 Command Center multi-stack rocket launch succeeds and returns Blue FileTime
    sess.solar_system_id = Some(30_000_144);
    let cc_ft = ctx.now_blueos_filetime_ticks();
    let cc_remote_rep = call_pi(
        &ctx,
        &mut sess,
        "UserLaunchCommodities",
        &[
            PyRep::Integer(701),
            PyRep::Dict(vec![
                (PyRep::Integer(3645), PyRep::Integer(50)),
                (PyRep::Integer(2268), PyRep::Integer(100)),
            ]),
        ],
        Some(&bound),
    )
    .expect("remote & docked V24 Command Center launch succeeds");
    assert_eq!(cc_remote_rep.as_i64(), Some(cc_ft));
    let remote_launches = call_pi(&ctx, &mut sess, "GetMyLaunchesDetails", &[PyRep::Integer(planet_id)], None)
        .expect("GetMyLaunchesDetails");
    let PyRep::List(remote_rows) = remote_launches else { panic!("expected launch list"); };
    let multi_row = remote_rows.last().expect("created launch row");
    assert_eq!(multi_row.dict_get("launchTime").and_then(PyRep::as_i64), Some(cc_ft));
    assert_eq!(multi_row.dict_get("quantity").and_then(PyRep::as_i64), Some(150));
    assert_eq!(multi_row.dict_get("solarSystemID").and_then(PyRep::as_i64), Some(i64::from(sys_id)));
    let PyRep::Dict(comms_entries) = multi_row.dict_get("commodities").expect("commodities dict") else {
        panic!("expected Dict for commodities");
    };
    assert_eq!(comms_entries.len(), 2);
    assert!(comms_entries.contains(&(PyRep::Integer(2268), PyRep::Integer(100))));
    assert!(comms_entries.contains(&(PyRep::Integer(3645), PyRep::Integer(50))));
    let multi_launch_id = multi_row.dict_get("launchID").and_then(PyRep::as_i64).unwrap();
    assert_eq!(call_pi(&ctx, &mut sess, "DeleteLaunch", &[PyRep::Integer(multi_launch_id)], Some(&bound)), Ok(PyRep::Bool(true)));

    // Multi-commodity ImportToColony credits every commodity 1:1 with proportional POCO import tax
    sess.station_id = None;
    sess.solar_system_id = Some(sys_id);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            77_700_099,
            eve_db::InventoryItemRecord {
                item_id: 77_700_099,
                type_id: 3645,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 50,
                ..Default::default()
            },
        );
        snap.items.insert(
            77_700_100,
            eve_db::InventoryItemRecord {
                item_id: 77_700_100,
                type_id: 2268,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 80,
                ..Default::default()
            },
        );
    });
    let multi_imp = call_pi(
        &ctx,
        &mut sess,
        "UserLaunchCommodities",
        &[
            PyRep::Integer(703),
            PyRep::Dict(vec![
                (PyRep::Integer(3645), PyRep::Integer(20)),
                (PyRep::Integer(2268), PyRep::Integer(30)),
            ]),
            PyRep::String("ImportToColony".into()),
        ],
        Some(&bound),
    )
    .expect("multi-commodity ImportToColony succeeds");
    assert_eq!(multi_imp.dict_get("routedQuantity").and_then(PyRep::as_i64), Some(50));
    ctx.db.with_snapshot(|snap| {
        let lp = load_pi_network(snap, char_id, planet_id, 3)
            .pins
            .into_iter()
            .find(|p| p.pin_id == 703)
            .unwrap();
        assert_eq!(lp.contents.get(&3645).copied(), Some(20));
        assert_eq!(lp.contents.get(&2268).copied(), Some(130));
    });

    // Short 2-arg form (`L505-508`) & Import InsufficientFunds (`L596-598`) + Export InsufficientFunds (`L690-692`)
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.balance = IskCents(0);
        }
    });
    assert_eq!(
        call_pi(
            &ctx,
            &mut sess,
            "UserLaunchCommodities",
            &[PyRep::Integer(9999), PyRep::Integer(2268), PyRep::Integer(5)],
            Some(&bound),
        )
        .unwrap_err()
        .code,
        "PinDoesNotExist"
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            77_700_001,
            eve_db::InventoryItemRecord {
                item_id: 77_700_001,
                type_id: 2268,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 100,
                ..Default::default()
            },
        );
    });
    assert_eq!(
        call_pi(
            &ctx,
            &mut sess,
            "UserLaunchCommodities",
            &[PyRep::Integer(2268), PyRep::Integer(10), PyRep::String("ImportToColony".into())],
            Some(&bound),
        )
        .unwrap_err()
        .code,
        "NotEnoughMoney"
    );
    assert_eq!(
        call_pi(
            &ctx,
            &mut sess,
            "UserLaunchCommodities",
            &[PyRep::Integer(2268), PyRep::Integer(10), PyRep::String("CustomsOffice".into())],
            Some(&bound),
        )
        .unwrap_err()
        .code,
        "NotEnoughMoney"
    );

    // Empty network: PinNotFound for Import and Export + dummy pin in GetLocalDistributionReport (`L563, 649, 1243`)
    let empty_planet = 40_009_084_i64;
    let empty_bound = make_bound(char_id, empty_planet);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.balance = IskCents::from_isk(1_000_000);
        }
        snap.planetary_colonies.insert(
            (char_id, empty_planet),
            PlanetaryColonyRecord {
                planet_id: empty_planet,
                owner_id: char_id,
                solar_system_id: sys_id,
                command_center_level: 0,
                pins_count: 0,
                extracted_commodities: HashMap::new(),
                last_extracted_unix: 0,
            },
        );
        save_pi_network(snap, char_id, empty_planet, &PiColonyNetworkState {
            pins: vec![PiPinState {
                pin_id: 99,
                type_id: 2469, // Basic Industry (not a Launchpad/Storage/CommandCenter)
                ..Default::default()
            }],
            last_simulated_unix: 1_775_399_000,
            ..Default::default()
        });
    });
    assert_eq!(
        call_pi(
            &ctx,
            &mut sess,
            "UserLaunchCommodities",
            &[PyRep::Integer(2268), PyRep::Integer(1), PyRep::String("ImportToColony".into())],
            Some(&empty_bound),
        )
        .unwrap_err()
        .code,
        "PinDoesNotExist"
    );
    assert_eq!(
        call_pi(
            &ctx,
            &mut sess,
            "UserLaunchCommodities",
            &[PyRep::Integer(2268), PyRep::Integer(1), PyRep::String("ExportFromColony".into())],
            Some(&empty_bound),
        )
        .unwrap_err()
        .code,
        "PinDoesNotExist"
    );
    assert!(call_pi(&ctx, &mut sess, "StartTicking", &[], Some(&empty_bound)).is_ok());
    assert!(call_pi(&ctx, &mut sess, "GetLocalDistributionReport", &[PyRep::Integer(999)], Some(&empty_bound)).is_ok());
    // Bound GetProgramResultInfo with & without planet_id prefix (`L1129-1145`)
    assert!(call_pi(
        &ctx,
        &mut sess,
        "GetProgramResultInfo",
        &[PyRep::Integer(empty_planet), PyRep::Integer(1), PyRep::Integer(2268), PyRep::List(vec![]), PyRep::Real(0.02)],
        Some(&empty_bound),
    ).is_ok());
    assert!(call_pi(
        &ctx,
        &mut sess,
        "GetProgramResultInfo",
        &[PyRep::Integer(1), PyRep::Integer(2268)],
        Some(&empty_bound),
    ).is_ok());
}

#[test]
fn pi_services_never_hit_unmapped_custom_info_fallback() {
    use eve_server_economy::services::industry_pi::{handle as handle_industry_pi, pi_orbital_registry::handle_pi_orbital_registry};

    let ctx = make_ctx();
    let (sys_id, planet_id) = (30_000_142_u32, 40_009_082_i64);
    let char_id = 90_000_001;
    let kw = HashMap::new();
    let mut sess = char_session(char_id, sys_id);
    let mut unauth_sess = SessionState::default();
    let mut non_gm_sess = char_session(char_id, sys_id);

    let assert_no_fallback = |svc: &str, meth: &str, err: BridgeRpcError| {
        assert!(
            err.client_error.is_some(),
            "{svc}.{meth} returned BridgeRpcError with client_error: None -> {err:?}"
        );
        let mapped = err.to_client_error_mapped(svc, meth);
        assert!(
            !mapped.used_unmapped_custom_info_fallback,
            "{svc}.{meth} hit unmapped CustomInfo fallback: err={err:?}, mapped={mapped:?}"
        );
    };

    for (svc, meth, args) in [
        ("planetMgr", "GetPlanetInfo", vec![]),
        ("planetMgr", "GetResourceData", vec![]),
        ("planetMgr", "GetColony", vec![]),
        ("planetMgr", "GetColony", vec![PyRep::Integer(planet_id)]),
        ("planetMgr", "GetPin", vec![PyRep::Integer(planet_id), PyRep::Integer(1)]),
        ("planetMgr", "UserUpdateNetwork", vec![]),
        ("planetMgr", "UpgradeCommandCenter", vec![]),
        ("planetMgr", "Flush", vec![PyRep::Integer(planet_id)]),
        ("planetMgr", "UserLaunchCommodities", vec![PyRep::Integer(planet_id)]),
        ("planetMgr", "UserTransferCommodities", vec![PyRep::Integer(planet_id)]),
        ("planetMgr", "DeleteLaunch", vec![PyRep::Integer(0)]),
        ("planetMgr", "DeleteLaunch", vec![PyRep::Integer(999_999_999)]),
        ("planetMgr", "GMGetCompleteResource", vec![PyRep::Integer(planet_id)]),
    ] {
        let err_unauth = handle_industry_pi(&ctx, &mut unauth_sess, svc, meth, &args, &kw, None)
            .expect("handled")
            .expect_err("unauth error");
        assert_no_fallback(svc, meth, err_unauth);

        let err_caller = handle_industry_pi(&ctx, &mut sess, svc, meth, &args, &kw, None)
            .expect("handled")
            .expect_err("caller error");
        assert_no_fallback(svc, meth, err_caller);
    }

    for (svc, meth, args) in [
        ("planetOrbitalRegistryBroker", "GetTaxRate", vec![]),
        ("planetOrbitalRegistryBroker", "GetSettingsInfo", vec![]),
        ("planetOrbitalRegistryBroker", "RevertOrbitalsToInterBus", vec![]),
        ("planetOrbitalRegistryBroker", "UpdateSettings", vec![PyRep::Integer(planet_id), PyRep::keyval([("orbitalTypeID", PyRep::Integer(4318))])]),
    ] {
        let err_registry = handle_pi_orbital_registry(&ctx, &mut non_gm_sess, svc, meth, &args, &kw, None)
            .expect("handled")
            .expect_err("error");
        assert_no_fallback(svc, meth, err_registry);

        let err_industry = handle_industry_pi(&ctx, &mut unauth_sess, svc, meth, &args, &kw, None)
            .expect("handled")
            .expect_err("error");
        assert_no_fallback(svc, meth, err_industry);
    }
}
