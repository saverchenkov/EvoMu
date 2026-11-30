//! Unit tests for `fitting_module_online` (`#1500`: `ECO-89`, `ECO-90`, `ECO-91`).

#![forbid(unsafe_code)]

use super::*;
use crate::router::ServerContext;
use eve_db::clock::VirtualServerClock;
use eve_db::{InventoryFlag, InventoryItemRecord, TrainedSkillRecord, WorldRepository};
use eve_dogma::{FittedModule, ModuleState, ShipFittingEngine};
use eve_machonet::SessionState;
use eve_proto::{ClientError, PyRep, RejectionFacts, UserErrorKey};
use eve_sde::{attr_ids, SdeRegistry};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn setup_test_ctx() -> (ServerContext, i64, u32, i64, i64) {
    let mut sde = (*shared_sde()).clone();
    // Ensure a test charge type (category 8) and light low-slot module exist cleanly.
    let mut mod_t = sde.types.get(&440).expect("seed module 440").clone();
    mod_t.type_id = 996_440;
    mod_t.category_id = 7;
    mod_t.group_id = 53;
    mod_t.name = "Test 5MN Microwarpdrive".into();
    mod_t.default_attributes.clear();
    mod_t.default_attributes.insert(attr_ids::CPU, 5.0);
    mod_t.default_attributes.insert(attr_ids::POWER, 5.0);
    mod_t.effect_ids = vec![13, 16];
    sde.types.insert(996_440, mod_t);

    let mut charge_t = sde.types.get(&440).expect("seed module 440").clone();
    charge_t.type_id = 996_800;
    charge_t.category_id = 8;
    charge_t.group_id = 83;
    charge_t.name = "Test Charge".into();
    charge_t.default_attributes.clear();
    charge_t.effect_ids = vec![];
    sde.types.insert(996_800, charge_t);

    let base_unix = 1_775_600_000_u64;
    let db = Arc::new(WorldRepository::with_demo_seed());
    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    let station_id = 60_003_760_i64;
    let ship_id = 100_000_001_i64;
    db.acquire_online_lock(1, 701, Some(char_id), true, base_unix)
        .expect("online lock");
    let ctx = ServerContext::with_sde_and_repository(Arc::new(sde), db);
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(base_unix)));

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(station_id);
            ch.structure_id = None;
            ch.solar_system_id = sys_id;
            ch.active_ship_id = ship_id;
        }
        if let Some(sh) = snap.items.get_mut(&ship_id) {
            sh.location_id = station_id;
            sh.flag = InventoryFlag::Hangar;
        }
        snap.skills.entry(char_id).or_default().insert(
            3454,
            TrainedSkillRecord {
                type_id: 3454,
                level: 3,
                skill_points: 24_000.0,
            },
        );
    });

    (ctx, char_id, sys_id, station_id, ship_id)
}

fn docked_session(char_id: i64, sys_id: u32, station_id: i64, ship_id: Option<i64>) -> SessionState {
    SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        corporation_id: Some(1_000_170),
        solar_system_id: Some(sys_id),
        station_id: Some(station_id),
        structure_id: None,
        ship_id,
        ..Default::default()
    }
}

fn fitted_item(item_id: i64, type_id: u32, owner_id: i64, location_id: i64, flag: InventoryFlag, quantity: i32) -> InventoryItemRecord {
    InventoryItemRecord {
        item_id,
        type_id,
        owner_id,
        location_id,
        flag,
        quantity,
        singleton: quantity == 1,
        ..Default::default()
    }
}

#[tokio::test]
async fn eco_89_one_arg_call_forms_resolve_active_ship_and_enforce_guards() {
    let (ctx, char_id, sys_id, station_id, ship_id) = setup_test_ctx();
    let mod_id = 960_100_001_i64;
    let foreign_char_id = 90_000_002_i64;
    let foreign_ship_id = 100_000_002_i64;
    let foreign_mod_id = 960_100_002_i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.items
            .insert(mod_id, fitted_item(mod_id, 996_440, char_id, ship_id, InventoryFlag::MedSlot0, 1));
        snap.module_online_states.insert(mod_id, false);
        snap.items.insert(
            foreign_mod_id,
            fitted_item(foreign_mod_id, 996_440, foreign_char_id, foreign_ship_id, InventoryFlag::MedSlot0, 1),
        );
    });
    ctx.invalidate_ship_fitting(ship_id);

    // 1. 1-arg `[module_id]` with `session.ship_id == Some(ship_id)` succeeds on SetModuleOnline and TakeModuleOffline.
    let mut sess = docked_session(char_id, sys_id, station_id, Some(ship_id));
    let on_rep = handle_dogma_set_module_online(&ctx, &mut sess, &[PyRep::Integer(mod_id)])
        .await
        .expect("1-arg SetModuleOnline([mod_id]) must resolve ship_id from session/DB");
    assert_eq!(on_rep.dict_get("online"), Some(&PyRep::Bool(true)));
    assert_eq!(on_rep.dict_get("moduleID"), Some(&PyRep::Integer(mod_id)));
    assert_eq!(
        ctx.db.with_snapshot(|s| s.module_online_states.get(&mod_id).copied()),
        Some(true)
    );

    let off_rep = handle_dogma_take_module_offline(&ctx, &mut sess, &[PyRep::Integer(mod_id)])
        .await
        .expect("1-arg TakeModuleOffline([mod_id]) must resolve ship_id");
    assert_eq!(off_rep.dict_get("online"), Some(&PyRep::Bool(false)));
    assert_eq!(
        ctx.db.with_snapshot(|s| s.module_online_states.get(&mod_id).copied()),
        Some(false)
    );

    // 2. `[module_id, "online"]` and `[None, module_id]` with `session.ship_id == None` resolve DB active_ship_id.
    let mut no_ship_sess = docked_session(char_id, sys_id, station_id, None);
    let on_online_str = handle_dogma_set_module_online(
        &ctx,
        &mut no_ship_sess,
        &[PyRep::Integer(mod_id), PyRep::String("online".into())],
    )
    .await
    .expect("[mod_id, \"online\"] must use DB active_ship_id when session.ship_id is None");
    assert_eq!(on_online_str.dict_get("online"), Some(&PyRep::Bool(true)));

    let off_none_ship = handle_dogma_take_module_offline(
        &ctx,
        &mut no_ship_sess,
        &[PyRep::None, PyRep::Integer(mod_id)],
    )
    .await
    .expect("[None, mod_id] must use DB active_ship_id");
    assert_eq!(off_none_ship.dict_get("online"), Some(&PyRep::Bool(false)));

    // 3. 1-arg foreign module `[foreign_mod_id, "online"]` rejects with FittingValidationFailed without leaking SDE type_id/name.
    let err = handle_dogma_set_module_online(
        &ctx,
        &mut sess,
        &[PyRep::Integer(foreign_mod_id), PyRep::String("online".into())],
    )
    .await
    .expect_err("foreign module 1-arg call must fail");
    assert_eq!(err.code, "FittingValidationFailed");
    assert!(matches!(
        err.rejection_facts(),
        Some(RejectionFacts::FittingValidationFailed {
            ship_id: Some(sid),
            item_id: Some(iid),
            module_type_id: None,
            ..
        }) if *sid == ship_id && *iid == foreign_mod_id
    ));
    if let Some(ClientError::Rejected { key, args, .. }) = err.client_error.as_deref() {
        assert_eq!(*key, UserErrorKey::ModuleFitFailed);
        assert!(args.iter().any(|(k, v)| k == "moduleName" && v == &PyRep::String("Module".into())));
    } else {
        panic!("expected Rejected ClientError");
    }

    // 4. 1-arg call when character has no active ship (`active_ship_id == 0` and `session.ship_id == None`) fails cleanly.
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().active_ship_id = 0;
    });
    let no_active_err = handle_dogma_set_module_online(&ctx, &mut no_ship_sess, &[PyRep::Integer(mod_id)])
        .await
        .expect_err("character with active_ship_id=0 must fail");
    assert_eq!(no_active_err.code, "NotActiveShip");
}

#[tokio::test]
async fn eco_90_enforces_active_ship_and_location_consistency() {
    let (ctx, char_id, sys_id, station_id, ship_id) = setup_test_ctx();
    let other_station_id = 60_003_761_i64;
    let other_sys_id = 30_000_144_u32;
    let struct_id = 1_030_000_001_i64;
    let inactive_ship_id = 100_090_001_i64;
    let smb_ship_id = 100_090_002_i64;
    let active_mod_id = 960_200_001_i64;
    let inactive_mod_id = 960_200_002_i64;
    let smb_mod_id = 960_200_003_i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            active_mod_id,
            fitted_item(active_mod_id, 996_440, char_id, ship_id, InventoryFlag::MedSlot0, 1),
        );
        snap.module_online_states.insert(active_mod_id, true);

        snap.items.insert(
            inactive_ship_id,
            fitted_item(inactive_ship_id, 587, char_id, station_id, InventoryFlag::Hangar, 1),
        );
        snap.items.insert(
            inactive_mod_id,
            fitted_item(inactive_mod_id, 996_440, char_id, inactive_ship_id, InventoryFlag::MedSlot0, 1),
        );
        snap.module_online_states.insert(inactive_mod_id, false);

        snap.items.insert(
            smb_ship_id,
            fitted_item(smb_ship_id, 587, char_id, ship_id, InventoryFlag::ShipHangar, 1),
        );
        snap.items.insert(
            smb_mod_id,
            fitted_item(smb_mod_id, 996_440, char_id, smb_ship_id, InventoryFlag::MedSlot0, 1),
        );
    });
    ctx.invalidate_ship_fitting(ship_id);
    ctx.invalidate_ship_fitting(inactive_ship_id);

    let mut sess = docked_session(char_id, sys_id, station_id, Some(ship_id));

    // 1. Owned non-active ship at same station rejects NotActiveShip on both online & offline.
    for method_call in [
        handle_dogma_set_module_online(&ctx, &mut sess, &[PyRep::Integer(inactive_ship_id), PyRep::Integer(inactive_mod_id)]).await,
        handle_dogma_take_module_offline(&ctx, &mut sess, &[PyRep::Integer(inactive_ship_id), PyRep::Integer(inactive_mod_id)]).await,
    ] {
        assert_eq!(method_call.unwrap_err().code, "NotActiveShip");
    }
    assert_eq!(
        ctx.db.with_snapshot(|s| s.module_online_states.get(&inactive_mod_id).copied()),
        Some(false)
    );

    // 2. Stale session.ship_id != DB active_ship_id fails with NotActiveShip.
    let mut stale_ship_sess = docked_session(char_id, sys_id, station_id, Some(inactive_ship_id));
    assert_eq!(
        handle_dogma_set_module_online(
            &ctx,
            &mut stale_ship_sess,
            &[PyRep::Integer(ship_id), PyRep::Integer(active_mod_id)],
        )
        .await
        .unwrap_err()
        .code,
        "NotActiveShip"
    );

    // 3. Ship stored in ShipHangar/SMB (even if DB active_ship_id pointed there) rejects ShipOwnershipViolation.
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().active_ship_id = smb_ship_id;
    });
    let mut smb_sess = docked_session(char_id, sys_id, station_id, Some(smb_ship_id));
    assert_eq!(
        handle_dogma_set_module_online(&ctx, &mut smb_sess, &[PyRep::Integer(smb_ship_id), PyRep::Integer(smb_mod_id)])
            .await
            .unwrap_err()
            .code,
        "ShipOwnershipViolation"
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().active_ship_id = ship_id;
    });

    // 4. Cross-location: character docked at `station_id`, ship sitting in `other_station_id` or in space -> InvalidLocation.
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.get_mut(&ship_id).unwrap().location_id = other_station_id;
    });
    assert_eq!(
        handle_dogma_take_module_offline(&ctx, &mut sess, &[PyRep::Integer(ship_id), PyRep::Integer(active_mod_id)])
            .await
            .unwrap_err()
            .code,
        "InvalidLocation"
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.get_mut(&ship_id).unwrap().location_id = i64::from(sys_id);
        snap.items.get_mut(&ship_id).unwrap().flag = InventoryFlag::None;
    });
    assert_eq!(
        handle_dogma_set_module_online(&ctx, &mut sess, &[PyRep::Integer(ship_id), PyRep::Integer(active_mod_id)])
            .await
            .unwrap_err()
            .code,
        "InvalidLocation"
    );

    // 5. Undocked character in `sys_id`, ship sitting in `other_sys_id` OR session claiming `other_sys_id` -> InvalidLocation.
    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.station_id = None;
        ch.structure_id = None;
        ch.solar_system_id = sys_id;
        snap.items.get_mut(&ship_id).unwrap().location_id = i64::from(other_sys_id);
    });
    sess.station_id = None;
    assert_eq!(
        handle_dogma_take_module_offline(&ctx, &mut sess, &[PyRep::Integer(ship_id), PyRep::Integer(active_mod_id)])
            .await
            .unwrap_err()
            .code,
        "InvalidLocation"
    );

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.get_mut(&ship_id).unwrap().location_id = i64::from(sys_id);
    });
    sess.solar_system_id = Some(other_sys_id);
    assert_eq!(
        handle_dogma_take_module_offline(&ctx, &mut sess, &[PyRep::Integer(ship_id), PyRep::Integer(active_mod_id)])
            .await
            .unwrap_err()
            .code,
        "InvalidLocation"
    );

    // 6. Synced structure dock succeeds cleanly.
    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.solar_system_id = sys_id;
        ch.structure_id = Some(struct_id);
        let sh = snap.items.get_mut(&ship_id).unwrap();
        sh.location_id = struct_id;
        sh.flag = InventoryFlag::Hangar;
    });
    sess.solar_system_id = Some(sys_id);
    sess.structure_id = Some(struct_id);
    let off_ok = handle_dogma_take_module_offline(&ctx, &mut sess, &[PyRep::Integer(ship_id), PyRep::Integer(active_mod_id)])
        .await
        .expect("consistent structure-docked ship must offline cleanly");
    assert_eq!(off_ok.dict_get("online"), Some(&PyRep::Bool(false)));
}

#[tokio::test]
async fn eco_91_mandatory_db_fitted_checks_block_stale_fit_cargo_stacked_charge_and_commit_race() {
    let (ctx, char_id, sys_id, station_id, ship_id) = setup_test_ctx();
    let other_ship_id = 100_091_001_i64;
    let cargo_mod_id = 960_300_001_i64;
    let hangar_mod_id = 960_300_002_i64;
    let other_ship_mod_id = 960_300_003_i64;
    let stacked_mod_id = 960_300_004_i64;
    let charge_in_slot_id = 960_300_005_i64;
    let absent_mod_id = 960_300_099_i64;
    let valid_mod_id = 960_300_006_i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            other_ship_id,
            fitted_item(other_ship_id, 587, char_id, station_id, InventoryFlag::Hangar, 1),
        );
        snap.items.insert(
            cargo_mod_id,
            fitted_item(cargo_mod_id, 996_440, char_id, ship_id, InventoryFlag::Cargo, 1),
        );
        snap.items.insert(
            hangar_mod_id,
            fitted_item(hangar_mod_id, 996_440, char_id, station_id, InventoryFlag::Hangar, 1),
        );
        snap.items.insert(
            other_ship_mod_id,
            fitted_item(other_ship_mod_id, 996_440, char_id, other_ship_id, InventoryFlag::MedSlot0, 1),
        );
        snap.items.insert(
            stacked_mod_id,
            fitted_item(stacked_mod_id, 996_440, char_id, ship_id, InventoryFlag::MedSlot0, 2),
        );
        snap.items.insert(
            charge_in_slot_id,
            fitted_item(charge_in_slot_id, 996_800, char_id, ship_id, InventoryFlag::HiSlot0, 1),
        );
        snap.items.insert(
            valid_mod_id,
            fitted_item(valid_mod_id, 996_440, char_id, ship_id, InventoryFlag::MedSlot1, 1),
        );
        snap.module_online_states.insert(valid_mod_id, true);
        snap.module_active_states.insert(valid_mod_id);
        snap.module_active_charges.insert(valid_mod_id, 996_800);
    });

    // Poison cached ShipFittingEngine with every non-fitted/invalid item.
    let mut poisoned_fit = ShipFittingEngine::from_sde(ship_id, 587, &ctx.sde);
    poisoned_fit.set_character_skills(HashMap::from([(3454, 3)]));
    for (iid, tid, flag, state) in [
        (cargo_mod_id, 996_440, InventoryFlag::MedSlot0 as u16, ModuleState::Offline),
        (hangar_mod_id, 996_440, InventoryFlag::MedSlot0 as u16, ModuleState::Offline),
        (other_ship_mod_id, 996_440, InventoryFlag::MedSlot0 as u16, ModuleState::Offline),
        (stacked_mod_id, 996_440, InventoryFlag::MedSlot0 as u16, ModuleState::Offline),
        (charge_in_slot_id, 996_800, InventoryFlag::HiSlot0 as u16, ModuleState::Offline),
        (absent_mod_id, 996_440, InventoryFlag::MedSlot2 as u16, ModuleState::Offline),
        (valid_mod_id, 996_440, InventoryFlag::MedSlot1 as u16, ModuleState::Online),
    ] {
        poisoned_fit.modules.insert(
            iid,
            FittedModule {
                item_id: iid,
                type_id: tid,
                flag_id: flag,
                state,
                charge_type_id: None,
                charge_quantity: 0,
                damage_hp: 0.0,
                max_hp: 40.0,
                dynamic_attribute_overrides: HashMap::new(),
            },
        );
    }
    let mut sess = docked_session(char_id, sys_id, station_id, Some(ship_id));

    for bad_mod in [
        cargo_mod_id,
        hangar_mod_id,
        other_ship_mod_id,
        stacked_mod_id,
        charge_in_slot_id,
        absent_mod_id,
    ] {
        ctx.store_ship_fitting(ship_id, poisoned_fit.clone());
        let on_err = handle_dogma_set_module_online(
            &ctx,
            &mut sess,
            &[PyRep::Integer(ship_id), PyRep::Integer(bad_mod)],
        )
        .await
        .expect_err("non-fitted / stacked / charge / absent item must fail SetModuleOnline");
        assert_eq!(on_err.code, "FittingValidationFailed");

        let off_err = handle_dogma_take_module_offline(
            &ctx,
            &mut sess,
            &[PyRep::Integer(ship_id), PyRep::Integer(bad_mod)],
        )
        .await
        .expect_err("non-fitted / stacked / charge / absent item must fail TakeModuleOffline");
        assert_eq!(off_err.code, "FittingValidationFailed");
        assert_eq!(
            ctx.db.with_snapshot(|s| s.module_online_states.get(&bad_mod).copied()),
            None,
            "failed check must not write module_online_states for {bad_mod}"
        );
    }

    // Commit-time revalidation inside `commit_dogma_take_module_offline`: moving the module to Cargo
    // between prepare and commit must abort cleanly without mutating DB state.
    ctx.store_ship_fitting(ship_id, poisoned_fit.clone());
    let prepared = prepare_dogma_take_module_offline(&ctx, &sess, char_id, ship_id, valid_mod_id)
        .await
        .expect("prepare valid module");
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.get_mut(&valid_mod_id).unwrap().flag = InventoryFlag::Cargo;
    });
    let commit_err = commit_dogma_take_module_offline(&ctx, &sess, char_id, ship_id, valid_mod_id, prepared)
        .await
        .expect_err("commit must reject module unfitted concurrently");
    assert_eq!(commit_err.code, "FittingValidationFailed");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.module_online_states.get(&valid_mod_id), Some(&true));
        assert!(snap.module_active_states.contains(&valid_mod_id));
        assert!(snap.module_active_charges.contains_key(&valid_mod_id));
    });

    // Restoring fitted slot lets prepare+commit succeed and clears online, active, and charge states
    // without touching any non-fitted, other-ship, stacked, charge, or absent IDs in cached fit or DB.
    let poisoned_ids = [
        cargo_mod_id,
        hangar_mod_id,
        other_ship_mod_id,
        stacked_mod_id,
        charge_in_slot_id,
        absent_mod_id,
    ];
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.get_mut(&valid_mod_id).unwrap().flag = InventoryFlag::MedSlot1;
        for &bad_mod in &poisoned_ids {
            snap.module_online_states.insert(bad_mod, true);
            snap.module_active_states.insert(bad_mod);
            snap.module_active_charges.insert(bad_mod, 996_800);
        }
    });
    ctx.store_ship_fitting(ship_id, poisoned_fit.clone());
    handle_dogma_take_module_offline(&ctx, &mut sess, &[PyRep::Integer(ship_id), PyRep::Integer(valid_mod_id)])
        .await
        .expect("restored fitted module must offline cleanly");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.module_online_states.get(&valid_mod_id), Some(&false));
        assert!(!snap.module_active_states.contains(&valid_mod_id));
        assert!(!snap.module_active_charges.contains_key(&valid_mod_id));
        for &bad_mod in &poisoned_ids {
            assert_eq!(
                snap.module_online_states.get(&bad_mod),
                Some(&true),
                "offlining {valid_mod_id} must preserve module_online_states for {bad_mod}"
            );
            assert!(
                snap.module_active_states.contains(&bad_mod),
                "offlining {valid_mod_id} must preserve module_active_states for {bad_mod}"
            );
            assert_eq!(
                snap.module_active_charges.get(&bad_mod),
                Some(&996_800),
                "offlining {valid_mod_id} must preserve module_active_charges for {bad_mod}"
            );
        }
    });

    // Direct commit-time check: even if `offline_mod_ids` carries unvalidated IDs, commit skips them.
    ctx.db.with_mut_snapshot(|snap| {
        snap.module_online_states.insert(valid_mod_id, true);
        snap.module_active_states.insert(valid_mod_id);
        snap.module_active_charges.insert(valid_mod_id, 996_800);
    });
    ctx.store_ship_fitting(ship_id, poisoned_fit);
    let mut forged_prepared = prepare_dogma_take_module_offline(&ctx, &sess, char_id, ship_id, valid_mod_id)
        .await
        .expect("prepare valid module for commit-time secondary filter check");
    forged_prepared.offline_mod_ids.extend(poisoned_ids);
    commit_dogma_take_module_offline(&ctx, &sess, char_id, ship_id, valid_mod_id, forged_prepared)
        .await
        .expect("commit with valid primary module must succeed while skipping invalid secondary IDs");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.module_online_states.get(&valid_mod_id), Some(&false));
        assert!(!snap.module_active_states.contains(&valid_mod_id));
        assert!(!snap.module_active_charges.contains_key(&valid_mod_id));
        for &bad_mod in &poisoned_ids {
            assert_eq!(
                snap.module_online_states.get(&bad_mod),
                Some(&true),
                "commit secondary validation must preserve module_online_states for {bad_mod}"
            );
            assert!(
                snap.module_active_states.contains(&bad_mod),
                "commit secondary validation must preserve module_active_states for {bad_mod}"
            );
            assert_eq!(
                snap.module_active_charges.get(&bad_mod),
                Some(&996_800),
                "commit secondary validation must preserve module_active_charges for {bad_mod}"
            );
        }
    });
}
