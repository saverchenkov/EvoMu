#![allow(unused_imports)]
//! Semantic unit tests split from `inventory_fitting_extra_unit_tests`.

use super::super::*;
use super::*;
use crate::services::fitting_containers_ships::{set_ship_access_config_snap, ShipAccessConfig};
use crate::services::inventory_fitting::{csprng_unit_f64, handle};
use eve_db::{
    corp_roles, CorporationRecord, InventoryFlag, InventoryItemRecord, TrainedSkillRecord,
    UpwellStructureRecord, WorldRepository,
};
use eve_proto::{BridgeRpcError, PyRep};
use std::collections::HashMap;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invbroker_add_fitting_prechecks_rig_destruction_charge_load_and_unfit_rules() {
    let (ctx, mut session, char_id, _corp_id, station_id, ship_id) = setup_inv_ctx();

    // 1. ItemNotFound on fitting slot
    assert_eq!(
        call_add(
            &ctx,
            &mut session,
            &[PyRep::Integer(999_999_999), PyRep::Integer(ship_id), PyRep::Integer(27)],
        )
        .await
        .unwrap_err()
        .code,
        "ItemNotFound"
    );

    // 2. Foreign-owned module, locked module, stacked module, non-module item, missing ship, non-ship target
    let foreign_mod = 96_600_301i64;
    let locked_mod = 96_600_302i64;
    let stacked_mod = 96_600_303i64;
    let non_mod = 96_600_304i64;
    let damaged_ehe = 96_600_305i64;
    let gun_mod = 96_600_306i64;
    let gun_mod2 = 96_600_307i64;
    let ammo_id = 96_600_308i64;
    let rig_id = 96_600_309i64;

    let rig_tid = ctx
        .sde
        .types
        .values()
        .find(|t| t.category_id == 7 && t.default_attributes.get(&1547).copied() == Some(1.0))
        .map(|t| t.type_id)
        .unwrap_or(31_358);

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            foreign_mod,
            mk_item(foreign_mod, 484, 96_699_999, station_id, InventoryFlag::Hangar, 1, true),
        );
        snap.items.insert(
            locked_mod,
            mk_item(locked_mod, 484, char_id, station_id, InventoryFlag::Locked, 1, true),
        );
        snap.items.insert(
            stacked_mod,
            mk_item(stacked_mod, 484, char_id, station_id, InventoryFlag::Hangar, 2, false),
        );
        snap.items.insert(
            non_mod,
            mk_item(non_mod, 34, char_id, station_id, InventoryFlag::Hangar, 1, true),
        );
        let mut ehe = mk_item(damaged_ehe, 40_714, char_id, station_id, InventoryFlag::Hangar, 1, true);
        ehe.dynamic_attributes.insert(eve_sde::attr_ids::DAMAGE, 10.0);
        snap.items.insert(damaged_ehe, ehe);
        snap.items.insert(
            gun_mod,
            mk_item(gun_mod, 484, char_id, station_id, InventoryFlag::Hangar, 1, true),
        );
        snap.items.insert(
            gun_mod2,
            mk_item(gun_mod2, 484, char_id, station_id, InventoryFlag::Hangar, 1, true),
        );
        snap.items.insert(
            ammo_id,
            mk_item(ammo_id, 182, char_id, station_id, InventoryFlag::Hangar, 100, false),
        );
        snap.items.insert(
            rig_id,
            mk_item(rig_id, rig_tid, char_id, ship_id, InventoryFlag::RigSlot0, 1, true),
        );
    });

    for (iid, dst, expected_code) in [
        (foreign_mod, ship_id, "ItemOwnershipViolation"),
        (locked_mod, ship_id, "ItemLocked"),
        (stacked_mod, ship_id, "CannotFitStackedModule"),
        (non_mod, ship_id, "ItemNotFittableModule"),
        (damaged_ehe, ship_id, "CannotRefitDamagedModule"),
        (gun_mod, 999_888_777, "ShipNotFound"),
        (gun_mod, non_mod, "InvalidFittingTarget"),
    ] {
        assert_eq!(
            call_add(
                &ctx,
                &mut session,
                &[PyRep::Integer(iid), PyRep::Integer(dst), PyRep::Integer(27)],
            )
            .await
            .unwrap_err()
            .code,
            expected_code,
            "failed precheck for item {iid} -> {dst}"
        );
    }

    // 3. Fit gun_mod to HiSlot0 (27) with explicit online=false, then try fitting gun_mod2 into same slot -> SlotAlreadyOccupied
    let mut fit_kw = HashMap::new();
    fit_kw.insert("online".into(), PyRep::Bool(false));
    handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "Add",
        &[PyRep::Integer(gun_mod), PyRep::Integer(ship_id), PyRep::Integer(27)],
        &fit_kw,
    )
    .await
    .unwrap()
    .expect("fit gun_mod offline");
    assert_eq!(
        ctx.db.with_snapshot(|s| s.module_online_states.get(&gun_mod).copied()),
        Some(false)
    );
    assert_eq!(
        call_add(
            &ctx,
            &mut session,
            &[PyRep::Integer(gun_mod2), PyRep::Integer(ship_id), PyRep::Integer(27)],
        )
        .await
        .unwrap_err()
        .code,
        "SlotAlreadyOccupied"
    );

    // 4. Load charge (category 8) into HiSlot0 (27)
    let charge_res = call_add(
        &ctx,
        &mut session,
        &[PyRep::Integer(ammo_id), PyRep::Integer(ship_id), PyRep::Integer(27)],
    )
    .await
    .expect("charge loaded into HiSlot0");
    assert_eq!(charge_res.dict_get("flagID").and_then(|v| v.as_i64()), Some(27));

    // 5. Removing a rig (flag 92 -> Hangar 4) destroys the rig
    let rig_res = call_add(
        &ctx,
        &mut session,
        &[PyRep::Integer(rig_id), PyRep::Integer(station_id), PyRep::Integer(4)],
    )
    .await
    .expect("rig removal returns destroyed=true");
    assert_eq!(rig_res.dict_get("destroyed"), Some(&PyRep::Bool(true)));
    assert!(ctx.db.with_snapshot(|s| !s.items.contains_key(&rig_id)));

    // 6. Unfitting gun_mod in space without Mobile Depot/SMA or with weapons timer -> rejected
    session.station_id = None;
    ctx.db.with_mut_snapshot(|s| {
        if let Some(sh) = s.items.get_mut(&ship_id) {
            sh.location_id = 30_000_142;
        }
    });
    assert_eq!(
        call_add(
            &ctx,
            &mut session,
            &[PyRep::Integer(gun_mod), PyRep::Integer(ship_id), PyRep::Integer(5)],
        )
        .await
        .unwrap_err()
        .code,
        "CannotUnfitInSpace"
    );
    ctx.crimewatch
        .write()
        .unwrap()
        .states
        .entry(char_id)
        .or_default()
        .weapon_timer_until_unix = ctx.now_unix_secs() + 60;
    assert_eq!(
        call_add(
            &ctx,
            &mut session,
            &[PyRep::Integer(gun_mod), PyRep::Integer(ship_id), PyRep::Integer(5)],
        )
        .await
        .unwrap_err()
        .code,
        "CannotRefitWithWeaponsTimer"
    );
    ctx.crimewatch.write().unwrap().states.clear();

    // 7. Re-dock and unfit gun_mod to Hangar -> clears module_online_states, rebuilds fitting & emits load/effect changes
    session.station_id = Some(station_id);
    ctx.db.with_mut_snapshot(|s| {
        if let Some(sh) = s.items.get_mut(&ship_id) {
            sh.location_id = station_id;
        }
    });
    let uid = ctx.db.with_snapshot(|s| s.characters.get(&char_id).map_or(1, |c| c.user_id));
    let _ = ctx.db.acquire_online_lock(uid, 1, Some(char_id), false, ctx.now_unix());
    let _ = ctx.drain_notifications_for_char(char_id);
    call_add(
        &ctx,
        &mut session,
        &[PyRep::Integer(gun_mod), PyRep::Integer(station_id), PyRep::Integer(4)],
    )
    .await
    .expect("unfit gun_mod when docked");
    assert!(ctx.db.with_snapshot(|s| !s.module_online_states.contains_key(&gun_mod)));
    let unfit_fit = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).expect("rebuild after unfit");
    assert_eq!(unfit_fit.ship.get_attribute(eve_sde::attr_ids::CPU_LOAD, &ctx.sde), 0.0);
    assert_eq!(unfit_fit.ship.get_attribute(eve_sde::attr_ids::POWER_LOAD, &ctx.sde), 0.0);
    let unfit_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(unfit_notifs.iter().any(|n| n.event == "OnItemChange"));
    assert!(unfit_notifs.iter().any(|n| n.event == "OnGodmaShipEffect"));
    assert!(
        unfit_notifs.iter().any(|n| n.event == "OnModuleAttributeChanges"),
        "expected OnModuleAttributeChanges after unfit from ship to hangar"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invbroker_add_move_auth_quantum_core_escape_bay_and_stack_merge() {
    let (ctx, mut session, char_id, corp_id, station_id, ship_id) = setup_inv_ctx();
    let kw = HashMap::new();

    // 1. Moving active ship into corp hangar division -> CannotMoveActiveShip
    assert_eq!(
        call_add(
            &ctx,
            &mut session,
            &[PyRep::Integer(ship_id), PyRep::Integer(station_id), PyRep::Integer(116)],
        )
        .await
        .unwrap_err()
        .code,
        "CannotMoveActiveShip"
    );

    // 2. Version mismatch & courier_cargo restriction
    let item_a = 96_600_401i64;
    let item_b = 96_600_402i64;
    let courier_id = 96_600_403i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            item_a,
            mk_item(item_a, 34, char_id, station_id, InventoryFlag::Hangar, 100, false),
        );
        snap.items.insert(
            item_b,
            mk_item(item_b, 34, char_id, ship_id, InventoryFlag::Cargo, 50, false),
        );
        snap.items.insert(
            courier_id,
            mk_item(courier_id, 34, char_id, station_id, InventoryFlag::Hangar, 10, false),
        );
        snap.item_custom_names
            .insert(courier_id, "courier_cargo:9001".into());
    });

    let mut ver_kw = HashMap::new();
    ver_kw.insert("expected_version".into(), PyRep::Integer(99));
    assert_eq!(
        handle(
            &ctx,
            &mut session,
            None,
            "invbroker",
            "Add",
            &[PyRep::Integer(item_a), PyRep::Integer(ship_id), PyRep::Integer(5)],
            &ver_kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "ItemVersionMismatch"
    );

    assert_eq!(
        call_add(
            &ctx,
            &mut session,
            &[PyRep::Integer(courier_id), PyRep::Integer(station_id), PyRep::Integer(116)],
        )
        .await
        .unwrap_err()
        .code,
        "CannotDeliverCourierCargo"
    );

    // 3. Moving item_a into ship Cargo merges with existing item_b (100 + 50 = 150)
    let merged = call_add(
        &ctx,
        &mut session,
        &[PyRep::Integer(item_a), PyRep::Integer(ship_id), PyRep::Integer(5)],
    )
    .await
    .expect("stack merge in ship cargo");
    assert_eq!(merged.dict_get("itemID").and_then(|v| v.as_i64()), Some(item_b));
    assert_eq!(merged.dict_get("quantity").and_then(|v| v.as_i64()), Some(150));

    // 4. Battleship Frigate Escape Bay (flag 177)
    let bs_id = 96_600_410i64;
    let pkg_frig = 96_600_411i64;
    let dirty_frig = 96_600_412i64;
    let dirty_cargo = 96_600_413i64;
    let clean_frig1 = 96_600_414i64;
    let clean_frig2 = 96_600_415i64;
    ctx.db.with_mut_snapshot(|snap| {
        for (iid, tid, loc, flag, qty, sing) in [
            (bs_id, 642, station_id, InventoryFlag::Hangar, 1, true),
            (pkg_frig, 587, station_id, InventoryFlag::Hangar, 1, false),
            (dirty_frig, 587, station_id, InventoryFlag::Hangar, 1, true),
            (dirty_cargo, 34, dirty_frig, InventoryFlag::Cargo, 1, false),
            (clean_frig1, 587, station_id, InventoryFlag::Hangar, 1, true),
            (clean_frig2, 587, station_id, InventoryFlag::Hangar, 1, true),
        ] {
            snap.items.insert(iid, mk_item(iid, tid, char_id, loc, flag, qty, sing));
        }
    });
    for (fid, exp_err) in [(pkg_frig, "ShipMustBeAssembled"), (dirty_frig, "ShipHasItemsInCargo")] {
        assert_eq!(
            call_add(&ctx, &mut session, &[PyRep::Integer(fid), PyRep::Integer(bs_id), PyRep::Integer(177)])
                .await
                .unwrap_err()
                .code,
            exp_err
        );
    }
    call_add(&ctx, &mut session, &[PyRep::Integer(clean_frig1), PyRep::Integer(bs_id), PyRep::Integer(177)])
        .await
        .expect("first assembled frigate fits in escape bay");
    assert_eq!(
        call_add(&ctx, &mut session, &[PyRep::Integer(clean_frig2), PyRep::Integer(bs_id), PyRep::Integer(177)])
            .await
            .unwrap_err()
            .code,
        "CapacityExceeded"
    );

    // 5. Upwell Structure Quantum Core deposit & removal lock
    let struct_id = 1_000_000_999_001i64;
    let core_id = 96_600_420i64;
    let wrong_core_id = 96_600_421i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35_832, // Astrahus (core 56201)
                owner_corp_id: corp_id,
                solar_system_id: 30_000_142,
                name: "Test Astrahus".into(),
                state: "HullVulnerable".into(),
                quantum_core_installed: false,
                fuel_blocks: 100,
                ..Default::default()
            },
        );
        if let Some(c) = snap.characters.get_mut(&char_id) {
            c.station_id = None;
            c.structure_id = Some(struct_id);
        }
        snap.items.insert(
            core_id,
            mk_item(core_id, 56_201, char_id, struct_id, InventoryFlag::Hangar, 1, true),
        );
        snap.items.insert(
            wrong_core_id,
            mk_item(wrong_core_id, 34, char_id, struct_id, InventoryFlag::Hangar, 1, true),
        );
    });
    session.station_id = None;
    session.structure_id = Some(struct_id);

    assert_eq!(
        call_add(&ctx, &mut session, &[PyRep::Integer(core_id), PyRep::Integer(struct_id), PyRep::Integer(180)])
            .await
            .unwrap_err()
            .code,
        "CorpRoleDenied"
    );
    session.corp_role = corp_roles::ROLE_DIRECTOR;
    assert_eq!(
        call_add(&ctx, &mut session, &[PyRep::Integer(core_id), PyRep::Integer(struct_id), PyRep::Integer(180)])
            .await
            .unwrap_err()
            .code,
        "CorpRoleDenied"
    );
    ctx.db.with_mut_snapshot(|s| {
        if let Some(c) = s.corporations.get_mut(&corp_id) {
            c.member_roles.insert(char_id, corp_roles::ROLE_DIRECTOR);
        }
    });

    assert_eq!(
        call_add(&ctx, &mut session, &[PyRep::Integer(wrong_core_id), PyRep::Integer(struct_id), PyRep::Integer(180)])
            .await
            .unwrap_err()
            .code,
        "InvalidItemType"
    );

    call_add(&ctx, &mut session, &[PyRep::Integer(core_id), PyRep::Integer(struct_id), PyRep::Integer(180)])
        .await
        .expect("quantum core installed");
    assert_eq!(
        call_add(&ctx, &mut session, &[PyRep::Integer(core_id), PyRep::Integer(struct_id), PyRep::Integer(4)])
            .await
            .unwrap_err()
            .code,
        "ItemLocked"
    );

    ctx.db.with_mut_snapshot(|snap| {
        set_ship_access_config_snap(snap, bs_id, &ShipAccessConfig::default(), 0).unwrap();
    });
    assert!(handle(&ctx, &mut session, None, "", "", &[], &kw).await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invbroker_add_splits_starter_and_cargo_stacked_modules_when_qty_one() {
    let ctx = ServerContext::with_sde_and_repository(
        super::shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    let char_id = 90_000_001i64;
    let station_id = 60_003_760i64;
    let ship_id = 100_000_001i64;
    let starter_mod_id = 100_000_004i64;

    // 1. Verify #1551 seed invariant: starter Overdrive Injector System II stack (qty 2) is non-singleton
    ctx.db.with_snapshot(|snap| {
        let item = &snap.items[&starter_mod_id];
        assert_eq!(item.type_id, 1236);
        assert_eq!(item.quantity, 2);
        assert!(
            !item.singleton,
            "starter stacked module 100_000_004 must be non-singleton"
        );
    });

    ctx.db
        .acquire_online_lock(1, 96_601, Some(char_id), true, ctx.now_unix())
        .expect("char online");
    let _ = ctx.drain_notifications_for_char(char_id);

    let mut session = SessionState::default();
    session.session_id = 96_601;
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.corporation_id = Some(1_000_170);
    session.station_id = Some(station_id);
    session.solar_system_id = Some(30_000_142);
    session.ship_id = Some(ship_id);

    let ship_bound = BoundObjectEntry {
        bound_id: 1,
        session_id: 96_601,
        user_id: 1,
        character_id: char_id,
        service: "invbroker".into(),
        object_id: ship_id,
        oid_str: format!("N=888444:{ship_id}"),
        ref_id: 1,
        is_simulated_stub: false,
    };

    // 2. Exact V24 TryFit wire payload from station hangar: shipInv.Add(item_id, station_id, qty=1, flag=LoSlot0)
    let mut fit1_kw = HashMap::new();
    fit1_kw.insert("flag".into(), PyRep::Integer(InventoryFlag::LoSlot0 as i64));
    fit1_kw.insert("qty".into(), PyRep::Integer(1));
    fit1_kw.insert("machoVersion".into(), PyRep::Integer(1));
    let fit1_rep = handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(starter_mod_id), PyRep::Integer(station_id)],
        &fit1_kw,
    )
    .await
    .unwrap()
    .expect("fitting stacked starter module with qty=1 must split 1 unit into LoSlot0");
    let fitted1_id = fit1_rep
        .dict_get("itemID")
        .and_then(PyRep::as_i64)
        .expect("itemID");
    assert_ne!(fitted1_id, starter_mod_id);
    ctx.db.with_snapshot(|snap| {
        let fitted = &snap.items[&fitted1_id];
        assert_eq!(fitted.location_id, ship_id);
        assert_eq!(fitted.flag, InventoryFlag::LoSlot0);
        assert_eq!(fitted.quantity, 1);
        assert!(fitted.singleton);
        let rem = &snap.items[&starter_mod_id];
        assert_eq!(rem.location_id, station_id);
        assert_eq!(rem.flag, InventoryFlag::Hangar);
        assert_eq!(rem.quantity, 1);
        assert!(!rem.singleton);
    });
    let notifs1 = ctx.drain_notifications_for_char(char_id);
    assert!(notifs1.iter().any(|n| n.event == "OnModuleFitted"));
    assert!(notifs1.iter().any(|n| {
        n.event == "OnItemChange"
            && n.args
                .first()
                .and_then(|r| r.dict_get("itemID"))
                .and_then(PyRep::as_i64)
                == Some(starter_mod_id)
            && n.args
                .first()
                .and_then(|r| r.dict_get("quantity"))
                .and_then(PyRep::as_i64)
                == Some(1)
    }));
    assert!(notifs1.iter().any(|n| {
        n.event == "OnItemChange"
            && n.args
                .first()
                .and_then(|r| r.dict_get("itemID"))
                .and_then(PyRep::as_i64)
                == Some(fitted1_id)
            && n.args
                .first()
                .and_then(|r| r.dict_get("flagID"))
                .and_then(PyRep::as_i64)
                == Some(InventoryFlag::LoSlot0 as i64)
    }));

    // 3. Fit the remaining 1 unit of starter_mod_id into LoSlot1 with qty=1
    let mut fit2_kw = HashMap::new();
    fit2_kw.insert("flag".into(), PyRep::Integer(InventoryFlag::LoSlot1 as i64));
    fit2_kw.insert("qty".into(), PyRep::Integer(1));
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(starter_mod_id), PyRep::Integer(station_id)],
        &fit2_kw,
    )
    .await
    .unwrap()
    .expect("fitting remaining 1 unit from starter stack must succeed");
    ctx.db.with_snapshot(|snap| {
        let fitted2 = &snap.items[&starter_mod_id];
        assert_eq!(fitted2.location_id, ship_id);
        assert_eq!(fitted2.flag, InventoryFlag::LoSlot1);
        assert_eq!(fitted2.quantity, 1);
        assert!(fitted2.singleton);
    });

    // 4. Fitting from a Ship Cargo stack with explicit qty=2 rejects; qty=1 splits & MultiAdd flagAutoFit splits
    let cargo_stack_id = 96_600_501i64;
    let hangar_stack_id = 96_600_502i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            cargo_stack_id,
            mk_item(cargo_stack_id, 484, char_id, ship_id, InventoryFlag::Cargo, 2, false),
        );
        snap.items.insert(
            hangar_stack_id,
            mk_item(hangar_stack_id, 484, char_id, station_id, InventoryFlag::Hangar, 2, false),
        );
    });

    let mut bad_qty_kw = HashMap::new();
    bad_qty_kw.insert("flag".into(), PyRep::Integer(InventoryFlag::HiSlot1 as i64));
    bad_qty_kw.insert("qty".into(), PyRep::Integer(2));
    assert_eq!(
        handle(
            &ctx,
            &mut session,
            Some(&ship_bound),
            "invbroker",
            "Add",
            &[PyRep::Integer(cargo_stack_id), PyRep::Integer(ship_id)],
            &bad_qty_kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "CannotFitStackedModule"
    );

    let mut cargo_fit_kw = HashMap::new();
    cargo_fit_kw.insert("flag".into(), PyRep::Integer(InventoryFlag::HiSlot1 as i64));
    cargo_fit_kw.insert("qty".into(), PyRep::Integer(1));
    let cargo_fit_rep = handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(cargo_stack_id), PyRep::Integer(ship_id)],
        &cargo_fit_kw,
    )
    .await
    .unwrap()
    .expect("fitting stacked module from ship cargo with qty=1 must split 1 unit");
    let cargo_fitted_id = cargo_fit_rep
        .dict_get("itemID")
        .and_then(PyRep::as_i64)
        .expect("cargo split itemID");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&cargo_fitted_id].flag, InventoryFlag::HiSlot1);
        assert!(snap.items[&cargo_fitted_id].singleton);
        assert_eq!(snap.items[&cargo_stack_id].flag, InventoryFlag::Cargo);
        assert_eq!(snap.items[&cargo_stack_id].quantity, 1);
    });

    let mut multi_kw = HashMap::new();
    multi_kw.insert("flag".into(), PyRep::Integer(0));
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "MultiAdd",
        &[
            PyRep::List(vec![PyRep::Integer(hangar_stack_id)]),
            PyRep::Integer(station_id),
        ],
        &multi_kw,
    )
    .await
    .unwrap()
    .expect("MultiAdd flagAutoFit on stacked module splits 1 unit");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&hangar_stack_id].flag, InventoryFlag::Hangar);
        assert_eq!(snap.items[&hangar_stack_id].quantity, 1);
        assert!(snap.items.values().any(|it| {
            it.location_id == ship_id
                && it.flag == InventoryFlag::HiSlot2
                && it.type_id == 484
                && it.singleton
                && it.quantity == 1
        }));
    });
}
