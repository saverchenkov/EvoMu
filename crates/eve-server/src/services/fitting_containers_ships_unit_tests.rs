//! Unit and mutation-killing tests for `services::fitting_containers_ships`
//! (containers, ALSC locks/logs, ship bays, volume calculations, item locking, and encoded items).

use super::fitting_containers_ships::*;
use crate::router::{BoundObjectEntry, ServerContext};
use eve_db::{InventoryFlag, InventoryItemRecord};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use std::collections::HashMap;
use std::sync::Arc;

fn make_ctx_and_session() -> (Arc<ServerContext>, SessionState) {
    let ctx = Arc::new(ServerContext::with_repository(Arc::new(
        eve_db::WorldRepository::with_demo_seed(),
    )));
    let mut sess = SessionState::new(91_001);
    sess.user_id = Some(1);
    sess.character_id = Some(90_000_001);
    sess.corporation_id = Some(98_000_001);
    sess.station_id = Some(60_003_760);
    sess.solar_system_id = Some(30_000_142);
    sess.ship_id = Some(100_000_001);
    ctx.sync_session(&mut sess);
    (ctx, sess)
}

#[test]
fn container_ship_runtime_state_passwords_and_persistence() {
    let (ctx, _) = make_ctx_and_session();
    ctx.db.with_mut_snapshot(|snap| {
        assert_eq!(container_password_snap(snap, 5001, 1), None);
        assert_eq!(container_password_snap(snap, 5001, 2), None);

        set_container_password_snap(snap, 5001, 1, "open_pw", 0).unwrap();
        set_container_password_snap(snap, 5001, 2, "cfg_pw", 0).unwrap();
        assert_eq!(container_password_snap(snap, 5001, 1).as_deref(), Some("open_pw"));
        assert_eq!(container_password_snap(snap, 5001, 2).as_deref(), Some("cfg_pw"));

        set_container_password_snap(snap, 5001, 1, "", 0).unwrap();
        assert_eq!(container_password_snap(snap, 5001, 1), None);
        assert_eq!(container_password_snap(snap, 5001, 2).as_deref(), Some("cfg_pw"));
    });
    ctx.db.with_snapshot(|snap| {
        assert_eq!(container_password_snap(snap, 5001, 2).as_deref(), Some("cfg_pw"));
    });

    ctx.db.with_mut_snapshot(|snap| {
        set_alsc_item_locked_snap(snap, 777, true, 0).unwrap();
    });
    assert!(ctx.db.with_snapshot(|snap| snap.is_item_in_alsc_lock(777)));
}

#[test]
fn is_container_group_and_effective_item_unit_volume_across_hull_classes() {
    let (ctx, _) = make_ctx_and_session();
    assert!(is_container_group(0, 23)); // Jetcan type 23
    for grp in [12, 340, 448, 649, 1247, 1246, 4137] {
        assert!(is_container_group(grp, 100), "group {grp} must be container");
    }
    assert!(!is_container_group(25, 587));

    // Singleton vs packaged Rifter (587, group 25 frigate -> packaged 2500.0)
    let mut rifter = InventoryItemRecord {
        item_id: 1,
        type_id: 587,
        owner_id: 90_000_001,
        location_id: 60_003_760,
        flag: InventoryFlag::Hangar,
        quantity: 1,
        singleton: true,
        version: 1,
        ..Default::default()
    };
    let sde_vol = ctx.sde.types.get(&587).unwrap().volume;
    assert_eq!(effective_item_unit_volume(&ctx.sde, &rifter), sde_vol);
    rifter.singleton = false;
    assert_eq!(effective_item_unit_volume(&ctx.sde, &rifter), 2_500.0);

    // Capsule (670, group 29 -> packaged 500.0)
    let capsule = InventoryItemRecord {
        type_id: 670,
        singleton: false,
        ..rifter.clone()
    };
    assert_eq!(effective_item_unit_volume(&ctx.sde, &capsule), 500.0);

    // Unknown type returns 0.0
    let unknown = InventoryItemRecord {
        type_id: 999_999_999,
        singleton: true,
        ..rifter
    };
    assert_eq!(effective_item_unit_volume(&ctx.sde, &unknown), 0.0);
}

#[test]
fn ship_bay_access_and_alsc_audit_logging() {
    let (ctx, _) = make_ctx_and_session();
    let owner_id = 90_000_001;
    let other_id = 90_000_002;
    let host_ship_id = 100_000_001;

    ctx.db.with_snapshot(|snap| {
        assert!(can_character_access_ship_bay_snap(
            snap, owner_id, host_ship_id, owner_id, true
        ));
    });

    // Disallow corp & fleet on ship config -> denied for non-owner
    ctx.db.with_mut_snapshot(|snap| {
        set_ship_access_config_snap(
            snap,
            host_ship_id,
            &ShipAccessConfig {
                allow_fleet_smb: false,
                allow_corp_smb: false,
                allow_fleet_hangar: false,
                allow_corp_hangar: false,
                password: Some("baypw".into()),
            },
            0,
        )
        .unwrap();
    });
    ctx.db.with_snapshot(|snap| {
        assert!(!can_character_access_ship_bay_with_password_snap(
            snap,
            other_id,
            host_ship_id,
            owner_id,
            true,
            Some("baypw")
        ));
    });

    // Seed an ALSC container (type 17366 = Station Warehouse Container / Secure Container in group 340 or 448)
    let alsc_tid = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 340)
        .map(|t| t.type_id)
        .unwrap_or(17366);
    let cont_id = 880_001;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            cont_id,
            InventoryItemRecord {
                item_id: cont_id,
                type_id: alsc_tid,
                owner_id: 98_000_001,
                location_id: 60_003_760,
                flag: InventoryFlag::CorpSAG1,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });
    ctx.db.with_mut_snapshot(|snap| {
        set_container_config_snap(
            snap,
            cont_id,
            &ContainerConfig {
                lock_by_default: true,
                password_per_action: false,
                config_bitmask: 3,
            },
            0,
        )
        .unwrap();
    });

    record_container_add_log(&ctx, owner_id, 880_002, 34, 100, cont_id);
    record_container_take_log(&ctx, owner_id, 880_002, 34, 50, cont_id);
    record_container_rename_log(&ctx, owner_id, cont_id, alsc_tid);

    let now_secs = ctx.now_unix_secs();
    ctx.db.with_snapshot(|snap| {
        assert!(container_has_active_audit_log_snap(snap, cont_id, now_secs));
        assert!(snap.is_item_in_alsc_lock(880_002));
        assert!(container_alsc_logs_snap(snap, cont_id).len() >= 3);
    });
}

#[tokio::test]
async fn container_and_bay_move_validation_and_rpc_handlers() {
    let (ctx, mut sess) = make_ctx_and_session();
    let kw = HashMap::new();

    // 1. Self-move rejected
    let self_err = validate_container_and_bay_move(&ctx, 90_000_001, 100, 100, 4, &kw, None)
        .expect_err("self move must fail");
    assert_eq!(self_err.message, "CannotStoreShipInItself");

    // 2. ALSC locked item rejected
    ctx.db.with_mut_snapshot(|snap| {
        set_alsc_item_locked_snap(snap, 880_010, true, 0).unwrap();
    });
    let lock_err = validate_container_and_bay_move(&ctx, 90_000_001, 880_010, 60_003_760, 4, &kw, None)
        .expect_err("locked item move must fail");
    assert_eq!(lock_err.code, "ALSCItemLocked");

    // 3. Seed packaged cargo container (group 12 or 340) and assemble via AssembleCargoContainer
    let cont_tid = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 340)
        .map(|t| t.type_id)
        .unwrap_or(17366);
    let cont_id = 880_100;
    let tritanium_id = 880_101;
    let wrap_id = 880_102;
    let wrapped_child_id = 880_103;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            cont_id,
            InventoryItemRecord {
                item_id: cont_id,
                type_id: cont_tid,
                owner_id: 90_000_001,
                location_id: 60_003_760,
                flag: InventoryFlag::Hangar,
                quantity: 2,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            tritanium_id,
            InventoryItemRecord {
                item_id: tritanium_id,
                type_id: 34,
                owner_id: 90_000_001,
                location_id: 60_003_760,
                flag: InventoryFlag::Hangar,
                quantity: 500,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            wrap_id,
            InventoryItemRecord {
                item_id: wrap_id,
                type_id: 3468,
                owner_id: 90_000_001,
                location_id: 60_003_760,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            wrapped_child_id,
            InventoryItemRecord {
                item_id: wrapped_child_id,
                type_id: 34,
                owner_id: 90_000_001,
                location_id: wrap_id,
                flag: InventoryFlag::Locked,
                quantity: 25,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    // Opening packaged container fails
    let open_pkg = handle_containers_ships_and_fitting(
        &ctx,
        &mut sess,
        None,
        "invbroker",
        "ValidateItemCanBeOpened",
        &[PyRep::Integer(cont_id)],
        &kw,
    )
    .await
    .unwrap();
    assert_eq!(open_pkg.unwrap_err().code, "CantOpenPackagedItem");

    // AssembleCargoContainer splits stack of 2 and returns new singleton container
    let asm_rep = handle_containers_ships_and_fitting(
        &ctx,
        &mut sess,
        None,
        "invbroker",
        "AssembleCargoContainer",
        &[PyRep::Integer(cont_id)],
        &kw,
    )
    .await
    .unwrap()
    .expect("AssembleCargoContainer");
    let new_cid = asm_rep.dict_get("itemID").and_then(|v| v.as_i64()).unwrap();
    assert_ne!(new_cid, cont_id);

    // ValidateItemCanBeOpened and ValidateItemListCanBeOpened succeed on assembled container
    let open_ok = handle_containers_ships_and_fitting(
        &ctx,
        &mut sess,
        None,
        "invbroker",
        "ValidateItemListCanBeOpened",
        &[PyRep::List(vec![PyRep::Integer(new_cid)])],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(open_ok, PyRep::Bool(true));

    // Move tritanium into assembled container and test ALSCLockItems / ALSCUnlockItems / ALSCLogGet / ALSCConfigGet
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(it) = snap.items.get_mut(&tritanium_id) {
            it.location_id = new_cid;
        }
    });
    let cfg_get = handle_containers_ships_and_fitting(
        &ctx,
        &mut sess,
        None,
        "invbroker",
        "ALSCConfigGet",
        &[PyRep::Integer(new_cid)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(cfg_get.dict_get("containerID"), Some(&PyRep::Integer(new_cid)));

    let lock_res = handle_containers_ships_and_fitting(
        &ctx,
        &mut sess,
        None,
        "invbroker",
        "ALSCLockItems",
        &[
            PyRep::Integer(new_cid),
            PyRep::List(vec![PyRep::Integer(tritanium_id)]),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(lock_res.dict_get("locked"), Some(&PyRep::Bool(true)));

    // itemLocking.GetLockedItemLocations and GetItemsByLocation
    let locked_locs = handle_containers_ships_and_fitting(
        &ctx,
        &mut sess,
        None,
        "itemLocking",
        "GetLockedItemLocations",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    if let PyRep::List(locs) = locked_locs {
        assert!(locs.contains(&PyRep::Integer(new_cid)));
    } else {
        panic!("expected list");
    }

    let locked_by_loc = handle_containers_ships_and_fitting(
        &ctx,
        &mut sess,
        None,
        "itemLocking",
        "GetItemsByLocation",
        &[PyRep::Integer(new_cid)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(locked_by_loc, PyRep::Dict(_)));

    let unlock_res = handle_containers_ships_and_fitting(
        &ctx,
        &mut sess,
        None,
        "invbroker",
        "ALSCUnlockItems",
        &[
            PyRep::Integer(new_cid),
            PyRep::List(vec![PyRep::Integer(tritanium_id)]),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(unlock_res.dict_get("locked"), Some(&PyRep::Bool(false)));

    let log_res = handle_containers_ships_and_fitting(
        &ctx,
        &mut sess,
        None,
        "invbroker",
        "ALSCLogGet",
        &[PyRep::Integer(new_cid)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    let PyRep::List(entries) = log_res else {
        panic!("expected List from ALSCLogGet");
    };
    assert!(entries.len() >= 2);
    assert!(entries[0].dict_get("actionID").and_then(PyRep::as_i64).is_some());
}

#[tokio::test]
async fn invbroker_misc_and_encoded_items_decode_item() {
    let (ctx, mut sess) = make_ctx_and_session();
    let kw = HashMap::new();
    let bound = BoundObjectEntry {
        bound_id: 1,
        session_id: sess.session_id,
        user_id: sess.user_id.unwrap_or(1),
        character_id: sess.character_id.unwrap_or(140_000_001) as i64,
        service: "invbroker".into(),
        object_id: 100_000_001,
        oid_str: "N=1:1".into(),
        ref_id: 1,
        is_simulated_stub: false,
    };
    let char_id = sess.character_id.unwrap_or(90_000_001);
    let wrap_loc = sess.station_id.unwrap_or(60_003_760);
    let secure_cont_tid = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 340)
        .expect("secure container type")
        .type_id;
    let planet_id = 40_000_006i64;
    let poco_id = 880_200i64;
    let spaceport_pin_id = 880_201i64;
    ctx.db.with_mut_snapshot(|s| {
        s.items.insert(
            880_102,
            InventoryItemRecord {
                item_id: 880_102,
                type_id: 3468,
                owner_id: char_id,
                location_id: wrap_loc,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        s.items.insert(
            880_103,
            InventoryItemRecord {
                item_id: 880_103,
                type_id: secure_cont_tid,
                owner_id: char_id,
                location_id: wrap_loc,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        s.planetary_colonies.insert(
            (char_id, planet_id),
            eve_db::PlanetaryColonyRecord {
                planet_id,
                owner_id: char_id,
                solar_system_id: 30_000_142,
                command_center_level: 1,
                pins_count: 1,
                extracted_commodities: HashMap::new(),
                last_extracted_unix: 1_775_400_000,
            },
        );
        let pi_note_id = {
            let mixed = ((char_id.unsigned_abs() & 0xFFFF_FFFF) << 24)
                ^ (planet_id.unsigned_abs() & 0xFFFF_FFFF);
            -((mixed as i64).max(1) + 3_000_000_000_000)
        };
        let net_json = serde_json::json!({
            "pins": [{
                "pin_id": spaceport_pin_id,
                "type_id": 2256u32,
                "latitude": 0.1_f64,
                "longitude": 0.1_f64,
                "schematic_id": null,
                "cpu_usage": 0.0_f64,
                "pg_usage": 0.0_f64,
                "contents": { "2268": 10u64 }
            }],
            "links": [],
            "routes": [],
            "cpu_used": 0.0_f64,
            "cpu_max": 5_000.0_f64,
            "pg_used": 0.0_f64,
            "pg_max": 9_000.0_f64
        })
        .to_string();
        s.owner_notes.insert(
            pi_note_id,
            eve_db::OwnerNoteRecord {
                note_id: pi_note_id,
                character_id: -1,
                item_id: planet_id,
                label: format!("pi_net:{char_id}:{planet_id}"),
                note: net_json,
                timestamp_unix: 0,
            },
        );
        s.planetary_colony_layouts.insert(
            (char_id, planet_id),
            eve_db::PlanetaryColonyLayoutRecord {
                pins: vec![eve_db::PlanetaryPinRecord {
                    pin_id: spaceport_pin_id,
                    type_id: 2256,
                    latitude: 0.1,
                    longitude: 0.1,
                    schematic_id: None,
                    install_time_unix: None,
                    expiry_time_unix: None,
                    last_cycle_start_unix: None,
                    contents: vec![eve_db::PlanetaryPinContentRecord {
                        type_id: 2268,
                        amount: 10,
                    }],
                }],
                links: Vec::new(),
                routes: Vec::new(),
            },
        );
        s.structures.insert(
            poco_id,
            eve_db::UpwellStructureRecord {
                structure_id: poco_id,
                type_id: 2233,
                owner_corp_id: sess.corporation_id.unwrap_or(1_000_009),
                solar_system_id: 30_000_142,
                name: format!("Orbital:{planet_id}"),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
    });

    for (svc, method, args) in [
        ("invbroker", "GetDamageForCrystals", vec![]),
        ("invbroker", "GetAllItems", vec![PyRep::String("rifter".into())]),
        ("invbroker", "IsMyItemAtDockableLocation", vec![PyRep::Integer(100_000_001)]),
        ("invbroker", "BreakPlasticWrap", vec![PyRep::Integer(880_102)]),
        ("invbroker", "ClearCharges", vec![]),
        ("invbroker", "DestroyFitting", vec![PyRep::Integer(999_999)]),
        ("invbroker", "FitFitting", vec![PyRep::Integer(100_000_001)]),
        ("invbroker", "GetAssetWorth", vec![]),
        ("invbroker", "GetPriceForItems", vec![PyRep::List(vec![PyRep::Integer(100_000_001)])]),
        ("invbroker", "ListIncludingContainers", vec![PyRep::Integer(60_003_760)]),
        ("invbroker", "ListStationItems", vec![PyRep::Integer(60_003_760)]),
        ("invbroker", "ListStations", vec![]),
        ("invbroker", "Reprocess", vec![]),
        ("encodedItems", "DecodeItem", vec![PyRep::String("100000001:587".into())]),
    ] {
        let res = handle_containers_ships_and_fitting(
            &ctx,
            &mut sess,
            Some(&bound),
            svc,
            method,
            &args,
            &kw,
        )
        .await
        .expect("handler matched");
        assert!(res.is_ok(), "{svc}.{method} failed: {:?}", res);
    }

    let pi_res = ctx
        .dispatch_rpc(
            &mut sess,
            "invbroker",
            None,
            "ImportExportWithPlanet",
            &[
                PyRep::Integer(poco_id),
                PyRep::Integer(spaceport_pin_id),
                PyRep::Dict(Vec::new()),
                PyRep::Dict(vec![(PyRep::Integer(2268), PyRep::Integer(2))]),
            ],
            &kw,
            None,
        )
        .await;
    assert!(
        pi_res.is_ok(),
        "invbroker.ImportExportWithPlanet failed: {:?}",
        pi_res
    );

    let bound_cont = BoundObjectEntry {
        object_id: 880_103,
        ..bound.clone()
    };
    for method in ["HasExistingPasswordSet", "RetrievePassword"] {
        let res = handle_containers_ships_and_fitting(
            &ctx,
            &mut sess,
            Some(&bound_cont),
            "invbroker",
            method,
            &[PyRep::Integer(1)],
            &kw,
        )
        .await
        .expect("handler matched");
        assert!(res.is_ok(), "invbroker.{method} failed: {:?}", res);
    }
}

#[tokio::test]
async fn invbroker_empty_station_hangar_no_fallback_and_fit_reprocess_real() {
    let (ctx, mut sess) = make_ctx_and_session();
    let kw = HashMap::new();
    let char_id = sess.character_id.unwrap();
    let _ = ctx.db.acquire_online_lock(1, sess.session_id, Some(char_id), true, ctx.now_unix());
    let ship_id = sess.ship_id.unwrap();
    let station_id = sess.station_id.unwrap();
    let empty_station_id = 60_003_761_i64;

    // #537: Querying an empty station must return 0 rows, not fallback to universe items
    for method in ["ListStationItems", "ListIncludingContainers"] {
        let rep = handle_containers_ships_and_fitting(
            &ctx,
            &mut sess,
            None,
            "invbroker",
            method,
            &[PyRep::Integer(empty_station_id)],
            &kw,
        )
        .await
        .expect("handled")
        .expect("empty station list ok");
        let rows = match rep {
            PyRep::ObjectEx { ref list, .. } => list.len(),
            _ => panic!("expected CRowset ObjectEx, got {rep:?}"),
        };
        assert_eq!(rows, 0, "{method} leaked universe items into empty station");
    }

    // #582: invbroker.FitFitting fits real items, emits OnItemChange, and only reports truly missing items
    let mut lo_mods = ctx
        .sde
        .types
        .values()
        .filter(|t| {
            t.published
                && t.category_id == 7
                && t.effect_ids.contains(&11)
                && !t.default_attributes.contains_key(&182)
                && !t.default_attributes.contains_key(&1544)
                && !t.default_attributes.contains_key(&1548)
                && !t.default_attributes.contains_key(&2431)
                && t.volume <= 10.0
        })
        .map(|t| t.type_id)
        .collect::<Vec<_>>();
    lo_mods.sort_unstable();
    let hi_mod_tid = lo_mods[0];
    let missing_mod_tid = lo_mods[1];
    let mod_item_id = 880_901_i64;
    let ore_item_id = 880_902_i64;
    let mod_item_id_2 = 880_903_i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(sh) = snap.items.get_mut(&ship_id) {
            sh.location_id = station_id;
        }
        snap.items.insert(
            mod_item_id,
            InventoryItemRecord {
                item_id: mod_item_id,
                type_id: hi_mod_tid,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_item_id_2,
            InventoryItemRecord {
                item_id: mod_item_id_2,
                type_id: hi_mod_tid,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            ore_item_id,
            InventoryItemRecord {
                item_id: ore_item_id,
                type_id: 1230, // Veldspar
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1_000,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    let _ = ctx.drain_notifications_for_char(char_id);
    let fit_partial = handle_containers_ships_and_fitting(
        &ctx,
        &mut sess,
        None,
        "invbroker",
        "FitFitting",
        &[
            PyRep::Integer(ship_id),
            PyRep::List(vec![
                PyRep::Tuple(vec![PyRep::Integer(hi_mod_tid as i64), PyRep::Integer(1)]),
                PyRep::Tuple(vec![PyRep::Integer(missing_mod_tid as i64), PyRep::Integer(1)]),
            ]),
        ],
        &kw,
    )
    .await
    .expect("handled")
    .expect("FitFitting ok");
    assert_eq!(
        fit_partial,
        PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::Integer(missing_mod_tid as i64),
            PyRep::Integer(1),
        ])]),
        "FitFitting must return only genuinely missing items"
    );
    let notifs_after = ctx.drain_notifications_for_char(char_id);
    assert!(
        notifs_after
            .iter()
            .any(|n| n.event == "OnItemChange"),
        "FitFitting must emit OnItemChange when items move onto ship"
    );
    ctx.db.with_snapshot(|snap| {
        let on_ship_count = [mod_item_id, mod_item_id_2]
            .into_iter()
            .filter(|id| snap.items[id].location_id == ship_id)
            .count();
        assert_eq!(on_ship_count, 1, "one module must have moved onto the ship");
    });

    let fit_full = handle_containers_ships_and_fitting(
        &ctx,
        &mut sess,
        None,
        "invbroker",
        "FitFitting",
        &[
            PyRep::Integer(ship_id),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(hi_mod_tid as i64),
                PyRep::Integer(1),
            ])]),
        ],
        &kw,
    )
    .await
    .expect("handled")
    .expect("full FitFitting ok");
    assert_eq!(fit_full, PyRep::List(Vec::new()));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&mod_item_id].location_id, ship_id);
        assert_eq!(snap.items[&mod_item_id_2].location_id, ship_id);
    });

    // #582: invbroker.Reprocess delegates to real reprocessing instead of no-op
    let reproc = handle_containers_ships_and_fitting(
        &ctx,
        &mut sess,
        None,
        "invbroker",
        "Reprocess",
        &[PyRep::List(vec![PyRep::Integer(ore_item_id)])],
        &kw,
    )
    .await
    .expect("handled")
    .expect("invbroker.Reprocess real ok");
    assert_ne!(reproc, PyRep::List(Vec::new()));
    ctx.db.with_snapshot(|snap| {
        assert!(
            !snap.items.contains_key(&ore_item_id),
            "Veldspar stack should be consumed by invbroker.Reprocess"
        );
        let tritanium_qty: i64 = snap
            .items
            .values()
            .filter(|it| it.owner_id == char_id && it.location_id == station_id && it.type_id == 34)
            .map(|it| i64::from(it.quantity))
            .sum();
        assert!(tritanium_qty > 0, "Tritanium minerals must be yielded in hangar");
    });
}

#[tokio::test]
async fn alsc_config_log_and_password_check_reject_outsiders_non_containers_and_unprivileged_corp_members() {
    let (ctx, mut owner_sess) = make_ctx_and_session();
    let owner_id = owner_sess.character_id.unwrap();
    let corp_id = 98_000_001_i64;
    let roleless_corp_mate_id = 90_000_011_i64;
    let outsider_id = 90_000_002_i64;
    let alsc_type_id = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 448)
        .map(|t| t.type_id)
        .expect("SDE must contain group 448 ALSC");
    let freight_type_id = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 649)
        .map(|t| t.type_id)
        .expect("SDE must contain group 649 Freight Container");
    let sentry_type_id = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 449)
        .map(|t| t.type_id)
        .expect("SDE must contain group 449 Mobile Hybrid Sentry");
    let personal_alsc = 990_501_i64;
    let corp_alsc = 990_502_i64;
    let trit_id = 990_503_i64;
    let freight_cont = 990_504_i64;
    let sentry_id = 990_505_i64;
    let station_id = 60_003_760_i64;

    ctx.db.with_mut_snapshot(|snap| {
        for (iid, tid, oid) in [
            (personal_alsc, alsc_type_id, owner_id),
            (corp_alsc, alsc_type_id, corp_id),
            (trit_id, 34, owner_id),
            (freight_cont, freight_type_id, owner_id),
            (sentry_id, sentry_type_id, owner_id),
        ] {
            snap.items.insert(
                iid,
                InventoryItemRecord {
                    item_id: iid,
                    type_id: tid,
                    owner_id: oid,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: 1,
                    singleton: iid != trit_id,
                    ..Default::default()
                },
            );
        }
        if let Some(ch) = snap.characters.get_mut(&owner_id) {
            ch.corporation_id = corp_id;
        }
        if let Some(ch) = snap.characters.get_mut(&roleless_corp_mate_id) {
            ch.corporation_id = corp_id;
        }
        let corp = snap.corporations.entry(corp_id).or_default();
        corp.corporation_id = corp_id;
        corp.members.insert(owner_id);
        corp.member_roles.insert(owner_id, eve_db::corp_roles::ROLE_DIRECTOR);
        corp.member_roles.insert(roleless_corp_mate_id, 0);
    });

    let mut roleless_sess = owner_sess.clone();
    roleless_sess.character_id = Some(roleless_corp_mate_id);
    roleless_sess.corporation_id = Some(corp_id);
    roleless_sess.corp_role = 0;

    let mut outsider_sess = owner_sess.clone();
    outsider_sess.character_id = Some(outsider_id);
    outsider_sess.corporation_id = Some(98_000_099);
    outsider_sess.corp_role = 0;

    let mut director_sess = owner_sess.clone();
    director_sess.corporation_id = Some(corp_id);
    director_sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    let kw = HashMap::new();
    let alsc_denied = "ALSCAccessDenied";

    let make_bound_entry = |s: &SessionState, oid: i64| BoundObjectEntry {
        bound_id: oid as u64,
        session_id: s.session_id,
        user_id: s.user_id.unwrap_or(1),
        character_id: s.character_id.unwrap_or(owner_id),
        service: "invbroker".into(),
        object_id: oid,
        oid_str: format!("N=1:{oid}"),
        ref_id: 1,
        is_simulated_stub: false,
    };

    // Non-container Tritanium must reject even for owner across all three endpoints.
    for method in ["ALSCConfigGet", "ALSCLogGet", "HasExistingPasswordSet"] {
        let bound_trit = make_bound_entry(&owner_sess, trit_id);
        let (trit_b, trit_args) = if method == "HasExistingPasswordSet" {
            (Some(&bound_trit), vec![PyRep::Integer(1)])
        } else {
            (None, vec![PyRep::Integer(trit_id)])
        };
        let err = handle_containers_ships_and_fitting(
            &ctx,
            &mut owner_sess,
            trit_b,
            "invbroker",
            method,
            &trit_args,
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err.code, alsc_denied, "{method} must reject non-container");

        let bound_personal = make_bound_entry(&outsider_sess, personal_alsc);
        let (pers_b, pers_args) = if method == "HasExistingPasswordSet" {
            (Some(&bound_personal), vec![PyRep::Integer(1)])
        } else {
            (None, vec![PyRep::Integer(personal_alsc)])
        };
        let err_out = handle_containers_ships_and_fitting(
            &ctx,
            &mut outsider_sess,
            pers_b,
            "invbroker",
            method,
            &pers_args,
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err_out.code, alsc_denied, "{method} must reject outsider");

        let bound_corp = make_bound_entry(&roleless_sess, corp_alsc);
        let (corp_b, corp_args) = if method == "HasExistingPasswordSet" {
            (Some(&bound_corp), vec![PyRep::Integer(1)])
        } else {
            (None, vec![PyRep::Integer(corp_alsc)])
        };
        let err_corp = handle_containers_ships_and_fitting(
            &ctx,
            &mut roleless_sess,
            corp_b,
            "invbroker",
            method,
            &corp_args,
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err_corp.code, alsc_denied, "{method} must reject roleless corp member");
    }

    // Owner on personal ALSC & Director on corp ALSC succeed.
    assert!(handle_containers_ships_and_fitting(
        &ctx,
        &mut owner_sess,
        None,
        "invbroker",
        "ALSCConfigGet",
        &[PyRep::Integer(personal_alsc)],
        &kw,
    )
    .await
    .unwrap()
    .is_ok());
    let bound_dir_corp = make_bound_entry(&director_sess, corp_alsc);
    assert!(handle_containers_ships_and_fitting(
        &ctx,
        &mut director_sess,
        Some(&bound_dir_corp),
        "invbroker",
        "HasExistingPasswordSet",
        &[PyRep::Integer(1)],
        &kw,
    )
    .await
    .unwrap()
    .is_ok());

    // Group 649 (Freight Container) is accepted and group 449 (Mobile Hybrid Sentry) is rejected.
    for method in ["ALSCConfigGet", "ALSCLogGet", "HasExistingPasswordSet"] {
        let bound_freight = make_bound_entry(&owner_sess, freight_cont);
        let (freight_b, freight_args) = if method == "HasExistingPasswordSet" {
            (Some(&bound_freight), vec![PyRep::Integer(1)])
        } else {
            (None, vec![PyRep::Integer(freight_cont)])
        };
        assert!(
            handle_containers_ships_and_fitting(
                &ctx,
                &mut owner_sess,
                freight_b,
                "invbroker",
                method,
                &freight_args,
                &kw,
            )
            .await
            .unwrap()
            .is_ok(),
            "{method} must accept group 649 freight container"
        );
        let bound_sentry = make_bound_entry(&owner_sess, sentry_id);
        let (sentry_b, sentry_args) = if method == "HasExistingPasswordSet" {
            (Some(&bound_sentry), vec![PyRep::Integer(1)])
        } else {
            (None, vec![PyRep::Integer(sentry_id)])
        };
        let sentry_err = handle_containers_ships_and_fitting(
            &ctx,
            &mut owner_sess,
            sentry_b,
            "invbroker",
            method,
            &sentry_args,
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(sentry_err.code, alsc_denied, "{method} must reject group 449 sentry");
    }
}

fn extract_bound_id_from_rep(rep: &PyRep) -> u64 {
    let target = match rep {
        PyRep::Tuple(items) if !items.is_empty() => &items[0],
        other => other,
    };
    if let Some(id) = target.as_i64().and_then(|v| u64::try_from(v).ok()) {
        return id;
    }
    let PyRep::SubStruct(sub) = target else {
        panic!("expected SubStruct or integer bound id, got {rep:?}");
    };
    let PyRep::SubStream(inner) = sub.as_ref() else {
        panic!("expected SubStream inside SubStruct, got {sub:?}");
    };
    let PyRep::Tuple(parts) = inner.as_ref() else {
        panic!("expected Tuple inside SubStream, got {inner:?}");
    };
    let oid = match parts.first() {
        Some(PyRep::Bytes(bytes)) => std::str::from_utf8(bytes).expect("utf-8 oid"),
        Some(PyRep::String(s)) => s.as_str(),
        other => panic!("expected oid Bytes/String in bound SubStream, got {other:?}"),
    };
    oid.rsplit(':')
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("invalid oid string {oid:?}"))
}

#[tokio::test]
async fn has_existing_password_set_bound_moniker_and_slot_validation() {
    let (ctx, mut owner_sess) = make_ctx_and_session();
    let owner_id = owner_sess.character_id.unwrap();
    let station_id = owner_sess.station_id.unwrap();
    let alsc_id = 880_210_i64;
    let outsider_id = 90_000_211_i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            alsc_id,
            InventoryItemRecord {
                item_id: alsc_id,
                type_id: 17366,
                owner_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        let mut outsider = snap.characters[&owner_id].clone();
        outsider.character_id = outsider_id;
        outsider.user_id = outsider_id as u64;
        outsider.corporation_id = 98_000_211;
        outsider.name = "Outsider Pilot".into();
        snap.characters.insert(outsider_id, outsider);
    });

    let kw = std::collections::HashMap::new();
    let trace = Some("machoNet:26000");

    // V24 client flow: MachoBindObject(station_id) -> GetInventoryFromId(alsc_id, 0) -> HasExistingPasswordSet(which)
    let station_bind_rep = ctx
        .dispatch_rpc(
            &mut owner_sess,
            "invbroker",
            None,
            "MachoBindObject",
            &[PyRep::Integer(station_id), PyRep::None],
            &kw,
            trace,
        )
        .await
        .expect("MachoBindObject(station_id) must succeed");
    let station_bid = extract_bound_id_from_rep(&station_bind_rep);

    let cont_bind_rep = ctx
        .dispatch_rpc(
            &mut owner_sess,
            "invbroker",
            Some(station_bid),
            "GetInventoryFromId",
            &[PyRep::Integer(alsc_id), PyRep::Integer(0)],
            &kw,
            trace,
        )
        .await
        .expect("GetInventoryFromId(alsc_id, 0) must succeed");
    let cont_bid = extract_bound_id_from_rep(&cont_bind_rep);

    // 1. Neither password slot set -> both 1 (General) and 2 (Config) return false.
    for slot in [1_i64, 2_i64] {
        let rep = ctx
            .dispatch_rpc(
                &mut owner_sess,
                "invbroker",
                Some(cont_bid),
                "HasExistingPasswordSet",
                &[PyRep::Integer(slot)],
                &kw,
                trace,
            )
            .await
            .expect("bound HasExistingPasswordSet must succeed");
        assert_eq!(rep, PyRep::Bool(false), "slot {slot} must be false before SetPassword");
    }

    // 2. Only config password (which=2) set: slot 1 stays false, slot 2 returns true across bound/unbound/kwargs.
    ctx.db.with_mut_snapshot(|snap| {
        set_container_password_snap(snap, alsc_id, 2, "cfg-secret", 0).unwrap();
    });
    assert_eq!(
        ctx.dispatch_rpc(
            &mut owner_sess,
            "invbroker",
            Some(cont_bid),
            "HasExistingPasswordSet",
            &[PyRep::Integer(1)],
            &kw,
            trace,
        )
        .await
        .unwrap(),
        PyRep::Bool(false)
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut owner_sess,
            "invbroker",
            Some(cont_bid),
            "HasExistingPasswordSet",
            &[PyRep::Integer(2)],
            &kw,
            trace,
        )
        .await
        .unwrap(),
        PyRep::Bool(true)
    );
    // Unbound calls (positional or kwargs containerID) are rejected; bound calls accept kwargs["which"] (AUTHZ-23).
    assert_eq!(
        ctx.dispatch_rpc(
            &mut owner_sess,
            "invbroker",
            None,
            "HasExistingPasswordSet",
            &[PyRep::Integer(alsc_id), PyRep::Integer(2)],
            &kw,
            trace,
        )
        .await
        .expect_err("unbound HasExistingPasswordSet must be rejected")
        .code,
        "InvalidBoundObject"
    );
    let mut kw_id = std::collections::HashMap::new();
    kw_id.insert("containerID".to_string(), PyRep::Integer(alsc_id));
    kw_id.insert("which".to_string(), PyRep::Integer(2));
    assert_eq!(
        ctx.dispatch_rpc(
            &mut owner_sess,
            "invbroker",
            None,
            "HasExistingPasswordSet",
            &[],
            &kw_id,
            trace,
        )
        .await
        .expect_err("unbound kwargs HasExistingPasswordSet must be rejected")
        .code,
        "InvalidBoundObject"
    );
    let mut kw_which = std::collections::HashMap::new();
    kw_which.insert("which".to_string(), PyRep::Integer(2));
    assert_eq!(
        ctx.dispatch_rpc(
            &mut owner_sess,
            "invbroker",
            Some(cont_bid),
            "HasExistingPasswordSet",
            &[],
            &kw_which,
            trace,
        )
        .await
        .unwrap(),
        PyRep::Bool(true)
    );

    // 3. Both slots set then slot 1 cleared: slot 1 returns false again while slot 2 remains true.
    ctx.db.with_mut_snapshot(|snap| {
        set_container_password_snap(snap, alsc_id, 1, "gen-secret", 0).unwrap();
    });
    assert_eq!(
        ctx.dispatch_rpc(
            &mut owner_sess,
            "invbroker",
            Some(cont_bid),
            "HasExistingPasswordSet",
            &[PyRep::Integer(1)],
            &kw,
            trace,
        )
        .await
        .unwrap(),
        PyRep::Bool(true)
    );
    ctx.db.with_mut_snapshot(|snap| {
        set_container_password_snap(snap, alsc_id, 1, "", 0).unwrap();
    });
    assert_eq!(
        ctx.dispatch_rpc(
            &mut owner_sess,
            "invbroker",
            Some(cont_bid),
            "HasExistingPasswordSet",
            &[PyRep::Integer(1)],
            &kw,
            trace,
        )
        .await
        .unwrap(),
        PyRep::Bool(false)
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut owner_sess,
            "invbroker",
            Some(cont_bid),
            "HasExistingPasswordSet",
            &[PyRep::Integer(2)],
            &kw,
            trace,
        )
        .await
        .unwrap(),
        PyRep::Bool(true)
    );

    // 4. Invalid `which` values (including small integers 3/99 and strings) must fail with InvalidPasswordType.
    for bad_which in [
        PyRep::Integer(0),
        PyRep::Integer(3),
        PyRep::Integer(99),
        PyRep::Integer(-1),
        PyRep::String("general".into()),
    ] {
        let err = ctx
            .dispatch_rpc(
                &mut owner_sess,
                "invbroker",
                Some(cont_bid),
                "HasExistingPasswordSet",
                &[bad_which.clone()],
                &kw,
                trace,
            )
            .await
            .expect_err("invalid which must be rejected");
        assert_eq!(err.code, "InvalidPasswordType", "bad which {bad_which:?}");
    }

    // 5. Station-bound HasExistingPasswordSet(1) resolves container_id=station_id and fails ContainerNotFound.
    let station_err = ctx
        .dispatch_rpc(
            &mut owner_sess,
            "invbroker",
            Some(station_bid),
            "HasExistingPasswordSet",
            &[PyRep::Integer(1)],
            &kw,
            trace,
        )
        .await
        .expect_err("station-bound HasExistingPasswordSet(1) must reject");
    assert_eq!(station_err.code, "ContainerNotFound");

    // 6. Outsider cannot bind or probe HasExistingPasswordSet on another pilot's container.
    let mut outsider_sess = SessionState {
        session_id: 211,
        user_id: Some(outsider_id as u64),
        character_id: Some(outsider_id),
        corporation_id: Some(98_000_211),
        station_id: Some(station_id),
        ..owner_sess.clone()
    };
    let bind_denied = ctx
        .dispatch_rpc(
            &mut outsider_sess,
            "invbroker",
            None,
            "MachoBindObject",
            &[PyRep::Integer(alsc_id), PyRep::None],
            &kw,
            trace,
        )
        .await
        .expect_err("outsider cannot bind another pilot's container");
    assert_eq!(bind_denied.code, "BindAuthorizationDenied");
    let forged_bound = BoundObjectEntry {
        bound_id: 99_211,
        session_id: outsider_sess.session_id,
        user_id: outsider_sess.user_id.unwrap(),
        character_id: outsider_id,
        service: "invbroker".into(),
        object_id: alsc_id,
        oid_str: format!("N=1:{alsc_id}"),
        ref_id: 1,
        is_simulated_stub: false,
    };
    let denied = handle_containers_ships_and_fitting(
        &ctx,
        &mut outsider_sess,
        Some(&forged_bound),
        "invbroker",
        "HasExistingPasswordSet",
        &[PyRep::Integer(2)],
        &kw,
    )
    .await
    .unwrap()
    .expect_err("outsider HasExistingPasswordSet must be denied");
    assert_eq!(denied.code, "ALSCAccessDenied");
}

#[tokio::test]
async fn alsc_log_get_rejects_same_corp_and_npc_corp_non_owner_without_mutating_logs() {
    let (ctx, mut owner_sess) = make_ctx_and_session();
    let owner_id = owner_sess.character_id.unwrap();
    let player_corp = 98_000_001_i64;
    owner_sess.corporation_id = Some(player_corp);
    let station_id = owner_sess.station_id.unwrap();
    let npc_corp = 1_000_009_i64;

    let personal_alsc = 880_220_i64;
    let corp_alsc = 880_221_i64;
    let npc_owner_id = 90_000_222_i64;
    let npc_peer_id = 90_000_223_i64;
    let npc_personal_alsc = 880_224_i64;
    let mate_dir_id = 90_000_225_i64;
    let mate_plain_id = 90_000_226_i64;
    let gm_id = 90_000_227_i64;

    ctx.db.with_mut_snapshot(|snap| {
        for (cid, item_owner) in [
            (personal_alsc, owner_id),
            (corp_alsc, player_corp),
            (npc_personal_alsc, npc_owner_id),
        ] {
            snap.items.insert(
                cid,
                InventoryItemRecord {
                    item_id: cid,
                    type_id: 17366,
                    owner_id: item_owner,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
        }
        let template = snap.characters[&owner_id].clone();
        for (cid, corp) in [
            (npc_owner_id, npc_corp),
            (npc_peer_id, npc_corp),
            (mate_dir_id, player_corp),
            (mate_plain_id, player_corp),
            (gm_id, 98_000_299),
        ] {
            let mut rec = template.clone();
            rec.character_id = cid;
            rec.user_id = cid as u64;
            rec.corporation_id = corp;
            rec.name = format!("Pilot {cid}");
            snap.characters.insert(cid, rec);
        }
        if let Some(ch) = snap.characters.get_mut(&owner_id) {
            ch.corporation_id = player_corp;
        }
        let corp = snap.corporations.entry(player_corp).or_default();
        corp.members.insert(owner_id);
        corp.members.insert(mate_dir_id);
        corp.members.insert(mate_plain_id);
        corp.member_roles.insert(
            mate_dir_id,
            eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_EQUIPMENT_CONFIG,
        );
    });

    ctx.db.with_mut_snapshot(|snap| {
        set_container_password_snap(snap, personal_alsc, 1, "p-pw", 0).unwrap();
        set_container_password_snap(snap, npc_personal_alsc, 1, "npc-pw", 0).unwrap();
        set_container_password_snap(snap, corp_alsc, 1, "c-pw", 0).unwrap();
    });

    let kw = std::collections::HashMap::new();
    let mut mate_dir_sess = SessionState {
        session_id: 225,
        user_id: Some(mate_dir_id as u64),
        character_id: Some(mate_dir_id),
        corporation_id: Some(player_corp),
        corp_role: eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_EQUIPMENT_CONFIG,
        ..owner_sess.clone()
    };
    let mut mate_plain_sess = SessionState {
        session_id: 226,
        user_id: Some(mate_plain_id as u64),
        character_id: Some(mate_plain_id),
        corporation_id: Some(player_corp),
        corp_role: 0,
        ..owner_sess.clone()
    };
    let mut npc_peer_sess = SessionState {
        session_id: 223,
        user_id: Some(npc_peer_id as u64),
        character_id: Some(npc_peer_id),
        corporation_id: Some(npc_corp),
        corp_role: 0,
        ..owner_sess.clone()
    };
    let mut gm_sess = SessionState {
        session_id: 227,
        user_id: Some(gm_id as u64),
        character_id: Some(gm_id),
        corporation_id: Some(98_000_299),
        corp_role: 0,
        role: eve_machonet::service_roles::ROLE_GM_DEFAULT,
        ..owner_sess.clone()
    };

    // 1. Same-player-corp colleague (even Director + EquipmentConfig) CANNOT read personal ALSC audit logs
    //    and CANNOT inject ALSCActionPasswordFailure entries.
    for args in [
        vec![PyRep::Integer(personal_alsc)],
        vec![PyRep::Integer(personal_alsc), PyRep::String("wrong".into())],
        vec![PyRep::Integer(personal_alsc), PyRep::String("p-pw".into())],
    ] {
        let err = handle_containers_ships_and_fitting(
            &ctx,
            &mut mate_dir_sess,
            None,
            "invbroker",
            "ALSCLogGet",
            &args,
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err.code, "ALSCAccessDenied");
    }

    // 2. Same-NPC-corp non-owner CANNOT read or pollute another pilot's personal ALSC audit logs.
    let npc_unbound_err = handle_containers_ships_and_fitting(
        &ctx,
        &mut npc_peer_sess,
        None,
        "invbroker",
        "ALSCLogGet",
        &[PyRep::Integer(npc_personal_alsc)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(npc_unbound_err.code, "ALSCAccessDenied");

    // AUTHZ-47: verify_bound_object rejects an NPC-corp non-owner on a passworded personal hangar
    // container, and ALSCLogGet also enforces defense-in-depth ALSCAccessDenied on a forged entry.
    let npc_bound_id = ctx
        .bind_verified_sub_object(&npc_peer_sess, "invbroker", npc_personal_alsc)
        .expect("bind verified sub object");
    assert_eq!(
        ctx.verify_bound_object(&npc_peer_sess, npc_bound_id)
            .unwrap_err()
            .code,
        "BoundObjectOwnershipViolation" // rpc-lint: allow error code assertion
    );
    let forged_npc_bound_entry = BoundObjectEntry {
        bound_id: npc_bound_id,
        session_id: npc_peer_sess.session_id,
        user_id: npc_peer_sess.user_id.unwrap(),
        character_id: npc_peer_id,
        service: "invbroker".into(),
        object_id: npc_personal_alsc,
        oid_str: format!("N=1:{npc_personal_alsc}"),
        ref_id: 1,
        is_simulated_stub: false,
    };
    let npc_bound_err = handle_containers_ships_and_fitting(
        &ctx,
        &mut npc_peer_sess,
        Some(&forged_npc_bound_entry),
        "invbroker",
        "ALSCLogGet",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(npc_bound_err.code, "ALSCAccessDenied");

    // Verify neither personal ALSC accumulated any ALSCActionPasswordFailure entry.
    let now = ctx.now_unix();
    ctx.db.with_snapshot(|snap| {
        assert!(
            container_alsc_logs_snap(snap, personal_alsc).is_empty(),
            "denied same-corp ALSCLogGet must not mutate personal ALSC audit log"
        );
        assert!(
            container_alsc_logs_snap(snap, npc_personal_alsc).is_empty(),
            "denied NPC-corp ALSCLogGet must not mutate personal ALSC audit log"
        );
        assert!(!container_has_active_audit_log_snap(snap, personal_alsc, now));
        assert!(!container_has_active_audit_log_snap(snap, npc_personal_alsc, now));
    });

    // 3. Personal owner and GM succeed via atomic entity_kv tx (recording failure then success).
    let wrong_pw_err = handle_containers_ships_and_fitting(
        &ctx,
        &mut owner_sess,
        None,
        "invbroker",
        "ALSCLogGet",
        &[PyRep::Integer(personal_alsc), PyRep::String("wrong".into())],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(wrong_pw_err.code, "ALSCPasswordNeededToViewAuditLog");
    let p_logs = ctx
        .db
        .with_snapshot(|snap| container_alsc_logs_snap(snap, personal_alsc));
    assert_eq!(p_logs.len(), 1);
    assert_eq!(p_logs[0].action, "ALSCActionPasswordFailure");
    assert_eq!(p_logs[0].actor_id, owner_id);

    assert!(
        handle_containers_ships_and_fitting(
            &ctx,
            &mut gm_sess,
            None,
            "invbroker",
            "ALSCLogGet",
            &[PyRep::Integer(personal_alsc), PyRep::String("p-pw".into())],
            &kw,
        )
        .await
        .unwrap()
        .is_ok(),
        "GM with valid config password must be able to read personal ALSC log"
    );

    // 4. Corp-owned ALSC still rejects unprivileged corp mate without log mutation and allows Director+Config.
    let corp_plain_err = handle_containers_ships_and_fitting(
        &ctx,
        &mut mate_plain_sess,
        None,
        "invbroker",
        "ALSCLogGet",
        &[PyRep::Integer(corp_alsc)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(corp_plain_err.code, "ALSCAccessDenied");
    assert!(ctx
        .db
        .with_snapshot(|snap| container_alsc_logs_snap(snap, corp_alsc))
        .is_empty());

    let corp_dir_wrong = handle_containers_ships_and_fitting(
        &ctx,
        &mut mate_dir_sess,
        None,
        "invbroker",
        "ALSCLogGet",
        &[PyRep::Integer(corp_alsc), PyRep::String("bad".into())],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(corp_dir_wrong.code, "ALSCPasswordNeededToViewAuditLog");
    assert_eq!(
        ctx.db
            .with_snapshot(|snap| container_alsc_logs_snap(snap, corp_alsc))[0]
            .action,
        "ALSCActionPasswordFailure"
    );

    assert!(
        handle_containers_ships_and_fitting(
            &ctx,
            &mut mate_dir_sess,
            None,
            "invbroker",
            "ALSCLogGet",
            &[PyRep::Integer(corp_alsc), PyRep::String("c-pw".into())],
            &kw,
        )
        .await
        .unwrap()
        .is_ok(),
        "corp Director + EquipmentConfig with valid config password must read corp ALSC log"
    );
}

#[tokio::test]
async fn authz_15_18_alsc_log_get_read_only_and_passwordless_no_failure_or_repack_lock_extension() {
    let (ctx, mut owner_sess) = make_ctx_and_session();
    let owner_id = owner_sess.character_id.unwrap();
    let station_id = owner_sess.station_id.unwrap();
    let alsc_id = 880_501_i64;
    let kw = HashMap::new();
    let now_unix = ctx.now_unix_secs();

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            alsc_id,
            InventoryItemRecord {
                item_id: alsc_id,
                type_id: 17366,
                owner_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });

    // 1. No password set: ALSCLogGet takes the read-only snapshot path (zero DB commits).
    let commits_before = ctx.db.tx_commit_count();
    let res = handle_containers_ships_and_fitting(
        &ctx,
        &mut owner_sess,
        None,
        "invbroker",
        "ALSCLogGet",
        &[PyRep::Integer(alsc_id)],
        &kw,
    )
    .await
    .unwrap();
    assert!(res.is_ok(), "ALSCLogGet without password set must succeed");
    assert_eq!(
        ctx.db.tx_commit_count(),
        commits_before,
        "AUTHZ-15: ALSCLogGet with no password must not commit a write transaction"
    );

    // 2. Configure the general password (slot 1) and seed an expired (>21 days) ALSCActionAdd entry.
    let expired_ts = now_unix.saturating_sub(22 * 86_400);
    ctx.db.with_mut_snapshot(|snap| {
        set_container_password_snap(snap, alsc_id, 1, "cfg-secret", now_unix).unwrap();
        append_alsc_log_snap(
            snap,
            alsc_id,
            AlscLogEntry {
                timestamp_unix: expired_ts,
                actor_id: owner_id,
                action: "ALSCActionAdd".into(),
                item_id: 34,
                item_type_id: 34,
                quantity: 10,
            },
            now_unix,
        )
        .unwrap();
        assert!(
            !container_has_active_audit_log_snap(snap, alsc_id, now_unix),
            "expired >21d ALSCActionAdd must not keep container repack-locked"
        );
    });

    // 3. Initial passwordless ALSCLogGet prompt returns ALSCPasswordNeededToViewAuditLog with ZERO
    //    DB write commits and ZERO ALSCActionPasswordFailure entries (AUTHZ-15 + AUTHZ-18).
    let commits_before_prompt = ctx.db.tx_commit_count();
    let prompt_err = handle_containers_ships_and_fitting(
        &ctx,
        &mut owner_sess,
        None,
        "invbroker",
        "ALSCLogGet",
        &[PyRep::Integer(alsc_id)],
        &kw,
    )
    .await
    .unwrap()
    .expect_err("passwordless ALSCLogGet must request password");
    assert_eq!(prompt_err.code, "ALSCPasswordNeededToViewAuditLog");
    assert_eq!(
        ctx.db.tx_commit_count(),
        commits_before_prompt,
        "AUTHZ-15/18: passwordless ALSCLogGet prompt must stay read-only"
    );
    ctx.db.with_snapshot(|snap| {
        let logs = container_alsc_logs_snap(snap, alsc_id);
        assert_eq!(logs.len(), 1, "passwordless prompt must not append a failure log entry");
        assert!(!container_has_active_audit_log_snap(snap, alsc_id, now_unix));
    });

    // 4. Wrong supplied password DOES log ALSCActionPasswordFailure, but must NOT extend 21d repack lock.
    let bad_err = handle_containers_ships_and_fitting(
        &ctx,
        &mut owner_sess,
        None,
        "invbroker",
        "ALSCLogGet",
        &[PyRep::Integer(alsc_id), PyRep::String("wrong-pw".into())],
        &kw,
    )
    .await
    .unwrap()
    .expect_err("wrong password must be rejected");
    assert_eq!(bad_err.code, "ALSCPasswordNeededToViewAuditLog");
    ctx.db.with_snapshot(|snap| {
        let logs = container_alsc_logs_snap(snap, alsc_id);
        assert!(logs.iter().any(|e| e.action == "ALSCActionPasswordFailure"));
        assert!(
            !container_has_active_audit_log_snap(snap, alsc_id, now_unix),
            "AUTHZ-18: ALSCActionPasswordFailure must not extend the 21-day repackage lock"
        );
    });

    // 5. Valid password logs ALSCActionPasswordSuccess + unlocks container, still NOT extending repack lock.
    let ok_res = handle_containers_ships_and_fitting(
        &ctx,
        &mut owner_sess,
        None,
        "invbroker",
        "ALSCLogGet",
        &[PyRep::Integer(alsc_id), PyRep::String("cfg-secret".into())],
        &kw,
    )
    .await
    .unwrap();
    assert!(ok_res.is_ok(), "valid password ALSCLogGet must succeed");
    ctx.db.with_snapshot(|snap| {
        let logs = container_alsc_logs_snap(snap, alsc_id);
        assert!(logs.iter().any(|e| e.action == "ALSCActionPasswordSuccess"));
        assert!(
            !container_has_active_audit_log_snap(snap, alsc_id, now_unix),
            "AUTHZ-18: ALSCActionPasswordSuccess must not extend the 21-day repackage lock"
        );
    });

    // 6. Subsequent ALSCLogGet after unlock is read-only (zero DB commits).
    let commits_after_unlock = ctx.db.tx_commit_count();
    assert!(
        handle_containers_ships_and_fitting(
            &ctx,
            &mut owner_sess,
            None,
            "invbroker",
            "ALSCLogGet",
            &[PyRep::Integer(alsc_id)],
            &kw,
        )
        .await
        .unwrap()
        .is_ok()
    );
    assert_eq!(
        ctx.db.tx_commit_count(),
        commits_after_unlock,
        "AUTHZ-15: already-unlocked ALSCLogGet must stay read-only"
    );

    // 7. A fresh mutating action (ALSCActionAdd) DOES activate the 21-day repack lock.
    ctx.db.with_mut_snapshot(|snap| {
        append_alsc_log_snap(
            snap,
            alsc_id,
            AlscLogEntry {
                timestamp_unix: now_unix,
                actor_id: owner_id,
                action: "ALSCActionAdd".into(),
                item_id: 34,
                item_type_id: 34,
                quantity: 5,
            },
            now_unix,
        )
        .unwrap();
        assert!(
            container_has_active_audit_log_snap(snap, alsc_id, now_unix),
            "fresh ALSCActionAdd must activate the 21-day repackage lock"
        );
    });
}

#[tokio::test]
async fn authz_20_21_34_35_container_kind_root_location_roles_and_set_password() {
    // 1. Unified ContainerKind predicate matrix (AUTHZ-20 + AUTHZ-34).
    assert!(matches_container_kind(GROUP_CARGO_CONTAINER, 23, ContainerKind::AnyInventoryContainer));
    assert!(matches_container_kind(GROUP_CARGO_CONTAINER, 23, ContainerKind::InspectableCargoContainer));
    assert!(!matches_container_kind(GROUP_CARGO_CONTAINER, 23, ContainerKind::PasswordCapableSecureContainer));

    assert!(matches_container_kind(GROUP_SECURE_CARGO_CONTAINER, 3465, ContainerKind::AnyInventoryContainer));
    assert!(matches_container_kind(GROUP_SECURE_CARGO_CONTAINER, 3465, ContainerKind::InspectableCargoContainer));
    assert!(matches_container_kind(GROUP_SECURE_CARGO_CONTAINER, 3465, ContainerKind::PasswordCapableSecureContainer));

    assert!(matches_container_kind(GROUP_AUDIT_LOG_SECURE_CONTAINER, 17366, ContainerKind::AnyInventoryContainer));
    assert!(matches_container_kind(GROUP_AUDIT_LOG_SECURE_CONTAINER, 17366, ContainerKind::InspectableCargoContainer));
    assert!(matches_container_kind(GROUP_AUDIT_LOG_SECURE_CONTAINER, 17366, ContainerKind::PasswordCapableSecureContainer));

    assert!(matches_container_kind(GROUP_FREIGHT_CONTAINER, 17360, ContainerKind::AnyInventoryContainer));
    assert!(matches_container_kind(GROUP_FREIGHT_CONTAINER, 17360, ContainerKind::InspectableCargoContainer));
    assert!(!matches_container_kind(GROUP_FREIGHT_CONTAINER, 17360, ContainerKind::PasswordCapableSecureContainer));

    assert!(matches_container_kind(GROUP_MOBILE_SIPHON_UNIT, 0, ContainerKind::AnyInventoryContainer));
    assert!(!matches_container_kind(GROUP_MOBILE_SIPHON_UNIT, 0, ContainerKind::InspectableCargoContainer));
    assert!(!matches_container_kind(GROUP_MOBILE_SIPHON_UNIT, 0, ContainerKind::PasswordCapableSecureContainer));
    assert!(!matches_container_kind(18, 34, ContainerKind::AnyInventoryContainer));

    // 2. HQ-scoped ROLE_EQUIPMENT_CONFIG works for a corp container nested inside a TYPE_CORP_OFFICE
    //    at HQ across ALSCConfigGet, ALSCLogGet, SetPassword (moved via AUTHZ-35), and RetrievePassword
    //    (AUTHZ-21), while a container at a non-HQ station without roles is denied.
    let (ctx, mut member_sess) = make_ctx_and_session();
    let member_id = member_sess.character_id.unwrap();
    let corp_id = 98_503_021_i64;
    let ceo_id = 90_503_001_i64;
    let hq_station = member_sess.station_id.unwrap();
    let other_station = 60_008_494_i64;
    let hq_office_id = 880_520_i64;
    let hq_alsc_id = 880_521_i64;
    let other_office_id = 880_522_i64;
    let other_alsc_id = 880_523_i64;
    let kw = HashMap::new();

    member_sess.corporation_id = Some(corp_id);
    member_sess.corp_role = 0;

    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = eve_db::CorporationRecord::new(corp_id, "Scoped Roles Corp", "SRC", ceo_id);
        corp.hq_station_id = Some(hq_station);
        corp.members.insert(ceo_id);
        corp.members.insert(member_id);
        snap.corporations.insert(corp_id, corp);
        snap.corp_role_assignments.insert(
            (corp_id, member_id),
            eve_db::CorpMemberRoleAssignment {
                roles_at_hq: eve_db::corp_roles::ROLE_EQUIPMENT_CONFIG,
                ..Default::default()
            },
        );
        if let Some(ch) = snap.characters.get_mut(&member_id) {
            ch.corporation_id = corp_id;
            ch.station_id = Some(hq_station);
        }
        for (oid, loc) in [(hq_office_id, hq_station), (other_office_id, other_station)] {
            snap.items.insert(
                oid,
                InventoryItemRecord {
                    item_id: oid,
                    type_id: TYPE_CORP_OFFICE,
                    owner_id: corp_id,
                    location_id: loc,
                    flag: InventoryFlag::Hangar,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
        }
        for (cid, office) in [(hq_alsc_id, hq_office_id), (other_alsc_id, other_office_id)] {
            snap.items.insert(
                cid,
                InventoryItemRecord {
                    item_id: cid,
                    type_id: 17366,
                    owner_id: corp_id,
                    location_id: office,
                    flag: InventoryFlag::CorpSAG1,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
        }
    });

    let bound_hq = BoundObjectEntry {
        bound_id: 95_021,
        session_id: member_sess.session_id,
        user_id: member_sess.user_id.unwrap_or(1),
        character_id: member_id,
        service: "invbroker".into(),
        object_id: hq_alsc_id,
        oid_str: format!("N=1:{hq_alsc_id}"),
        ref_id: 1,
        is_simulated_stub: false,
    };
    let bound_other = BoundObjectEntry {
        bound_id: 95_022,
        object_id: other_alsc_id,
        oid_str: format!("N=1:{other_alsc_id}"),
        ..bound_hq.clone()
    };

    // At HQ, HQ-scoped EquipmentConfig role succeeds across all 4 endpoints.
    assert!(handle_containers_ships_and_fitting(
        &ctx,
        &mut member_sess,
        None,
        "invbroker",
        "ALSCConfigGet",
        &[PyRep::Integer(hq_alsc_id)],
        &kw,
    )
    .await
    .unwrap()
    .is_ok());
    assert!(handle_containers_ships_and_fitting(
        &ctx,
        &mut member_sess,
        None,
        "invbroker",
        "ALSCLogGet",
        &[PyRep::Integer(hq_alsc_id)],
        &kw,
    )
    .await
    .unwrap()
    .is_ok());
    assert!(handle_set_password(
        &ctx,
        &member_sess,
        Some(&bound_hq),
        "SetPassword",
        &[PyRep::Integer(1), PyRep::String("hq-pw".into())],
        &kw,
    )
    .await
    .is_ok());
    assert_eq!(
        handle_containers_ships_and_fitting(
            &ctx,
            &mut member_sess,
            Some(&bound_hq),
            "invbroker",
            "RetrievePassword",
            &[PyRep::Integer(1)],
            &kw,
        )
        .await
        .unwrap()
        .expect("HQ-scoped EquipmentConfig must retrieve HQ container password"),
        PyRep::String("hq-pw".into())
    );

    // At a non-HQ station, the same HQ-scoped role MUST be denied everywhere.
    member_sess.station_id = Some(other_station);
    assert_eq!(
        handle_containers_ships_and_fitting(
            &ctx,
            &mut member_sess,
            None,
            "invbroker",
            "ALSCConfigGet",
            &[PyRep::Integer(other_alsc_id)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "ALSCAccessDenied"
    );
    assert_eq!(
        handle_set_password(
            &ctx,
            &member_sess,
            Some(&bound_other),
            "SetPassword",
            &[PyRep::Integer(1), PyRep::String("other-pw".into())],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "CorpRoleRequired"
    );
    assert_eq!(
        handle_containers_ships_and_fitting(
            &ctx,
            &mut member_sess,
            Some(&bound_other),
            "invbroker",
            "RetrievePassword",
            &[PyRep::Integer(1)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "CorpRoleRequired"
    );
}

#[tokio::test]
async fn authz_23_has_existing_password_set_and_retrieve_password_strict_bound_wire_shape() {
    let (ctx, mut sess) = make_ctx_and_session();
    let char_id = sess.character_id.unwrap();
    let station_id = sess.station_id.unwrap();
    let alsc_id = 880_530_i64;
    let kw = HashMap::new();

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            alsc_id,
            InventoryItemRecord {
                item_id: alsc_id,
                type_id: 17366,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        set_container_password_snap(snap, alsc_id, 1, "pw-slot-1", 0).unwrap();
    });

    let bound_alsc = BoundObjectEntry {
        bound_id: 95_030,
        session_id: sess.session_id,
        user_id: sess.user_id.unwrap_or(1),
        character_id: char_id,
        service: "invbroker".into(),
        object_id: alsc_id,
        oid_str: format!("N=1:{alsc_id}"),
        ref_id: 1,
        is_simulated_stub: false,
    };
    let bound_wrong_svc = BoundObjectEntry {
        service: "ship".into(),
        ..bound_alsc.clone()
    };

    for method in ["HasExistingPasswordSet", "RetrievePassword"] {
        // Unbound receiver -> InvalidBoundObject
        assert_eq!(
            handle_containers_ships_and_fitting(
                &ctx,
                &mut sess,
                None,
                "invbroker",
                method,
                &[PyRep::Integer(alsc_id), PyRep::Integer(1)],
                &kw,
            )
            .await
            .unwrap()
            .unwrap_err()
            .code,
            "InvalidBoundObject", // rpc-lint: allow error code assertion
            "{method} unbound must fail"
        );
        // Wrong bound service -> InvalidBoundObject
        assert_eq!(
            handle_containers_ships_and_fitting(
                &ctx,
                &mut sess,
                Some(&bound_wrong_svc),
                "invbroker",
                method,
                &[PyRep::Integer(1)],
                &kw,
            )
            .await
            .unwrap()
            .unwrap_err()
            .code,
            "InvalidBoundObject", // rpc-lint: allow error code assertion
            "{method} non-invbroker receiver must fail"
        );
        // Two positional args -> InvalidArguments (no container_id heuristic)
        assert_eq!(
            handle_containers_ships_and_fitting(
                &ctx,
                &mut sess,
                Some(&bound_alsc),
                "invbroker",
                method,
                &[PyRep::Integer(alsc_id), PyRep::Integer(1)],
                &kw,
            )
            .await
            .unwrap()
            .unwrap_err()
            .code,
            "InvalidArguments", // rpc-lint: allow error code assertion
            "{method} two positional args must fail"
        );
        // Large integer (former container_id guess) or invalid slot -> InvalidPasswordType
        for bad_slot in [0_i64, 3, 100_000_001] {
            assert_eq!(
                handle_containers_ships_and_fitting(
                    &ctx,
                    &mut sess,
                    Some(&bound_alsc),
                    "invbroker",
                    method,
                    &[PyRep::Integer(bad_slot)],
                    &kw,
                )
                .await
                .unwrap()
                .unwrap_err()
                .code,
                "InvalidPasswordType", // rpc-lint: allow error code assertion
                "{method} bad slot {bad_slot} must fail"
            );
        }
    }

    // Valid bound single-arg wire shape succeeds for both methods.
    assert_eq!(
        handle_containers_ships_and_fitting(
            &ctx,
            &mut sess,
            Some(&bound_alsc),
            "invbroker",
            "HasExistingPasswordSet",
            &[PyRep::Integer(1)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap(),
        PyRep::Bool(true)
    );
    assert_eq!(
        handle_containers_ships_and_fitting(
            &ctx,
            &mut sess,
            Some(&bound_alsc),
            "invbroker",
            "RetrievePassword",
            &[PyRep::Integer(1)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap(),
        PyRep::String("pw-slot-1".into())
    );
}

mod set_password_unit_tests {
    use crate::router::{BoundObjectEntry, ServerContext};
    use crate::services::fitting_containers_ships::{self, handle_set_password};
    use eve_db::clock::VirtualServerClock;
    use eve_db::{InventoryFlag, InventoryItemRecord, WorldRepository};
    use eve_machonet::SessionState;
    use eve_proto::PyRep;
    use eve_sde::{InvType, SdeRegistry};
    use std::collections::HashMap;
    use std::sync::Arc;

fn make_test_type(type_id: u32, group_id: u32) -> InvType {
    InvType {
        type_id,
        group_id,
        category_id: 2,
        name: format!("Container-{type_id}"),
        mass: 100.0,
        volume: 100.0,
        capacity: 1_000.0,
        portion_size: 1,
        radius: 10.0,
        base_price: 10_000.0,
        published: true,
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
        tech_level: Some(1),
        default_effect_id: None,
        description: String::new(),
        effect_ids: Vec::new(),
        default_attributes: Default::default(),
    }
}

fn make_online_ctx() -> (ServerContext, i64) {
    let mut sde = SdeRegistry::default();
    // Group 340 = Secure Cargo Container, Group 448 = ALSC, Group 649 = Freight Container
    sde.types.insert(3465, make_test_type(3465, 340));
    sde.types.insert(17366, make_test_type(17366, 448));
    sde.types.insert(23003, make_test_type(23003, 649));

    let db = Arc::new(WorldRepository::with_demo_seed());
    let char_id = 90_000_001;
    db.acquire_online_lock(1, 501, Some(char_id), true, 1_775_400_000)
        .expect("online lock");
    let ctx = ServerContext::with_sde_and_repository(Arc::new(sde), db);
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_400_000)));
    (ctx, char_id)
}

fn make_item(item_id: i64, type_id: u32, owner_id: i64, location_id: i64) -> InventoryItemRecord {
    InventoryItemRecord {
        item_id,
        type_id,
        owner_id,
        location_id,
        flag: InventoryFlag::Hangar,
        quantity: 1,
        singleton: true,
        version: 1,
        dynamic_attributes: HashMap::new(),
        source_mutaplasmid_id: None,
        insured_payout_isk: 0.0,
        is_blueprint_copy: false,
        blueprint_runs_remaining: None,
    }
}

#[tokio::test]
async fn handle_set_password_validates_container_ownership_passwords_and_alsc_config() {
    let (ctx, char_id) = make_online_ctx();
    let station_id = 60_003_760_i64;
    let alsc_id = 777_001_i64;
    let freight_id = 777_002_i64;
    let remote_id = 777_003_i64;
    let corp_cont_id = 777_004_i64;
    let corp_id = 98_000_009_i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
        }
        let mut corp = snap.corporations.values().next().unwrap().clone();
        corp.corporation_id = corp_id;
        corp.ceo_id = 90_000_999;
        corp.members.insert(char_id);
        corp.member_roles.clear();
        snap.corporations.insert(corp_id, corp);
        snap.items
            .insert(alsc_id, make_item(alsc_id, 17366, char_id, station_id));
        snap.items
            .insert(freight_id, make_item(freight_id, 23003, char_id, station_id));
        snap.items
            .insert(remote_id, make_item(remote_id, 17366, char_id, 60_004_000));
        snap.items
            .insert(corp_cont_id, make_item(corp_cont_id, 17366, corp_id, station_id));
    });

    let mut session = SessionState::new(501);
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.corporation_id = Some(corp_id);
    session.station_id = Some(station_id);
    session.solar_system_id = Some(30_000_142);

    // Invalid slot (which = 0 or 3)
    let err = handle_set_password(
        &ctx,
        &session,
        None,
        "SetPassword",
        &[PyRep::Integer(alsc_id), PyRep::Integer(3), PyRep::String("abc".into())],
        &HashMap::new(),
    )
    .await
    .expect_err("which=3 rejected");
    assert_eq!(err.code, "InvalidPasswordType");

    // Non-string password rejected
    let err = handle_set_password(
        &ctx,
        &session,
        None,
        "SetPassword",
        &[PyRep::Integer(alsc_id), PyRep::Integer(1), PyRep::Integer(999)],
        &HashMap::new(),
    )
    .await
    .expect_err("non-string password rejected");
    assert_eq!(err.code, "InvalidPassword");

    // Freight container (group 649) rejected
    let err = handle_set_password(
        &ctx,
        &session,
        None,
        "SetPassword",
        &[PyRep::Integer(freight_id), PyRep::Integer(1), PyRep::String("pw".into())],
        &HashMap::new(),
    )
    .await
    .expect_err("freight container rejected");
    assert_eq!(err.code, "ContainerDoesNotSupportPassword");

    // Remote container rejected for ColocationRequired
    let err = handle_set_password(
        &ctx,
        &session,
        None,
        "SetPassword",
        &[PyRep::Integer(remote_id), PyRep::Integer(1), PyRep::String("pw".into())],
        &HashMap::new(),
    )
    .await
    .expect_err("remote container rejected");
    assert_eq!(err.code, "ColocationRequired");

    // Corp container without director/equipment role rejected
    let err = handle_set_password(
        &ctx,
        &session,
        None,
        "SetPassword",
        &[PyRep::Integer(corp_cont_id), PyRep::Integer(1), PyRep::String("pw".into())],
        &HashMap::new(),
    )
    .await
    .expect_err("missing corp role rejected");
    assert_eq!(err.code, "CorpRoleRequired");

    // Set general password (which=1) via bound entry
    let bound = BoundObjectEntry {
        bound_id: 1,
        session_id: 501,
        user_id: 1,
        character_id: char_id,
        service: "invbroker".into(),
        object_id: alsc_id,
        oid_str: "N=888444:1".into(),
        ref_id: 1,
        is_simulated_stub: false,
    };
    let ok = handle_set_password(
        &ctx,
        &session,
        Some(&bound),
        "SetPassword",
        &[PyRep::Integer(1), PyRep::String("secret1".into())],
        &HashMap::new(),
    )
    .await
    .expect("set password succeeds");
    assert_eq!(
        ok,
        PyRep::keyval([
            ("containerID", PyRep::Integer(alsc_id)),
            ("passwordSet", PyRep::Bool(true)),
        ])
    );

    // Changing existing password without matching oldPassword fails and logs ALSCActionPasswordFailure
    let err = handle_set_password(
        &ctx,
        &session,
        Some(&bound),
        "SetPassword",
        &[
            PyRep::Integer(1),
            PyRep::String("secret2".into()),
            PyRep::String("wrong".into()),
        ],
        &HashMap::new(),
    )
    .await
    .expect_err("wrong old password rejected");
    assert_eq!(err.code, "InvalidPassword");

    // Changing with matching oldPassword via ConfigureALSC updates bitmask flags
    let mut kwargs = HashMap::new();
    kwargs.insert("configBitmask".into(), PyRep::Integer(3));
    let ok2 = handle_set_password(
        &ctx,
        &session,
        Some(&bound),
        "ConfigureALSC",
        &[
            PyRep::Integer(1),
            PyRep::String("secret2".into()),
            PyRep::String("secret1".into()),
        ],
        &kwargs,
    )
    .await
    .expect("ConfigureALSC succeeds");
    assert_eq!(
        ok2,
        PyRep::keyval([
            ("containerID", PyRep::Integer(alsc_id)),
            ("passwordSet", PyRep::Bool(true)),
        ])
    );
}

#[tokio::test]
async fn set_password_covers_in_space_guards_station_override_corp_logs_and_clear() {
    let (ctx, char_id) = make_online_ctx();
    let corp_id = 98_000_001_i64;
    let sys_id = 30_000_142_u32;
    let station_id = 60_003_760_i64;
    let ship_id = 100_888_900_i64;
    let space_alsc_id = 888_501_i64;
    let cargo_alsc_id = 888_502_i64;
    let other_ship_alsc_id = 888_503_i64;
    let corp_alsc_id = 888_504_i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(station_id);
            ch.solar_system_id = sys_id;
            ch.corporation_id = corp_id;
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(
            space_alsc_id,
            InventoryItemRecord {
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                ..make_item(space_alsc_id, 17366, char_id, i64::from(sys_id))
            },
        );
        snap.items.insert(
            cargo_alsc_id,
            InventoryItemRecord {
                flag: InventoryFlag::Cargo,
                ..make_item(cargo_alsc_id, 17366, char_id, ship_id)
            },
        );
        snap.items.insert(
            other_ship_alsc_id,
            InventoryItemRecord {
                flag: InventoryFlag::Cargo,
                ..make_item(other_ship_alsc_id, 17366, char_id, ship_id + 99)
            },
        );
        snap.items.insert(
            corp_alsc_id,
            make_item(corp_alsc_id, 17366, corp_id, station_id),
        );
    });

    // 1. Station-bound override: bound object == caller_loc && args[0] > 2 switches to unbound args parsing.
    let mut docked_sess = SessionState::new(501);
    docked_sess.user_id = Some(1);
    docked_sess.character_id = Some(char_id);
    docked_sess.corporation_id = Some(corp_id);
    docked_sess.corp_role = eve_db::corp_roles::ROLE_EQUIPMENT_CONFIG;
    docked_sess.station_id = Some(station_id);
    docked_sess.solar_system_id = Some(sys_id);
    docked_sess.ship_id = Some(ship_id);

    let station_bound = BoundObjectEntry {
        bound_id: 2,
        session_id: 501,
        user_id: 1,
        character_id: char_id,
        service: "invbroker".into(),
        object_id: station_id,
        oid_str: format!("N={station_id}:2"),
        ref_id: 2,
        is_simulated_stub: false,
    };

    // Unrecognized/zero `which` -> InvalidPasswordType
    let bad_which = handle_set_password(
        &ctx,
        &docked_sess,
        Some(&station_bound),
        "SetPassword",
        &[PyRep::Integer(corp_alsc_id), PyRep::Integer(0), PyRep::String("pw".into())],
        &HashMap::new(),
    )
    .await
    .expect_err("which == 0 rejected");
    assert_eq!(bad_which.code, "InvalidPasswordType");

    // Corp container config password (which == 2) with ROLE_EQUIPMENT_CONFIG succeeds and records corp log,
    // without touching `unlocked_containers` (since which == 2 is config slot).
    let mut cfg_kw = HashMap::new();
    cfg_kw.insert("lockByDefault".into(), PyRep::Bool(true));
    cfg_kw.insert("passwordPerAction".into(), PyRep::Bool(false));
    let corp_res = handle_set_password(
        &ctx,
        &docked_sess,
        Some(&station_bound),
        "ALSCConfigSet",
        &[
            PyRep::Integer(corp_alsc_id),
            PyRep::Integer(2),
            PyRep::String("cfg_secret".into()),
        ],
        &cfg_kw,
    )
    .await
    .expect("corp ALSCConfigSet succeeds");
    assert_eq!(
        corp_res,
        PyRep::keyval([
            ("containerID", PyRep::Integer(corp_alsc_id)),
            ("passwordSet", PyRep::Bool(true)),
        ])
    );
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            fitting_containers_ships::container_password_snap(snap, corp_alsc_id, 2).as_deref(),
            Some("cfg_secret")
        );
        assert!(!crate::router::binding::binding_helpers::is_container_unlocked_snap(snap, corp_alsc_id, char_id));
        let cfg = fitting_containers_ships::container_config_snap(snap, corp_alsc_id);
        assert!(cfg.lock_by_default);
        assert!(!cfg.password_per_action);
        let logs = snap.corp_container_logs.get(&corp_id).expect("corp log written");
        assert!(logs
            .iter()
            .any(|l| l.container_id == corp_alsc_id && l.password_type.as_deref() == Some("config")));
    });

    // Item-bound PyRep::String first arg defaults `which = 1` + PyRep::None clears password
    let item_bound = BoundObjectEntry {
        bound_id: 3,
        session_id: 501,
        user_id: 1,
        character_id: char_id,
        service: "invbroker".into(),
        object_id: corp_alsc_id,
        oid_str: format!("N={corp_alsc_id}:3"),
        ref_id: 3,
        is_simulated_stub: false,
    };
    let set_gen = handle_set_password(
        &ctx,
        &docked_sess,
        Some(&item_bound),
        "SetPassword",
        &[PyRep::String("gen_pw".into())],
        &HashMap::new(),
    )
    .await
    .expect("item-bound 1-arg string sets general password");
    assert_eq!(set_gen.dict_get("passwordSet"), Some(&PyRep::Bool(true)));
    let clr_gen = handle_set_password(
        &ctx,
        &docked_sess,
        Some(&item_bound),
        "SetPassword",
        &[PyRep::None, PyRep::String("gen_pw".into())],
        &HashMap::new(),
    )
    .await
    .expect("clearing password with None sets passwordSet=false");
    assert_eq!(clr_gen.dict_get("passwordSet"), Some(&PyRep::Bool(false)));

    // 2. In-space checks: ShipNotInSpace, CannotDoWhileWarpingOrCloaked, ContainerNotInSpace,
    // OutsideOperationalRange, cargo colocation, and within-range success.
    let mut space_sess = docked_sess.clone();
    space_sess.station_id = None;
    let sys_handle = ctx.systems.get_or_spawn(sys_id);

    let no_ship = handle_set_password(
        &ctx,
        &space_sess,
        None,
        "SetPassword",
        &[PyRep::Integer(space_alsc_id), PyRep::String("pw".into())],
        &HashMap::new(),
    )
    .await
    .expect_err("ship not spawned rejected");
    assert_eq!(no_ship.code, "ShipNotInSpace");

    // In-space cargo inside active ship succeeds even without ball spawned; foreign ship cargo fails.
    let cargo_ok = handle_set_password(
        &ctx,
        &space_sess,
        None,
        "SetPassword",
        &[PyRep::Integer(cargo_alsc_id), PyRep::String("cargopw".into())],
        &HashMap::new(),
    )
    .await
    .expect("container in active ship cargo succeeds");
    assert_eq!(cargo_ok.dict_get("passwordSet"), Some(&PyRep::Bool(true)));
    let foreign_cargo = handle_set_password(
        &ctx,
        &space_sess,
        None,
        "SetPassword",
        &[PyRep::Integer(other_ship_alsc_id), PyRep::String("pw".into())],
        &HashMap::new(),
    )
    .await
    .expect_err("container inside another ship cargo rejected");
    assert_eq!(foreign_cargo.code, "ColocationRequired");

    // Spawn ship warping -> CannotDoWhileWarpingOrCloaked
    let mut ship_ball = eve_destiny::Ball {
        id: ship_id,
        type_id: 587,
        position: glam::DVec3::ZERO,
        velocity: glam::DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 1.0,
        mass: 1_000_000.0,
        radius: 10.0,
        speed_fraction: 0.0,
        mode: eve_destiny::MovementMode::Warp {
            origin: glam::DVec3::ZERO,
            destination: glam::DVec3::new(1_000_000.0, 0.0, 0.0),
            warp_speed_au_s: 3.0,
            total_distance: 1_000_000.0,
            phase: eve_destiny::WarpPhase::Cruising,
            elapsed_warp_time: 1.0,
        },
    };
    let _ = sys_handle.spawn_ball(ship_ball.clone()).await;
    let warp_err = handle_set_password(
        &ctx,
        &space_sess,
        None,
        "SetPassword",
        &[PyRep::Integer(space_alsc_id), PyRep::String("pw".into())],
        &HashMap::new(),
    )
    .await
    .expect_err("warping ship rejected");
    assert_eq!(warp_err.code, "CannotDoWhileWarpingOrCloaked");

    // Stop ship + cloak via CombatState -> CannotDoWhileWarpingOrCloaked
    ship_ball.mode = eve_destiny::MovementMode::Stop;
    let _ = sys_handle.spawn_ball(ship_ball).await;
    sys_handle
        .test_with_ballpark_mut_async(move |bp| {
            bp.combat_states.insert(
                ship_id,
                eve_destiny::CombatState {
                    is_cloaked: true,
                    ..Default::default()
                },
            );
        })
        .await;
    let cloak_err = handle_set_password(
        &ctx,
        &space_sess,
        None,
        "SetPassword",
        &[PyRep::Integer(space_alsc_id), PyRep::String("pw".into())],
        &HashMap::new(),
    )
    .await
    .expect_err("cloaked ship rejected");
    assert_eq!(cloak_err.code, "CannotDoWhileWarpingOrCloaked");

    // Decloak without spawning container ball -> ContainerNotInSpace
    sys_handle
        .test_with_ballpark_mut_async(move |bp| {
            bp.combat_states.get_mut(&ship_id).unwrap().is_cloaked = false;
        })
        .await;
    let no_cont = handle_set_password(
        &ctx,
        &space_sess,
        None,
        "SetPassword",
        &[PyRep::Integer(space_alsc_id), PyRep::String("pw".into())],
        &HashMap::new(),
    )
    .await
    .expect_err("unspawned space container rejected");
    assert_eq!(no_cont.code, "ContainerNotInSpace");

    // Spawn container at edge distance 2501 m (> 2500 m) -> OutsideOperationalRange
    let _ = sys_handle
        .spawn_ball(eve_destiny::Ball {
            id: space_alsc_id,
            type_id: 17366,
            position: glam::DVec3::new(2_521.0, 0.0, 0.0),
            velocity: glam::DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 100.0,
            radius: 10.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await;
    let oob_err = handle_set_password(
        &ctx,
        &space_sess,
        None,
        "SetPassword",
        &[PyRep::Integer(space_alsc_id), PyRep::String("pw".into())],
        &HashMap::new(),
    )
    .await
    .expect_err("edge dist > 2500m rejected");
    assert_eq!(oob_err.code, "OutsideOperationalRange");

    // Move container within exact edge distance 2500 m -> succeeds
    let _ = sys_handle
        .spawn_ball(eve_destiny::Ball {
            id: space_alsc_id,
            type_id: 17366,
            position: glam::DVec3::new(2_520.0, 0.0, 0.0),
            velocity: glam::DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 100.0,
            radius: 10.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await;
    let in_range_ok = handle_set_password(
        &ctx,
        &space_sess,
        None,
        "SetPassword",
        &[PyRep::Integer(space_alsc_id), PyRep::String("spacepw".into())],
        &HashMap::new(),
    )
    .await
    .expect("edge dist == 2500m succeeds");
    assert_eq!(in_range_ok.dict_get("passwordSet"), Some(&PyRep::Bool(true)));
}

#[tokio::test]
async fn handle_set_password_covers_binding_inspace_corp_logs_and_clear_paths() {
    let (ctx, char_id) = make_online_ctx();
    let station_id = 60_003_760_i64;
    let sys_id = 30_000_142_u32;
    let ship_id = 888_100_i64;
    let space_near_id = 888_201_i64;
    let space_far_id = 888_202_i64;
    let space_unspawned_id = 888_203_i64;
    let cargo_cont_id = 888_204_i64;
    let hangar_cont_id = 888_205_i64;
    let corp_cont_id = 888_206_i64;
    let other_char_cont_id = 888_207_i64;
    let corp_id = 98_000_001_i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
        }
        snap.items
            .insert(space_near_id, make_item(space_near_id, 3465, char_id, i64::from(sys_id)));
        snap.items
            .insert(space_far_id, make_item(space_far_id, 3465, char_id, i64::from(sys_id)));
        snap.items.insert(
            space_unspawned_id,
            make_item(space_unspawned_id, 3465, char_id, i64::from(sys_id)),
        );
        snap.items
            .insert(cargo_cont_id, make_item(cargo_cont_id, 17366, char_id, ship_id));
        snap.items
            .insert(hangar_cont_id, make_item(hangar_cont_id, 17366, char_id, station_id));
        let mut corp_item = make_item(corp_cont_id, 17366, corp_id, station_id);
        corp_item.flag = InventoryFlag::CorpSAG1;
        snap.items.insert(corp_cont_id, corp_item);
        snap.items
            .insert(other_char_cont_id, make_item(other_char_cont_id, 17366, 90_000_999, station_id));
    });

    // 1. Station-bound override + unbound args/kwargs variants + ItemNotFound + InvalidPasswordType
    let mut station_sess = SessionState::new(502);
    station_sess.user_id = Some(1);
    station_sess.character_id = Some(char_id);
    station_sess.corporation_id = Some(corp_id);
    station_sess.station_id = Some(station_id);
    station_sess.solar_system_id = Some(sys_id);

    let station_bound = BoundObjectEntry {
        bound_id: 2,
        session_id: 502,
        user_id: 1,
        character_id: char_id,
        service: "invbroker".into(),
        object_id: station_id,
        oid_str: format!("N=888445:{station_id}"),
        ref_id: 2,
        is_simulated_stub: false,
    };
    let mut kw_which = HashMap::new();
    kw_which.insert("which".into(), PyRep::Integer(2)); // config password slot
    kw_which.insert("newPassword".into(), PyRep::String("cfgpw".into()));
    let cfg_ok = handle_set_password(
        &ctx,
        &station_sess,
        Some(&station_bound),
        "ALSCConfigSet",
        &[PyRep::Integer(hangar_cont_id)],
        &kw_which,
    )
    .await
    .expect("station-bound which=2 succeeds");
    assert_eq!(
        cfg_ok,
        PyRep::keyval([
            ("containerID", PyRep::Integer(hangar_cont_id)),
            ("passwordSet", PyRep::Bool(true)),
        ])
    );
    // ALSCConfigSet with lockByDefault / passwordPerAction kwargs does NOT emit OnPasswordChanged
    let mut kw_flags = HashMap::new();
    kw_flags.insert("lockByDefault".into(), PyRep::Bool(true));
    kw_flags.insert("passwordPerAction".into(), PyRep::Bool(true));
    kw_flags.insert("which".into(), PyRep::Integer(2));
    kw_flags.insert("password".into(), PyRep::String("cfgpw2".into()));
    kw_flags.insert("oldPassword".into(), PyRep::String("cfgpw".into()));
    let _ = ctx.drain_notifications_for_char(char_id);
    handle_set_password(
        &ctx,
        &station_sess,
        Some(&station_bound),
        "ALSCConfigSet",
        &[PyRep::Integer(hangar_cont_id)],
        &kw_flags,
    )
    .await
    .expect("ALSCConfigSet flags succeed");
    let alsc_notes = ctx.drain_notifications_for_char(char_id);
    assert!(!alsc_notes.iter().any(|n| n.event == "OnPasswordChanged"));
    assert!(alsc_notes.iter().any(|n| n.event == "OnInvalidateCacheForLocations"));
    // Slot 2 does not populate ContainerUnlockedChar
    assert!(!ctx.db.with_snapshot(|snap| {
        crate::router::binding::binding_helpers::is_container_unlocked_snap(
            snap,
            hangar_cont_id,
            char_id,
        )
    }));

    // Item-bound string/None syntax (args = [String/None]) + clearing password emits OnPasswordChanged
    let item_bound = BoundObjectEntry {
        bound_id: 3,
        session_id: 502,
        user_id: 1,
        character_id: char_id,
        service: "invbroker".into(),
        object_id: hangar_cont_id,
        oid_str: format!("N=888446:{hangar_cont_id}"),
        ref_id: 3,
        is_simulated_stub: false,
    };
    handle_set_password(
        &ctx,
        &station_sess,
        Some(&item_bound),
        "SetPassword",
        &[PyRep::String("genpw".into())],
        &HashMap::new(),
    )
    .await
    .expect("item-bound single string sets slot 1");
    let set_notes = ctx.drain_notifications_for_char(char_id);
    assert!(set_notes.iter().any(|n| n.event == "OnPasswordChanged"));

    let clr_res = handle_set_password(
        &ctx,
        &station_sess,
        None,
        "SetPassword",
        &[PyRep::Integer(hangar_cont_id), PyRep::None, PyRep::String("genpw".into())],
        &HashMap::new(),
    )
    .await
    .expect("unbound [cid, None, old] clears password");
    assert_eq!(
        clr_res,
        PyRep::keyval([
            ("containerID", PyRep::Integer(hangar_cont_id)),
            ("passwordSet", PyRep::Bool(false)),
        ])
    );

    // Item-bound empty args -> which = 0 -> InvalidPasswordType
    let err_zero = handle_set_password(
        &ctx,
        &station_sess,
        Some(&item_bound),
        "SetPassword",
        &[],
        &HashMap::new(),
    )
    .await
    .expect_err("empty args invalid slot");
    assert_eq!(err_zero.code, "InvalidPasswordType");

    // Missing or non-owned item -> ItemNotFound
    assert_eq!(
        handle_set_password(
            &ctx,
            &station_sess,
            None,
            "SetPassword",
            &[PyRep::Integer(999_999_999), PyRep::String("pw".into())],
            &HashMap::new(),
        )
        .await
        .expect_err("missing item")
        .code,
        "ItemNotFound"
    );
    assert_eq!(
        handle_set_password(
            &ctx,
            &station_sess,
            None,
            "SetPassword",
            &[PyRep::Integer(other_char_cont_id), PyRep::String("pw".into())],
            &HashMap::new(),
        )
        .await
        .expect_err("other char item")
        .code,
        "ItemNotFound"
    );

    // Corp container WITH ROLE_EQUIPMENT_CONFIG succeeds and records corp_container_logs
    station_sess.corp_role = eve_db::corp_roles::ROLE_EQUIPMENT_CONFIG;
    handle_set_password(
        &ctx,
        &station_sess,
        None,
        "SetPassword",
        &[PyRep::Integer(corp_cont_id), PyRep::Integer(2), PyRep::String("corp-cfg".into())],
        &HashMap::new(),
    )
    .await
    .expect("corp container with ROLE_EQUIPMENT_CONFIG succeeds");
    ctx.db.with_snapshot(|snap| {
        let logs = snap.corp_container_logs.get(&corp_id).expect("corp log written");
        assert!(logs.iter().any(|l| {
            l.container_id == corp_cont_id
                && l.action == "set_password"
                && l.password_type.as_deref() == Some("config")
        }));
    });

    // 2. In-space container password guards
    let mut space_sess = SessionState::new(503);
    space_sess.user_id = Some(1);
    space_sess.character_id = Some(char_id);
    space_sess.corporation_id = Some(corp_id);
    space_sess.solar_system_id = None;
    space_sess.ship_id = Some(ship_id);

    // solar_system_id == None: hangar container rejected, cargo container inside ship_id allowed
    assert_eq!(
        handle_set_password(
            &ctx,
            &space_sess,
            None,
            "SetPassword",
            &[PyRep::Integer(hangar_cont_id), PyRep::String("pw".into())],
            &HashMap::new(),
        )
        .await
        .expect_err("hangar not colocated when solar_system_id is None")
        .code,
        "ColocationRequired"
    );
    handle_set_password(
        &ctx,
        &space_sess,
        None,
        "SetPassword",
        &[PyRep::Integer(cargo_cont_id), PyRep::String("pw".into())],
        &HashMap::new(),
    )
    .await
    .expect("cargo container on ship works even if solar_system_id is None");

    space_sess.solar_system_id = Some(sys_id);
    // Hangar container when in space -> ColocationRequired (`else if session.ship_id != Some(item.location_id)`)
    assert_eq!(
        handle_set_password(
            &ctx,
            &space_sess,
            None,
            "SetPassword",
            &[PyRep::Integer(hangar_cont_id), PyRep::String("pw".into())],
            &HashMap::new(),
        )
        .await
        .expect_err("hangar rejected while in space")
        .code,
        "ColocationRequired"
    );

    // Ship not spawned / ship_id == None -> ShipNotInSpace
    space_sess.ship_id = None;
    assert_eq!(
        handle_set_password(
            &ctx,
            &space_sess,
            None,
            "SetPassword",
            &[PyRep::Integer(space_near_id), PyRep::String("pw".into())],
            &HashMap::new(),
        )
        .await
        .expect_err("no ship_id -> ShipNotInSpace")
        .code,
        "ShipNotInSpace"
    );
    space_sess.ship_id = Some(ship_id);
    assert_eq!(
        handle_set_password(
            &ctx,
            &space_sess,
            None,
            "SetPassword",
            &[PyRep::Integer(space_near_id), PyRep::String("pw".into())],
            &HashMap::new(),
        )
        .await
        .expect_err("unspawned ship -> ShipNotInSpace")
        .code,
        "ShipNotInSpace"
    );

    // Spawn ship + near/far containers in space
    let sys_h = ctx.systems.get_or_spawn(sys_id);
    let ship_ball = eve_destiny::Ball {
        id: ship_id,
        type_id: 621,
        position: glam::DVec3::new(10_000.0, 0.0, 0.0),
        velocity: glam::DVec3::ZERO,
        max_velocity: 230.0,
        inertia: 0.47,
        mass: 10_000_000.0,
        radius: 50.0,
        speed_fraction: 0.0,
        mode: eve_destiny::MovementMode::Stop,
    };
    let mut cs = eve_destiny::CombatState::default();
    cs.is_cloaked = true;
    let _ = sys_h
        .spawn_ball_with_meta(ship_ball.clone(), cs, eve_destiny::SlimItemMeta::default())
        .await;
    let _ = sys_h
        .spawn_ball(eve_destiny::Ball {
            id: space_near_id,
            type_id: 3465,
            position: glam::DVec3::new(11_000.0, 0.0, 0.0),
            velocity: glam::DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 100.0,
            radius: 10.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await;
    let _ = sys_h
        .spawn_ball(eve_destiny::Ball {
            id: space_far_id,
            type_id: 3465,
            position: glam::DVec3::new(20_000.0, 0.0, 0.0),
            velocity: glam::DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 100.0,
            radius: 10.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await;

    // Cloaked -> CannotDoWhileWarpingOrCloaked
    assert_eq!(
        handle_set_password(
            &ctx,
            &space_sess,
            None,
            "SetPassword",
            &[PyRep::Integer(space_near_id), PyRep::String("pw".into())],
            &HashMap::new(),
        )
        .await
        .expect_err("cloaked ship blocked")
        .code,
        "CannotDoWhileWarpingOrCloaked"
    );

    // Cloaked via ball_slim_meta only -> CannotDoWhileWarpingOrCloaked
    sys_h
        .test_with_ballpark_mut_async(move |bp| {
            if let Some(cs) = bp.combat_states.get_mut(&ship_id) {
                cs.is_cloaked = false;
            }
            if let Some(meta) = bp.ball_slim_meta.get_mut(&ship_id) {
                meta.is_cloaked = true;
            }
        })
        .await;
    assert_eq!(
        handle_set_password(
            &ctx,
            &space_sess,
            None,
            "SetPassword",
            &[PyRep::Integer(space_near_id), PyRep::String("pw".into())],
            &HashMap::new(),
        )
        .await
        .expect_err("slim meta cloaked ship blocked")
        .code,
        "CannotDoWhileWarpingOrCloaked"
    );

    // Uncloak but warp -> CannotDoWhileWarpingOrCloaked
    let ship_pos = ship_ball.position;
    sys_h
        .test_with_ballpark_mut_async(move |bp| {
            if let Some(meta) = bp.ball_slim_meta.get_mut(&ship_id) {
                meta.is_cloaked = false;
            }
            if let Some(b) = bp.balls.get_mut(&ship_id) {
                b.mode = eve_destiny::MovementMode::new_warp(
                    ship_pos,
                    glam::DVec3::new(500_000.0, 0.0, 0.0),
                    3.0,
                );
            }
        })
        .await;
    assert_eq!(
        handle_set_password(
            &ctx,
            &space_sess,
            None,
            "SetPassword",
            &[PyRep::Integer(space_near_id), PyRep::String("pw".into())],
            &HashMap::new(),
        )
        .await
        .expect_err("warping ship blocked")
        .code,
        "CannotDoWhileWarpingOrCloaked"
    );

    // Stop ship: unspawned container -> ContainerNotInSpace, far -> OutsideOperationalRange, near -> Ok
    sys_h
        .test_with_ballpark_mut_async(move |bp| {
            if let Some(b) = bp.balls.get_mut(&ship_id) {
                b.mode = eve_destiny::MovementMode::Stop;
            }
        })
        .await;
    assert_eq!(
        handle_set_password(
            &ctx,
            &space_sess,
            None,
            "SetPassword",
            &[PyRep::Integer(space_unspawned_id), PyRep::String("pw".into())],
            &HashMap::new(),
        )
        .await
        .expect_err("unspawned container rejected")
        .code,
        "ContainerNotInSpace"
    );
    assert_eq!(
        handle_set_password(
            &ctx,
            &space_sess,
            None,
            "SetPassword",
            &[PyRep::Integer(space_far_id), PyRep::String("pw".into())],
            &HashMap::new(),
        )
        .await
        .expect_err("far container rejected")
        .code,
        "OutsideOperationalRange"
    );
    handle_set_password(
        &ctx,
        &space_sess,
        None,
        "SetPassword",
        &[PyRep::Integer(space_near_id), PyRep::String("spacepw".into())],
        &HashMap::new(),
    )
    .await
    .expect("in-range space container succeeds");
}

#[tokio::test]
async fn handle_set_password_corp_ownership_zero_corp_and_role_bitmask_mutants() {
    let (ctx, char_id) = make_online_ctx();
    let station_id = 60_003_760_i64;
    let test_corp_id = 98_777_001_i64;
    let other_corp_id = 98_777_002_i64;
    let personal_cont_id = 888_901_i64;
    let zero_owner_cont_id = 888_902_i64;
    let corp_cont_id = 888_903_i64;
    let other_corp_cont_id = 888_904_i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = 0;
        }
        let mut base_corp = snap.corporations.values().next().unwrap().clone();
        base_corp.corporation_id = test_corp_id;
        base_corp.ceo_id = 90_000_999; // NOT char_id
        base_corp.members.insert(char_id);
        base_corp.member_roles.clear();
        snap.corporations.insert(test_corp_id, base_corp);

        snap.items.insert(personal_cont_id, make_item(personal_cont_id, 17366, char_id, station_id));
        snap.items.insert(zero_owner_cont_id, make_item(zero_owner_cont_id, 17366, 0, station_id));
        let mut c_own = make_item(corp_cont_id, 17366, test_corp_id, station_id);
        c_own.flag = InventoryFlag::CorpSAG1;
        snap.items.insert(corp_cont_id, c_own);
        let mut c_other = make_item(other_corp_cont_id, 17366, other_corp_id, station_id);
        c_other.flag = InventoryFlag::CorpSAG1;
        snap.items.insert(other_corp_cont_id, c_other);
    });

    let mut sess = SessionState::new(599);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.station_id = Some(station_id);
    sess.solar_system_id = Some(30_000_142);

    // 1. DB corporation_id == 0 trying to access item with owner_id == 0 -> ItemNotFound
    sess.corporation_id = None;
    assert_eq!(
        handle_set_password(
            &ctx,
            &sess,
            None,
            "SetPassword",
            &[PyRep::Integer(zero_owner_cont_id), PyRep::String("pw".into())],
            &HashMap::new(),
        )
        .await
        .unwrap_err()
        .code,
        "ItemNotFound"
    );

    // 2. Non-zero DB corp_id accessing personal container (owner_id == char_id) without corp roles -> Ok
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = test_corp_id;
        }
    });
    sess.corporation_id = Some(test_corp_id);
    sess.corp_role = 0;
    let p_ok = handle_set_password(
        &ctx,
        &sess,
        None,
        "SetPassword",
        &[PyRep::Integer(personal_cont_id), PyRep::String("pw".into())],
        &HashMap::new(),
    )
    .await
    .expect("personal container bypasses corp check");
    assert_eq!(p_ok.dict_get("passwordSet"), Some(&PyRep::Bool(true)));

    // 3. Non-zero corp_id accessing different corp's container -> ItemNotFound
    //    (kills `corp_id == 0 || item.owner_id != corp_id` -> `!= 0` / `== corp_id`)
    assert_eq!(
        handle_set_password(
            &ctx,
            &sess,
            None,
            "SetPassword",
            &[PyRep::Integer(other_corp_cont_id), PyRep::String("pw".into())],
            &HashMap::new(),
        )
        .await
        .unwrap_err()
        .code,
        "ItemNotFound"
    );

    // 4. Corp container: DB corp_roles == 0, session.corp_role == ROLE_DIRECTOR -> Err("CorpRoleRequired")
    //    (session.corp_role cannot grant access without authoritative DB corporation roles)
    sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    assert_eq!(
        handle_set_password(
            &ctx,
            &sess,
            None,
            "SetPassword",
            &[PyRep::Integer(corp_cont_id), PyRep::String("pw1".into())],
            &HashMap::new(),
        )
        .await
        .unwrap_err()
        .code,
        "CorpRoleRequired"
    );

    // 5. Corp container: DB corp_roles == ROLE_DIRECTOR authorizes (even with session.corp_role == 0)
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations
            .get_mut(&test_corp_id)
            .unwrap()
            .member_roles
            .insert(char_id, eve_db::corp_roles::ROLE_DIRECTOR);
    });
    sess.corp_role = 0;
    handle_set_password(
        &ctx,
        &sess,
        None,
        "SetPassword",
        &[PyRep::Integer(corp_cont_id), PyRep::String("pw1".into())],
        &HashMap::new(),
    )
    .await
    .expect("DB ROLE_DIRECTOR authorizes corp container password update");
    handle_set_password(
        &ctx,
        &sess,
        None,
        "SetPassword",
        &[
            PyRep::Integer(corp_cont_id),
            PyRep::String("pw2".into()),
            PyRep::String("pw1".into()),
        ],
        &HashMap::new(),
    )
    .await
    .expect("DB ROLE_DIRECTOR grants access even when session.corp_role is 0");
}

#[tokio::test]
async fn set_password_ignores_forged_session_corp_and_enforces_db_membership_and_roles() {
    let (ctx, char_id) = make_online_ctx();
    let station_id = 60_003_760_i64;
    let other_station_id = 60_003_761_i64;
    let db_corp_id = 98_778_001_i64;
    let forged_corp_id = 98_778_002_i64;
    let npc_corp_id = 1_000_170_i64;
    let db_corp_cont_id = 889_101_i64;
    let forged_corp_cont_id = 889_102_i64;
    let npc_corp_cont_id = 889_103_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let base_corp = snap.corporations.values().next().unwrap().clone();
        let mut db_corp = base_corp.clone();
        db_corp.corporation_id = db_corp_id;
        db_corp.ceo_id = 90_000_999;
        db_corp.hq_station_id = Some(other_station_id);
        db_corp.members.insert(char_id);
        db_corp.member_roles.clear();
        snap.corporations.insert(db_corp_id, db_corp);

        let mut forged_corp = base_corp;
        forged_corp.corporation_id = forged_corp_id;
        forged_corp.ceo_id = 90_000_998;
        forged_corp.members.clear();
        forged_corp.member_roles.clear();
        // Even if stale role data lingered in forged_corp, character is not in forged_corp in DB.
        forged_corp
            .member_roles
            .insert(char_id, eve_db::corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(forged_corp_id, forged_corp);

        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = db_corp_id;
            ch.station_id = Some(station_id);
        }

        for (cid, owner) in [
            (db_corp_cont_id, db_corp_id),
            (forged_corp_cont_id, forged_corp_id),
            (npc_corp_cont_id, npc_corp_id),
        ] {
            let mut item = make_item(cid, 17366, owner, station_id);
            item.flag = InventoryFlag::CorpSAG1;
            snap.items.insert(cid, item);
        }
    });

    // 1. Forged/stale session.corporation_id + session.corp_role cannot access forged_corp's container.
    let mut sess = SessionState::new(611);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.station_id = Some(station_id);
    sess.solar_system_id = Some(30_000_142);
    sess.corporation_id = Some(forged_corp_id);
    sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_EQUIPMENT_CONFIG;

    let mut cfg_kw = HashMap::new();
    cfg_kw.insert("configBitmask".into(), PyRep::Integer(1));
    for (method, kwargs) in [("SetPassword", &HashMap::new()), ("ALSCConfigSet", &cfg_kw)] {
        let err = handle_set_password(
            &ctx,
            &sess,
            None,
            method,
            &[PyRep::Integer(forged_corp_cont_id), PyRep::String("forged-pw".into())],
            kwargs,
        )
        .await
        .expect_err("forged session.corporation_id must not authorize corp container");
        assert_eq!(err.code, "ItemNotFound");
    }

    // 2. Unmatured 24h pending role grant + HQ-scoped role at wrong station fail with CorpRoleRequired.
    let now_unix = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        snap.corp_governance
            .entry(db_corp_id)
            .or_default()
            .pending_role_grants
            .insert(char_id, (eve_db::corp_roles::ROLE_DIRECTOR, now_unix + 86_400));
        snap.corp_role_assignments.insert(
            (db_corp_id, char_id),
            eve_db::CorpMemberRoleAssignment {
                roles_at_hq: eve_db::corp_roles::ROLE_EQUIPMENT_CONFIG,
                ..Default::default()
            },
        );
    });
    let pending_err = handle_set_password(
        &ctx,
        &sess,
        None,
        "ALSCConfigSet",
        &[PyRep::Integer(db_corp_cont_id), PyRep::String("pending-pw".into())],
        &cfg_kw,
    )
    .await
    .expect_err("unmatured pending role & wrong-station HQ role must not authorize");
    assert_eq!(pending_err.code, "CorpRoleRequired");

    // 3. Authoritative DB corp membership + location-valid DB ROLE_EQUIPMENT_CONFIG succeeds
    //    even when session.corporation_id is None and session.corp_role is 0.
    ctx.db.with_mut_snapshot(|snap| {
        snap.corp_role_assignments.insert(
            (db_corp_id, char_id),
            eve_db::CorpMemberRoleAssignment {
                roles_at_other: eve_db::corp_roles::ROLE_EQUIPMENT_CONFIG,
                ..Default::default()
            },
        );
    });
    sess.corporation_id = None;
    sess.corp_role = 0;
    handle_set_password(
        &ctx,
        &sess,
        None,
        "ALSCConfigSet",
        &[PyRep::Integer(db_corp_cont_id), PyRep::String("db-auth-pw".into())],
        &cfg_kw,
    )
    .await
    .expect("DB corp + location-scoped ROLE_EQUIPMENT_CONFIG must authorize regardless of stale session");

    // 4. Stale session.corporation_id after character is removed from corp.members or moved to NPC corp fails.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(corp) = snap.corporations.get_mut(&db_corp_id) {
            corp.members.remove(&char_id);
        }
    });
    sess.corporation_id = Some(db_corp_id);
    sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    let excluded_err = handle_set_password(
        &ctx,
        &sess,
        None,
        "SetPassword",
        &[
            PyRep::Integer(db_corp_cont_id),
            PyRep::String("new-pw".into()),
            PyRep::String("db-auth-pw".into()),
        ],
        &HashMap::new(),
    )
    .await
    .expect_err("excluded member with stale session.corporation_id must fail");
    assert_eq!(excluded_err.code, "ItemNotFound");

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = npc_corp_id;
        }
    });
    sess.corporation_id = Some(npc_corp_id);
    let npc_err = handle_set_password(
        &ctx,
        &sess,
        None,
        "SetPassword",
        &[PyRep::Integer(npc_corp_cont_id), PyRep::String("npc-pw".into())],
        &HashMap::new(),
    )
    .await
    .expect_err("NPC corp container cannot be modified via session.corporation_id");
    assert_eq!(npc_err.code, "ItemNotFound");
}

}
