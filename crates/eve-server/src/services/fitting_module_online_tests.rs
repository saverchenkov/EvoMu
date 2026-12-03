//! Unit tests for `fitting_module_online` (`#1500`: `ECO-89`, `ECO-90`, `ECO-91`).

#![forbid(unsafe_code)]

use super::*;
use crate::router::ServerContext;
use eve_db::clock::VirtualServerClock;
use eve_db::{
    InventoryFlag, InventoryItemRecord, SavedFittingRecord, TrainedSkillRecord, WorldRepository,
};
use eve_dogma::{FittedModule, ModuleState, ShipFittingEngine};
use eve_machonet::SessionState;
use eve_proto::{ClientError, PyRep, RejectionFacts, UserErrorKey};
use eve_sde::{attr_ids, DogmaEffectType, EffectModifierSpec, SdeRegistry};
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
    sde.types.insert(996_440, mod_t.clone());

    sde.effects.insert(
        19_641,
        DogmaEffectType {
            effect_id: 19_641,
            name: "testArmorHpRigSubBonus".into(),
            effect_category: 0,
            is_offensive: false,
            is_assistance: false,
            is_warp_safe: false,
            disallow_auto_repeat: false,
            electronic_chance: false,
            propulsion_chance: false,
            range_chance: false,
            guid: None,
            published: true,
            modifiers: vec![EffectModifierSpec {
                domain: "shipID".into(),
                func: "ItemModifier".into(),
                modified_attribute_id: attr_ids::ARMOR_HP,
                modifying_attribute_id: 335,
                operator: 6,
                group_id: None,
                skill_type_id: None,
                effect_id: Some(19_641),
            }],
        },
    );

    let mut rig_t = mod_t.clone();
    rig_t.type_id = 996_441;
    rig_t.category_id = 7;
    rig_t.group_id = 773;
    rig_t.name = "Test Small Armor Rig".into();
    rig_t.default_attributes.clear();
    rig_t.default_attributes.insert(attr_ids::RIG_SIZE, 1.0);
    rig_t.default_attributes.insert(attr_ids::UPGRADE_COST, 50.0);
    rig_t.effect_ids = vec![2663];
    sde.types.insert(996_441, rig_t.clone());

    let mut skilled_rig_t = rig_t;
    skilled_rig_t.type_id = 996_445;
    skilled_rig_t.name = "Test Skilled Armor Rig".into();
    skilled_rig_t
        .default_attributes
        .insert(attr_ids::REQUIRED_SKILL_1, 3454.0);
    skilled_rig_t
        .default_attributes
        .insert(attr_ids::REQUIRED_SKILL_1_LEVEL, 5.0);
    skilled_rig_t.default_attributes.insert(335, 50.0);
    skilled_rig_t.effect_ids = vec![2663, 19_641];
    sde.types.insert(996_445, skilled_rig_t);

    let mut sub_t = mod_t.clone();
    sub_t.type_id = 996_442;
    sub_t.category_id = 32;
    sub_t.group_id = 954;
    sub_t.name = "Test Core Subsystem".into();
    sub_t.default_attributes.clear();
    sub_t.default_attributes.insert(1374, 2.0);
    sub_t.default_attributes.insert(1375, 2.0);
    sub_t.default_attributes.insert(1376, 2.0);
    sub_t.effect_ids = vec![3772];
    sde.types.insert(996_442, sub_t.clone());

    let mut skilled_sub_t = sub_t;
    skilled_sub_t.type_id = 996_446;
    skilled_sub_t.name = "Test Skilled Core Subsystem".into();
    skilled_sub_t
        .default_attributes
        .insert(attr_ids::REQUIRED_SKILL_1, 3454.0);
    skilled_sub_t
        .default_attributes
        .insert(attr_ids::REQUIRED_SKILL_1_LEVEL, 5.0);
    skilled_sub_t.default_attributes.insert(335, 50.0);
    skilled_sub_t.effect_ids = vec![3772, 19_641];
    sde.types.insert(996_446, skilled_sub_t);

    let mut low_t = mod_t.clone();
    low_t.type_id = 996_443;
    low_t.name = "Test Low Damage Control".into();
    low_t.effect_ids = vec![11, 16];
    sde.types.insert(996_443, low_t);

    let mut hi_t = mod_t;
    hi_t.type_id = 996_444;
    hi_t.name = "Test High Autocannon".into();
    hi_t.effect_ids = vec![12, 16];
    sde.types.insert(996_444, hi_t);

    let mut t3_hull = sde.types.get(&587).expect("seed ship 587").clone();
    t3_hull.type_id = 996_500;
    t3_hull.category_id = 6;
    t3_hull.group_id = 963;
    t3_hull.name = "Test Strategic Cruiser".into();
    t3_hull.default_attributes.insert(attr_ids::RIG_SLOTS, 3.0);
    t3_hull.default_attributes.insert(attr_ids::RIG_SIZE, 1.0);
    t3_hull.default_attributes.insert(attr_ids::UPGRADE_CAPACITY, 400.0);
    t3_hull.default_attributes.insert(attr_ids::CPU_OUTPUT, 400.0);
    t3_hull.default_attributes.insert(attr_ids::POWER_OUTPUT, 400.0);
    sde.types.insert(996_500, t3_hull);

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

#[tokio::test]
async fn issue_1675_rejects_rig_and_subsystem_online_offline_toggles_and_allows_rack_slots() {
    for flag in [
        InventoryFlag::LoSlot0,
        InventoryFlag::LoSlot7,
        InventoryFlag::MedSlot0,
        InventoryFlag::MedSlot7,
        InventoryFlag::HiSlot0,
        InventoryFlag::HiSlot7,
    ] {
        assert!(
            is_ship_fitted_module_slot(flag),
            "rack flag {flag:?} must be accepted by is_ship_fitted_module_slot"
        );
    }
    for flag in [
        InventoryFlag::RigSlot0,
        InventoryFlag::RigSlot1,
        InventoryFlag::RigSlot2,
        InventoryFlag::SubSystemSlot0,
        InventoryFlag::SubSystemSlot1,
        InventoryFlag::SubSystemSlot2,
        InventoryFlag::SubSystemSlot3,
        InventoryFlag::SubSystemSlot4,
        InventoryFlag::ServiceSlot0,
        InventoryFlag::ServiceSlot7,
        InventoryFlag::Cargo,
        InventoryFlag::Hangar,
        InventoryFlag::Implant,
    ] {
        assert!(
            !is_ship_fitted_module_slot(flag),
            "non-rack flag {flag:?} must be rejected by is_ship_fitted_module_slot"
        );
    }

    let (ctx, char_id, sys_id, station_id, ship_id) = setup_test_ctx();
    let low_mod_id = 960_400_001_i64;
    let med_mod_id = 960_400_002_i64;
    let hi_mod_id = 960_400_003_i64;
    let rig0_id = 960_400_010_i64;
    let rig1_id = 960_400_011_i64;
    let rig2_id = 960_400_012_i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            low_mod_id,
            fitted_item(low_mod_id, 996_443, char_id, ship_id, InventoryFlag::LoSlot0, 1),
        );
        snap.items.insert(
            med_mod_id,
            fitted_item(med_mod_id, 996_440, char_id, ship_id, InventoryFlag::MedSlot0, 1),
        );
        snap.items.insert(
            hi_mod_id,
            fitted_item(hi_mod_id, 996_444, char_id, ship_id, InventoryFlag::HiSlot1, 1),
        );
        for (iid, flag) in [
            (rig0_id, InventoryFlag::RigSlot0),
            (rig1_id, InventoryFlag::RigSlot1),
            (rig2_id, InventoryFlag::RigSlot2),
        ] {
            snap.items
                .insert(iid, fitted_item(iid, 996_441, char_id, ship_id, flag, 1));
        }
        // Legacy/corrupt `Some(false)` on a passive slot must not be silently promoted to Online,
        // while normal fitted rigs without a `false` override rebuild as Online.
        snap.module_online_states.insert(rig0_id, false);
    });
    ctx.invalidate_ship_fitting(ship_id);
    let rebuilt_with_rig = ctx
        .get_or_rebuild_ship_fitting(char_id, ship_id)
        .expect("rebuild ship with rigs");
    assert_eq!(
        rebuilt_with_rig.modules.get(&rig0_id).map(|m| m.state),
        Some(ModuleState::Offline),
        "rebuild must not promote persisted false rig state to Online"
    );
    assert_eq!(
        rebuilt_with_rig.modules.get(&rig1_id).map(|m| m.state),
        Some(ModuleState::Online),
        "rebuild must keep normal fitted rigs Online"
    );

    let mut sess = docked_session(char_id, sys_id, station_id, Some(ship_id));
    let kw = HashMap::new();

    // Positive low (11), med (19), and high (28) rack toggling
    for mod_id in [low_mod_id, med_mod_id, hi_mod_id] {
        let off_rep = handle_dogma_take_module_offline(
            &ctx,
            &mut sess,
            &[PyRep::Integer(ship_id), PyRep::Integer(mod_id)],
        )
        .await
        .expect("rack module TakeModuleOffline must succeed");
        assert_eq!(off_rep.dict_get("online"), Some(&PyRep::Bool(false)));
        assert_eq!(
            ctx.db.with_snapshot(|s| s.module_online_states.get(&mod_id).copied()),
            Some(false)
        );

        let on_rep = handle_dogma_set_module_online(
            &ctx,
            &mut sess,
            &[PyRep::Integer(ship_id), PyRep::Integer(mod_id)],
        )
        .await
        .expect("rack module SetModuleOnline must succeed");
        assert_eq!(on_rep.dict_get("online"), Some(&PyRep::Bool(true)));
        assert_eq!(
            ctx.db.with_snapshot(|s| s.module_online_states.get(&mod_id).copied()),
            Some(true)
        );
    }

    // All rig slots reject SetModuleOnline, TakeModuleOffline, Activate("online"), and Deactivate("online")
    for rig_id in [rig0_id, rig1_id, rig2_id] {
        let pre_online_state =
            ctx.db.with_snapshot(|s| s.module_online_states.get(&rig_id).copied());

        for err in [
            handle_dogma_set_module_online(
                &ctx,
                &mut sess,
                &[PyRep::Integer(ship_id), PyRep::Integer(rig_id)],
            )
            .await
            .expect_err("rig SetModuleOnline must fail"),
            handle_dogma_take_module_offline(
                &ctx,
                &mut sess,
                &[PyRep::Integer(ship_id), PyRep::Integer(rig_id)],
            )
            .await
            .expect_err("rig TakeModuleOffline must fail"),
            crate::services::inventory_fitting::fitting_module_cycles::handle_module_cycles(
                &ctx,
                &mut sess,
                None,
                "dogmaIM",
                "Activate",
                &[PyRep::Integer(rig_id), PyRep::String("online".into())],
                &kw,
            )
            .await
            .expect("Activate handler response")
            .expect_err("rig Activate(online) must fail"),
        ] {
            assert_eq!(err.code, "FittingValidationFailed");
            assert!(
                matches!(
                    err.rejection_facts(),
                    Some(RejectionFacts::FittingValidationFailed {
                        ship_id: Some(sid),
                        item_id: Some(iid),
                        module_type_id: Some(996_441),
                        reason,
                    }) if *sid == ship_id && *iid == rig_id && reason.contains("rigs and subsystems")
                ),
                "unexpected rejection facts: {:?}",
                err.rejection_facts()
            );
            assert!(matches!(
                err.client_error.as_deref(),
                Some(ClientError::Rejected {
                    key: UserErrorKey::ModuleFitFailed,
                    ..
                })
            ));
        }

        let deact_err =
            crate::services::inventory_fitting::fitting_mining_lasers::handle_mining_and_deactivate(
                &ctx,
                &mut sess,
                None,
                "dogmaIM",
                "Deactivate",
                &[PyRep::Integer(rig_id), PyRep::String("online".into())],
                &kw,
            )
            .await
            .expect("Deactivate handler response")
            .expect_err("rig Deactivate(online) must fail");
        assert_eq!(deact_err.code, "FittingValidationFailed");
        assert!(
            matches!(
                deact_err.client_error.as_deref(),
                Some(ClientError::Rejected {
                    key: UserErrorKey::ModuleFitFailed,
                    ..
                })
            ),
            "expected typed ModuleFitFailed rejection for rig Deactivate(online): {deact_err:?}"
        );
        assert!(
            matches!(
                deact_err.rejection_facts(),
                Some(RejectionFacts::FittingValidationFailed {
                    ship_id: Some(sid),
                    item_id: Some(iid),
                    module_type_id: Some(996_441),
                    reason,
                }) if *sid == ship_id && *iid == rig_id && reason.contains("rigs and subsystems")
            ),
            "unexpected rig Deactivate rejection facts: {:?}",
            deact_err.rejection_facts()
        );
        assert_eq!(
            ctx.db.with_snapshot(|s| s.module_online_states.get(&rig_id).copied()),
            pre_online_state,
            "failed rig toggle must not mutate module_online_states"
        );
    }

    // Undocked in space: Activate(rig, "online") must still reject with FittingValidationFailed
    // for both legacy-offline and online rigs.
    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.station_id = None;
        let sh = snap.items.get_mut(&ship_id).unwrap();
        sh.location_id = i64::from(sys_id);
        sh.flag = InventoryFlag::None;
    });
    sess.station_id = None;
    for space_rig_id in [rig0_id, rig1_id] {
        let space_act_err =
            crate::services::inventory_fitting::fitting_module_cycles::handle_module_cycles(
                &ctx,
                &mut sess,
                None,
                "dogmaIM",
                "Activate",
                &[PyRep::Integer(space_rig_id), PyRep::String("online".into())],
                &kw,
            )
            .await
            .expect("space Activate handler response")
            .expect_err("in-space rig Activate(online) must fail");
        assert_eq!(space_act_err.code, "FittingValidationFailed");
    }

    // T3 Strategic Cruiser with subsystems (125..=129) + rack modules (11, 19, 27)
    let t3_ship_id = 100_095_001_i64;
    let sub_ids = [
        (960_400_020_i64, InventoryFlag::SubSystemSlot0),
        (960_400_021_i64, InventoryFlag::SubSystemSlot1),
        (960_400_022_i64, InventoryFlag::SubSystemSlot2),
        (960_400_023_i64, InventoryFlag::SubSystemSlot3),
        (960_400_024_i64, InventoryFlag::SubSystemSlot4),
    ];
    let t3_lo_id = 960_400_030_i64;
    let t3_med_id = 960_400_031_i64;
    let t3_hi_id = 960_400_032_i64;
    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.station_id = Some(station_id);
        ch.active_ship_id = t3_ship_id;
        snap.items.insert(
            t3_ship_id,
            fitted_item(t3_ship_id, 996_500, char_id, station_id, InventoryFlag::Hangar, 1),
        );
        for (sid, flag) in sub_ids {
            snap.items
                .insert(sid, fitted_item(sid, 996_442, char_id, t3_ship_id, flag, 1));
        }
        snap.items.insert(
            t3_lo_id,
            fitted_item(t3_lo_id, 996_443, char_id, t3_ship_id, InventoryFlag::LoSlot0, 1),
        );
        snap.items.insert(
            t3_med_id,
            fitted_item(t3_med_id, 996_440, char_id, t3_ship_id, InventoryFlag::MedSlot0, 1),
        );
        snap.items.insert(
            t3_hi_id,
            fitted_item(t3_hi_id, 996_444, char_id, t3_ship_id, InventoryFlag::HiSlot0, 1),
        );
    });
    sess.station_id = Some(station_id);
    sess.ship_id = Some(t3_ship_id);
    ctx.invalidate_ship_fitting(t3_ship_id);

    // T3C rack modules toggle cleanly
    for rack_id in [t3_lo_id, t3_med_id, t3_hi_id] {
        let off_rep = handle_dogma_take_module_offline(
            &ctx,
            &mut sess,
            &[PyRep::Integer(t3_ship_id), PyRep::Integer(rack_id)],
        )
        .await
        .expect("T3C rack TakeModuleOffline must succeed");
        assert_eq!(off_rep.dict_get("online"), Some(&PyRep::Bool(false)));
        let on_rep = handle_dogma_set_module_online(
            &ctx,
            &mut sess,
            &[PyRep::Integer(t3_ship_id), PyRep::Integer(rack_id)],
        )
        .await
        .expect("T3C rack SetModuleOnline must succeed");
        assert_eq!(on_rep.dict_get("online"), Some(&PyRep::Bool(true)));
    }

    // All T3C subsystem slots reject SetModuleOnline, TakeModuleOffline, Activate("online"), and Deactivate("online")
    for (sub_id, _) in sub_ids {
        for err in [
            handle_dogma_set_module_online(
                &ctx,
                &mut sess,
                &[PyRep::Integer(t3_ship_id), PyRep::Integer(sub_id)],
            )
            .await
            .expect_err("subsystem SetModuleOnline must fail"),
            handle_dogma_take_module_offline(
                &ctx,
                &mut sess,
                &[PyRep::Integer(t3_ship_id), PyRep::Integer(sub_id)],
            )
            .await
            .expect_err("subsystem TakeModuleOffline must fail"),
            crate::services::inventory_fitting::fitting_module_cycles::handle_module_cycles(
                &ctx,
                &mut sess,
                None,
                "dogmaIM",
                "Activate",
                &[PyRep::Integer(sub_id), PyRep::String("online".into())],
                &kw,
            )
            .await
            .expect("subsystem Activate response")
            .expect_err("subsystem Activate(online) must fail"),
            crate::services::inventory_fitting::fitting_mining_lasers::handle_mining_and_deactivate(
                &ctx,
                &mut sess,
                None,
                "dogmaIM",
                "Deactivate",
                &[PyRep::Integer(sub_id), PyRep::String("online".into())],
                &kw,
            )
            .await
            .expect("subsystem Deactivate response")
            .expect_err("subsystem Deactivate(online) must fail"),
        ] {
            assert_eq!(err.code, "FittingValidationFailed");
            assert!(
                matches!(
                    err.rejection_facts(),
                    Some(RejectionFacts::FittingValidationFailed {
                        ship_id: Some(sid),
                        item_id: Some(iid),
                        module_type_id: Some(996_442),
                        reason,
                    }) if *sid == t3_ship_id && *iid == sub_id && reason.contains("rigs and subsystems")
                ),
                "unexpected subsystem rejection facts: {:?}",
                err.rejection_facts()
            );
        }
        assert_eq!(
            ctx.db.with_snapshot(|s| s.module_online_states.get(&sub_id).copied()),
            None,
            "failed subsystem toggle must not write module_online_states"
        );
    }

    // Undocked in space: Activate(subsystem, "online") must also reject with FittingValidationFailed.
    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.station_id = None;
        let sh = snap.items.get_mut(&t3_ship_id).unwrap();
        sh.location_id = i64::from(sys_id);
        sh.flag = InventoryFlag::None;
    });
    sess.station_id = None;
    let space_sub_act_err =
        crate::services::inventory_fitting::fitting_module_cycles::handle_module_cycles(
            &ctx,
            &mut sess,
            None,
            "dogmaIM",
            "Activate",
            &[PyRep::Integer(sub_ids[0].0), PyRep::String("online".into())],
            &kw,
        )
        .await
        .expect("space subsystem Activate handler response")
        .expect_err("in-space subsystem Activate(online) must fail");
    assert_eq!(space_sub_act_err.code, "FittingValidationFailed");
    assert!(
        matches!(
            space_sub_act_err.rejection_facts(),
            Some(RejectionFacts::FittingValidationFailed {
                ship_id: Some(sid),
                item_id: Some(iid),
                module_type_id: Some(996_442),
                reason,
            }) if *sid == t3_ship_id && *iid == sub_ids[0].0 && reason.contains("rigs and subsystems")
        ),
        "unexpected in-space subsystem rejection facts: {:?}",
        space_sub_act_err.rejection_facts()
    );

    // Domain fitting helper still brings newly fitted rigs and subsystems online in engine.
    let mut fresh_t3 = ShipFittingEngine::from_sde(t3_ship_id, 996_500, &ctx.sde);
    assert!(
        crate::domain::fitting::fit_and_try_online_in_engine(
            &ctx.sde,
            &mut fresh_t3,
            960_400_090,
            996_442,
            InventoryFlag::SubSystemSlot0,
            crate::domain::fitting::FitOnlinePolicy::CheckSkillsAndResources,
        )
        .expect("fit subsystem via domain helper"),
        "newly fitted subsystem must come online in engine"
    );
    assert!(
        crate::domain::fitting::fit_and_try_online_in_engine(
            &ctx.sde,
            &mut fresh_t3,
            960_400_091,
            996_441,
            InventoryFlag::RigSlot0,
            crate::domain::fitting::FitOnlinePolicy::CheckSkillsAndResources,
        )
        .expect("fit rig via domain helper"),
        "newly fitted rig must come online in engine"
    );
}

#[tokio::test]
async fn issue_1675_f01_blocks_unskilled_rig_and_subsystem_bypass_paths() {
    let (ctx, char_id, sys_id, station_id, ship_id) = setup_test_ctx();
    let t3_ship_id = 100_096_001_i64;
    let hangar_rig_id = 960_500_001_i64;
    let hangar_sub_id = 960_500_002_i64;
    let rig_fit_id = 960_501_i64;
    let sub_fit_id = 960_502_i64;
    let now_unix = 1_775_600_000_u64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            // Omega clone grade ensures skill level 5 is not Alpha-capped once trained.
            ch.clone_grade = 2;
        }
        snap.items.insert(
            t3_ship_id,
            fitted_item(t3_ship_id, 996_500, char_id, station_id, InventoryFlag::Hangar, 1),
        );
        snap.items.insert(
            hangar_rig_id,
            fitted_item(hangar_rig_id, 996_445, char_id, station_id, InventoryFlag::Hangar, 1),
        );
        snap.items.insert(
            hangar_sub_id,
            fitted_item(hangar_sub_id, 996_446, char_id, station_id, InventoryFlag::Hangar, 1),
        );
        snap.saved_fittings.insert(
            rig_fit_id,
            SavedFittingRecord {
                fitting_id: rig_fit_id,
                owner_id: char_id,
                ship_type_id: 587,
                name: "Skilled Rig Fit".into(),
                description: "Issue 1675 F-01 rig skill guard".into(),
                items: vec![(996_445, InventoryFlag::RigSlot0, 1)],
            },
        );
        snap.saved_fittings.insert(
            sub_fit_id,
            SavedFittingRecord {
                fitting_id: sub_fit_id,
                owner_id: char_id,
                ship_type_id: 996_500,
                name: "Skilled T3C Sub Fit".into(),
                description: "Issue 1675 F-01 subsystem skill guard".into(),
                items: vec![(996_446, InventoryFlag::SubSystemSlot0, 1)],
            },
        );
    });

    ctx.invalidate_ship_fitting(ship_id);
    let base_rifter_armor = ctx
        .get_or_rebuild_ship_fitting(char_id, ship_id)
        .expect("base rifter fit")
        .ship
        .get_attribute(attr_ids::ARMOR_HP, &ctx.sde);
    let base_rifter_cluster_armor = ctx.db.with_snapshot(|snap| {
        let sp6 = crate::sp6_lifecycle::load_sp6_state_from_snap(snap);
        crate::sp6_lifecycle::build_bonused_ship_state_from_snap(
            snap, &sp6, &ctx.sde, now_unix, Some(char_id), ship_id, 587, 1.0, 1.0, 1.0, 1.0,
        )
        .0
        .max_armor_hp
    });

    ctx.invalidate_ship_fitting(t3_ship_id);
    let base_t3_armor = ctx
        .get_or_rebuild_ship_fitting(char_id, t3_ship_id)
        .expect("base t3 fit")
        .ship
        .get_attribute(attr_ids::ARMOR_HP, &ctx.sde);
    let base_t3_cluster_armor = ctx.db.with_snapshot(|snap| {
        let sp6 = crate::sp6_lifecycle::load_sp6_state_from_snap(snap);
        crate::sp6_lifecycle::build_bonused_ship_state_from_snap(
            snap,
            &sp6,
            &ctx.sde,
            now_unix,
            Some(char_id),
            t3_ship_id,
            996_500,
            1.0,
            1.0,
            1.0,
            1.0,
        )
        .0
        .max_armor_hp
    });

    let mut sess = docked_session(char_id, sys_id, station_id, Some(ship_id));
    let online_false_kw = HashMap::from([("online".to_string(), PyRep::Bool(false))]);
    let empty_kw = HashMap::new();

    // 1a. Unskilled pilot calling invbroker.Add(rig, ship, RigSlot0, online=False) is rejected.
    let rig_add_err = crate::services::inventory_fitting::handle_invbroker_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::Integer(hangar_rig_id),
            PyRep::Integer(ship_id),
            PyRep::Integer(InventoryFlag::RigSlot0 as i64),
        ],
        &online_false_kw,
    )
    .await
    .expect("invbroker.Add response")
    .expect_err("unskilled rig invbroker.Add(online=False) must fail");
    assert_eq!(rig_add_err.code, "FittingValidationFailed");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&hangar_rig_id].location_id, station_id);
        assert_eq!(snap.items[&hangar_rig_id].flag, InventoryFlag::Hangar);
        assert_eq!(snap.module_online_states.get(&hangar_rig_id).copied(), None);
    });
    ctx.invalidate_ship_fitting(ship_id);
    let after_rig_add_armor = ctx
        .get_or_rebuild_ship_fitting(char_id, ship_id)
        .expect("rifter rebuild after rejected Add")
        .ship
        .get_attribute(attr_ids::ARMOR_HP, &ctx.sde);
    assert!(
        (after_rig_add_armor - base_rifter_armor).abs() < 1e-6,
        "rejected rig Add must leave armor unchanged ({after_rig_add_armor} vs {base_rifter_armor})"
    );

    // 1b. Unskilled pilot calling invbroker.Add(sub, t3c, SubSystemSlot0, online=False) is rejected.
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().active_ship_id = t3_ship_id;
    });
    sess.ship_id = Some(t3_ship_id);
    let sub_add_err = crate::services::inventory_fitting::handle_invbroker_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::Integer(hangar_sub_id),
            PyRep::Integer(t3_ship_id),
            PyRep::Integer(InventoryFlag::SubSystemSlot0 as i64),
        ],
        &online_false_kw,
    )
    .await
    .expect("invbroker.Add subsystem response")
    .expect_err("unskilled subsystem invbroker.Add(online=False) must fail");
    assert_eq!(sub_add_err.code, "FittingValidationFailed");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&hangar_sub_id].location_id, station_id);
        assert_eq!(snap.items[&hangar_sub_id].flag, InventoryFlag::Hangar);
        assert_eq!(snap.module_online_states.get(&hangar_sub_id).copied(), None);
    });
    ctx.invalidate_ship_fitting(t3_ship_id);
    let t3_after_add = ctx
        .get_or_rebuild_ship_fitting(char_id, t3_ship_id)
        .expect("t3 rebuild after rejected Add");
    assert_eq!(t3_after_add.ship.get_attribute(attr_ids::HI_SLOTS, &ctx.sde), 0.0);
    assert!(
        (t3_after_add.ship.get_attribute(attr_ids::ARMOR_HP, &ctx.sde) - base_t3_armor).abs() < 1e-6
    );

    // 2a. Unskilled pilot calling FitFitting / FitShips with a rig refuses offline fitting.
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().active_ship_id = ship_id;
    });
    sess.ship_id = Some(ship_id);
    let fit_fitting_rig_rep = crate::services::fitting_saved_apply::handle_invbroker_fit_fitting(
        &ctx,
        &mut sess,
        None,
        &[PyRep::Integer(ship_id), PyRep::Integer(rig_fit_id)],
        &empty_kw,
    )
    .expect("FitFitting rig response");
    match fit_fitting_rig_rep {
        PyRep::List(entries) => assert!(
            entries.contains(&PyRep::Tuple(vec![PyRep::Integer(996_445), PyRep::Integer(1)])),
            "expected unskilled rig in FitFitting missing list: {entries:?}"
        ),
        other => panic!("expected FitFitting missing list, got {other:?}"),
    }
    let fit_ships_rig_rep = crate::services::fitting_saved_apply::handle_fit_ships(
        &ctx,
        &mut sess,
        &[PyRep::List(vec![PyRep::Integer(ship_id)]), PyRep::Integer(rig_fit_id)],
        &empty_kw,
    )
    .await
    .expect("FitShips handled")
    .expect("FitShips rig response");
    match fit_ships_rig_rep {
        PyRep::Tuple(parts) if parts.len() == 2 => {
            assert_eq!(parts[1], PyRep::Integer(ship_id));
            match &parts[0] {
                PyRep::List(entries) => assert!(
                    entries.contains(&PyRep::Tuple(vec![
                        PyRep::Integer(996_445),
                        PyRep::Integer(1),
                    ])),
                    "expected unskilled rig in FitShips missing list: {entries:?}"
                ),
                other => panic!("expected missing list in FitShips tuple, got {other:?}"),
            }
        }
        other => panic!("expected FitShips tuple, got {other:?}"),
    }
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&hangar_rig_id].location_id, station_id);
        assert_eq!(snap.items[&hangar_rig_id].flag, InventoryFlag::Hangar);
        assert_eq!(snap.module_online_states.get(&hangar_rig_id).copied(), None);
    });
    ctx.invalidate_ship_fitting(ship_id);
    let after_fit_rig_armor = ctx
        .get_or_rebuild_ship_fitting(char_id, ship_id)
        .expect("rifter rebuild after rejected FitFitting/FitShips")
        .ship
        .get_attribute(attr_ids::ARMOR_HP, &ctx.sde);
    assert!((after_fit_rig_armor - base_rifter_armor).abs() < 1e-6);

    // 2b. Unskilled pilot calling FitFitting / FitShips with a T3C subsystem refuses offline fitting.
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().active_ship_id = t3_ship_id;
    });
    sess.ship_id = Some(t3_ship_id);
    let fit_fitting_sub_rep = crate::services::fitting_saved_apply::handle_invbroker_fit_fitting(
        &ctx,
        &mut sess,
        None,
        &[PyRep::Integer(t3_ship_id), PyRep::Integer(sub_fit_id)],
        &empty_kw,
    )
    .expect("FitFitting subsystem response");
    match fit_fitting_sub_rep {
        PyRep::List(entries) => assert!(
            entries.contains(&PyRep::Tuple(vec![PyRep::Integer(996_446), PyRep::Integer(1)])),
            "expected unskilled subsystem in FitFitting missing list: {entries:?}"
        ),
        other => panic!("expected FitFitting missing list, got {other:?}"),
    }
    let fit_ships_sub_rep = crate::services::fitting_saved_apply::handle_fit_ships(
        &ctx,
        &mut sess,
        &[PyRep::List(vec![PyRep::Integer(t3_ship_id)]), PyRep::Integer(sub_fit_id)],
        &empty_kw,
    )
    .await
    .expect("FitShips handled")
    .expect("FitShips subsystem response");
    match fit_ships_sub_rep {
        PyRep::Tuple(parts) if parts.len() == 2 => {
            assert_eq!(parts[1], PyRep::Integer(t3_ship_id));
            match &parts[0] {
                PyRep::List(entries) => assert!(
                    entries.contains(&PyRep::Tuple(vec![
                        PyRep::Integer(996_446),
                        PyRep::Integer(1),
                    ])),
                    "expected unskilled subsystem in FitShips missing list: {entries:?}"
                ),
                other => panic!("expected missing list in FitShips tuple, got {other:?}"),
            }
        }
        other => panic!("expected FitShips tuple, got {other:?}"),
    }
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&hangar_sub_id].location_id, station_id);
        assert_eq!(snap.items[&hangar_sub_id].flag, InventoryFlag::Hangar);
        assert_eq!(snap.module_online_states.get(&hangar_sub_id).copied(), None);
    });
    ctx.invalidate_ship_fitting(t3_ship_id);
    let t3_after_fit = ctx
        .get_or_rebuild_ship_fitting(char_id, t3_ship_id)
        .expect("t3 rebuild after rejected FitFitting/FitShips");
    assert_eq!(t3_after_fit.ship.get_attribute(attr_ids::HI_SLOTS, &ctx.sde), 0.0);
    assert!(
        (t3_after_fit.ship.get_attribute(attr_ids::ARMOR_HP, &ctx.sde) - base_t3_armor).abs() < 1e-6
    );

    // 3. Direct rebuild enforcement in both router::context and sp6_lifecycle::cluster_tick:
    //    (a) Pre-fitted rig on hull with want_online=true stays Online even without skill 3454 lvl 5;
    //    (b) Legacy/corrupt Some(false) keeps the rig Offline;
    //    (c) Unskilled T3C subsystem stays Offline (check_skills=true) with zero slots/bonuses;
    //    (d) Skilled T3C subsystem obeys Some(false) -> Offline, and want_online=true -> Online.
    ctx.db.with_mut_snapshot(|snap| {
        let rig_rec = snap.items.get_mut(&hangar_rig_id).unwrap();
        rig_rec.location_id = ship_id;
        rig_rec.flag = InventoryFlag::RigSlot0;
        let sub_rec = snap.items.get_mut(&hangar_sub_id).unwrap();
        sub_rec.location_id = t3_ship_id;
        sub_rec.flag = InventoryFlag::SubSystemSlot0;
    });

    ctx.invalidate_ship_fitting(ship_id);
    let prerig_fit = ctx
        .get_or_rebuild_ship_fitting(char_id, ship_id)
        .expect("pre-rigged ship rebuild");
    assert_eq!(
        prerig_fit.modules.get(&hangar_rig_id).map(|m| m.state),
        Some(ModuleState::Online)
    );
    assert!(prerig_fit.ship.get_attribute(attr_ids::ARMOR_HP, &ctx.sde) > base_rifter_armor * 1.4);
    let prerig_cluster_armor = ctx.db.with_snapshot(|snap| {
        let sp6 = crate::sp6_lifecycle::load_sp6_state_from_snap(snap);
        crate::sp6_lifecycle::build_bonused_ship_state_from_snap(
            snap, &sp6, &ctx.sde, now_unix, Some(char_id), ship_id, 587, 1.0, 1.0, 1.0, 1.0,
        )
        .0
        .max_armor_hp
    });
    assert!(prerig_cluster_armor > base_rifter_cluster_armor * 1.4);

    ctx.db.with_mut_snapshot(|snap| {
        snap.module_online_states.insert(hangar_rig_id, false);
    });
    ctx.invalidate_ship_fitting(ship_id);
    let false_rig_fit = ctx
        .get_or_rebuild_ship_fitting(char_id, ship_id)
        .expect("false rig rebuild");
    assert_eq!(
        false_rig_fit.modules.get(&hangar_rig_id).map(|m| m.state),
        Some(ModuleState::Offline)
    );
    assert!(
        (false_rig_fit.ship.get_attribute(attr_ids::ARMOR_HP, &ctx.sde) - base_rifter_armor).abs()
            < 1e-6
    );
    let false_rig_cluster_armor = ctx.db.with_snapshot(|snap| {
        let sp6 = crate::sp6_lifecycle::load_sp6_state_from_snap(snap);
        crate::sp6_lifecycle::build_bonused_ship_state_from_snap(
            snap, &sp6, &ctx.sde, now_unix, Some(char_id), ship_id, 587, 1.0, 1.0, 1.0, 1.0,
        )
        .0
        .max_armor_hp
    });
    assert!((false_rig_cluster_armor - base_rifter_cluster_armor).abs() < 1e-6);

    ctx.invalidate_ship_fitting(t3_ship_id);
    let unskilled_sub_fit = ctx
        .get_or_rebuild_ship_fitting(char_id, t3_ship_id)
        .expect("unskilled subsystem rebuild");
    assert_eq!(
        unskilled_sub_fit.modules.get(&hangar_sub_id).map(|m| m.state),
        Some(ModuleState::Offline)
    );
    assert_eq!(unskilled_sub_fit.ship.get_attribute(attr_ids::HI_SLOTS, &ctx.sde), 0.0);
    assert!(
        (unskilled_sub_fit.ship.get_attribute(attr_ids::ARMOR_HP, &ctx.sde) - base_t3_armor).abs()
            < 1e-6
    );
    let unskilled_sub_cluster_armor = ctx.db.with_snapshot(|snap| {
        let sp6 = crate::sp6_lifecycle::load_sp6_state_from_snap(snap);
        crate::sp6_lifecycle::build_bonused_ship_state_from_snap(
            snap,
            &sp6,
            &ctx.sde,
            now_unix,
            Some(char_id),
            t3_ship_id,
            996_500,
            1.0,
            1.0,
            1.0,
            1.0,
        )
        .0
        .max_armor_hp
    });
    assert!((unskilled_sub_cluster_armor - base_t3_cluster_armor).abs() < 1e-6);

    // Train skill 3454 to level 5: Some(false) keeps subsystem Offline; want_online=true brings it Online.
    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(char_id).or_default().insert(
            3454,
            TrainedSkillRecord {
                type_id: 3454,
                level: 5,
                skill_points: 256_000.0,
            },
        );
        snap.module_online_states.insert(hangar_sub_id, false);
    });
    ctx.invalidate_ship_fitting(t3_ship_id);
    let skilled_false_sub_fit = ctx
        .get_or_rebuild_ship_fitting(char_id, t3_ship_id)
        .expect("skilled false subsystem rebuild");
    assert_eq!(
        skilled_false_sub_fit.modules.get(&hangar_sub_id).map(|m| m.state),
        Some(ModuleState::Offline)
    );
    assert_eq!(
        skilled_false_sub_fit.ship.get_attribute(attr_ids::HI_SLOTS, &ctx.sde),
        0.0
    );

    ctx.db.with_mut_snapshot(|snap| {
        snap.module_online_states.remove(&hangar_sub_id);
    });
    ctx.invalidate_ship_fitting(t3_ship_id);
    let skilled_sub_fit = ctx
        .get_or_rebuild_ship_fitting(char_id, t3_ship_id)
        .expect("skilled subsystem rebuild");
    assert_eq!(
        skilled_sub_fit.modules.get(&hangar_sub_id).map(|m| m.state),
        Some(ModuleState::Online)
    );
    assert_eq!(skilled_sub_fit.ship.get_attribute(attr_ids::HI_SLOTS, &ctx.sde), 2.0);
    assert!(skilled_sub_fit.ship.get_attribute(attr_ids::ARMOR_HP, &ctx.sde) > base_t3_armor * 1.4);
    let skilled_sub_cluster_armor = ctx.db.with_snapshot(|snap| {
        let sp6 = crate::sp6_lifecycle::load_sp6_state_from_snap(snap);
        crate::sp6_lifecycle::build_bonused_ship_state_from_snap(
            snap,
            &sp6,
            &ctx.sde,
            now_unix,
            Some(char_id),
            t3_ship_id,
            996_500,
            1.0,
            1.0,
            1.0,
            1.0,
        )
        .0
        .max_armor_hp
    });
    assert!(skilled_sub_cluster_armor > base_t3_cluster_armor * 1.4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn issue_1509_eco94_eco95_eco96_eco97_online_cap_fail_closed_actor_stop_and_live_cascade() {
    let (ctx, char_id, sys_id, station_id, ship_id) = setup_test_ctx();
    let mod_id = 960_900_001_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            mod_id,
            fitted_item(mod_id, 996_440, char_id, ship_id, InventoryFlag::MedSlot0, 1),
        );
        snap.module_online_states.insert(mod_id, false);
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.station_id = None;
        let sh = snap.items.get_mut(&ship_id).unwrap();
        sh.location_id = i64::from(sys_id);
        sh.flag = InventoryFlag::None;
    });
    ctx.invalidate_ship_fitting(ship_id);

    let mut space_sess = SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        corporation_id: Some(1_000_170),
        solar_system_id: Some(sys_id),
        station_id: None,
        structure_id: None,
        ship_id: Some(ship_id),
        ..Default::default()
    };

    // ECO-95 negative 1: undocked SetModuleOnline fails closed when system actor is absent.
    let no_sys_err = handle_dogma_set_module_online(
        &ctx,
        &mut space_sess,
        &[PyRep::Integer(ship_id), PyRep::Integer(mod_id)],
    )
    .await
    .expect_err("undocked SetModuleOnline without active system actor must fail closed");
    assert_eq!(no_sys_err.code, "ShipNotInSpace");

    // ECO-95 negative 2: system exists, but ship ball is not spawned -> fails closed with ShipNotInSpace.
    let sys = ctx.systems.get_or_spawn(sys_id);
    let no_ball_err = handle_dogma_set_module_online(
        &ctx,
        &mut space_sess,
        &[PyRep::Integer(ship_id), PyRep::Integer(mod_id)],
    )
    .await
    .expect_err("undocked SetModuleOnline without spawned ship combat state must fail closed");
    assert_eq!(no_ball_err.code, "ShipNotInSpace");

    // Spawn ball with capacitor below SPACE_ONLINE_MIN_CAPACITOR_FRACTION (75%) -> rejects.
    let mut cs = eve_destiny::CombatState::default();
    cs.max_capacitor = 200.0;
    cs.capacitor = 149.0;
    sys.set_combat_state(ship_id, cs.clone()).await.unwrap();
    let low_cap_err = handle_dogma_set_module_online(
        &ctx,
        &mut space_sess,
        &[PyRep::Integer(ship_id), PyRep::Integer(mod_id)],
    )
    .await
    .expect_err("undocked SetModuleOnline below 75% capacitor must reject");
    assert_eq!(low_cap_err.code, "NotEnoughCapacitorToOnline");

    // Positive: at >= 75% cap, SetModuleOnline succeeds.
    cs.capacitor = 150.0;
    sys.set_combat_state(ship_id, cs).await.unwrap();
    let on_ok = handle_dogma_set_module_online(
        &ctx,
        &mut space_sess,
        &[PyRep::Integer(ship_id), PyRep::Integer(mod_id)],
    )
    .await
    .expect("undocked SetModuleOnline at 75% capacitor succeeds");
    assert_eq!(on_ok.dict_get("online"), Some(&PyRep::Bool(true)));

    // ECO-94 negative: stopping actor cycle against a stopped SystemHandle surfaces SystemUnavailable
    // BEFORE mutating DB online state.
    let stopped_sys = sys.clone();
    assert!(ctx.systems.stop_system(sys_id).await);
    let mut stopped_mining = HashSet::new();
    let mut stopped_set = HashSet::new();
    let mut rem_delay = None;
    let stop_err = stop_cycles_before_offline_commit(
        &ctx,
        Some(&stopped_sys),
        char_id,
        ship_id,
        mod_id,
        &[mod_id],
        &mut stopped_mining,
        &mut stopped_set,
        &mut rem_delay,
    )
    .await
    .expect_err("stopped actor must surface SystemUnavailable before DB offline commit");
    assert_eq!(stop_err.code, "SystemUnavailable");
    assert_eq!(
        ctx.db.with_snapshot(|s| s.module_online_states.get(&mod_id).copied()),
        Some(true),
        "DB module_online_states must stay true when actor cycle stop fails"
    );

    // ECO-97: re-deriving cascade inside commit TX against live snapshot.
    // Dock ship, create a tight-CPU scenario: Co-Processor (type 2048 or custom +100% CPU bonus)
    // and two dependent modules; prepare offlining the CPU provider, then concurrently fit a second
    // CPU provider before commit so the live cascade no longer offlines the dependent module.
    let mut sde = (*shared_sde()).clone();
    let mut cpu_boost = sde.types.get(&440).expect("seed module 440").clone();
    cpu_boost.type_id = 996_950;
    cpu_boost.category_id = 7;
    cpu_boost.group_id = 289;
    cpu_boost.name = "Test CPU Enhancer".into();
    cpu_boost.default_attributes.clear();
    const TEST_CPU_BONUS_ATTR: u16 = 335;
    cpu_boost.default_attributes.insert(attr_ids::CPU, 0.0);
    cpu_boost.default_attributes.insert(attr_ids::POWER, 0.0);
    cpu_boost.default_attributes.insert(TEST_CPU_BONUS_ATTR, 100.0);
    cpu_boost.effect_ids = vec![11, 16];
    sde.effects.insert(
        19_950,
        DogmaEffectType {
            effect_id: 19_950,
            name: "testCpuOutputBonus".into(),
            effect_category: 0,
            is_offensive: false,
            is_assistance: false,
            is_warp_safe: false,
            disallow_auto_repeat: false,
            electronic_chance: false,
            propulsion_chance: false,
            range_chance: false,
            guid: None,
            published: true,
            modifiers: vec![EffectModifierSpec {
                domain: "shipID".into(),
                func: "ItemModifier".into(),
                modified_attribute_id: attr_ids::CPU_OUTPUT,
                modifying_attribute_id: TEST_CPU_BONUS_ATTR,
                operator: 6,
                group_id: None,
                skill_type_id: None,
                effect_id: Some(19_950),
            }],
        },
    );
    cpu_boost.effect_ids.push(19_950);
    sde.types.insert(996_950, cpu_boost);

    let mut heavy_mod = sde.types.get(&440).expect("seed module 440").clone();
    heavy_mod.type_id = 996_951;
    heavy_mod.category_id = 7;
    heavy_mod.group_id = 53;
    heavy_mod.name = "Test Heavy CPU Module".into();
    heavy_mod.default_attributes.clear();
    heavy_mod.default_attributes.insert(attr_ids::CPU, 180.0);
    heavy_mod.default_attributes.insert(attr_ids::POWER, 1.0);
    heavy_mod.effect_ids = vec![12, 16];
    sde.types.insert(996_951, heavy_mod);

    let db2 = Arc::new(WorldRepository::new_empty());
    db2.provision_gm_account("eco97_pilot", "pw", char_id, "Eco97Pilot");
    let cpu_a_id = 960_950_001_i64;
    let cpu_b_id = 960_950_002_i64;
    let heavy_id = 960_950_003_i64;
    db2.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
            ch.station_id = Some(station_id);
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(
            ship_id,
            fitted_item(ship_id, 587, char_id, station_id, InventoryFlag::Hangar, 1),
        );
        snap.items.insert(
            cpu_a_id,
            fitted_item(cpu_a_id, 996_950, char_id, ship_id, InventoryFlag::LoSlot0, 1),
        );
        snap.items.insert(
            heavy_id,
            fitted_item(heavy_id, 996_951, char_id, ship_id, InventoryFlag::HiSlot0, 1),
        );
    });
    let ctx2 = ServerContext::with_sde_and_repository(Arc::new(sde), db2);
    let docked_sess = docked_session(char_id, sys_id, station_id, Some(ship_id));
    let prepared = prepare_dogma_take_module_offline(&ctx2, &docked_sess, char_id, ship_id, cpu_a_id)
        .await
        .expect("prepare offlining sole CPU booster");
    assert!(
        prepared.offline_mod_ids.contains(&heavy_id),
        "prepared snapshot should initially expect heavy_id cascade: {:?}",
        prepared.offline_mod_ids
    );

    // Concurrently fit a second CPU booster BEFORE commit so heavy_id no longer lacks CPU!
    ctx2.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            cpu_b_id,
            fitted_item(cpu_b_id, 996_950, char_id, ship_id, InventoryFlag::LoSlot1, 1),
        );
        snap.module_online_states.insert(cpu_b_id, true);
    });

    commit_dogma_take_module_offline(&ctx2, &docked_sess, char_id, ship_id, cpu_a_id, prepared)
        .await
        .expect("commit with live cascade re-derivation");
    ctx2.db.with_snapshot(|snap| {
        assert_eq!(snap.module_online_states.get(&cpu_a_id), Some(&false));
        assert_ne!(
            snap.module_online_states.get(&heavy_id),
            Some(&false),
            "ECO-97: live commit TX re-derivation must NOT offline heavy_id once cpu_b covers CPU"
        );
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn issue_1509_gh1509_t1_03_validate_before_stopping_cycles_retry_and_canonical_fit_rebuild() {
    use eve_db::ShipFitInputsRecord;
    use eve_destiny::{Ball, CombatState, MovementMode};
    use glam::DVec3;

    // Build custom SDE with CPU booster, CPU-heavy module, and a T3D stance/charge-aware module.
    let mut sde = (*shared_sde()).clone();
    let mut cpu_boost = sde.types.get(&440).expect("seed module 440").clone();
    cpu_boost.type_id = 996_960;
    cpu_boost.category_id = 7;
    cpu_boost.group_id = 289;
    cpu_boost.name = "Test CPU Booster".into();
    cpu_boost.default_attributes.clear();
    const TEST_CPU_BONUS_ATTR: u16 = 335;
    cpu_boost.default_attributes.insert(attr_ids::CPU, 0.0);
    cpu_boost.default_attributes.insert(attr_ids::POWER, 0.0);
    cpu_boost.default_attributes.insert(TEST_CPU_BONUS_ATTR, 100.0);
    cpu_boost.effect_ids = vec![11, 16];
    sde.effects.insert(
        19_960,
        DogmaEffectType {
            effect_id: 19_960,
            name: "testCpuOutputBonusT103".into(),
            effect_category: 0,
            is_offensive: false,
            is_assistance: false,
            is_warp_safe: false,
            disallow_auto_repeat: false,
            electronic_chance: false,
            propulsion_chance: false,
            range_chance: false,
            guid: None,
            published: true,
            modifiers: vec![EffectModifierSpec {
                domain: "shipID".into(),
                func: "ItemModifier".into(),
                modified_attribute_id: attr_ids::CPU_OUTPUT,
                modifying_attribute_id: TEST_CPU_BONUS_ATTR,
                operator: 6,
                group_id: None,
                skill_type_id: None,
                effect_id: Some(19_960),
            }],
        },
    );
    cpu_boost.effect_ids.push(19_960);
    sde.types.insert(996_960, cpu_boost);

    let mut heavy_mod = sde.types.get(&440).expect("seed module 440").clone();
    heavy_mod.type_id = 996_961;
    heavy_mod.category_id = 7;
    heavy_mod.group_id = 53;
    heavy_mod.name = "Test Heavy CPU Laser".into();
    heavy_mod.default_attributes.clear();
    heavy_mod.default_attributes.insert(attr_ids::CPU, 180.0);
    heavy_mod.default_attributes.insert(attr_ids::POWER, 1.0);
    heavy_mod.effect_ids = vec![12, 16];
    sde.types.insert(996_961, heavy_mod);

    let mut charge_t = sde.types.get(&440).expect("seed module 440").clone();
    charge_t.type_id = 996_800;
    charge_t.category_id = 8;
    charge_t.group_id = 83;
    charge_t.name = "Test Charge T103".into();
    charge_t.default_attributes.clear();
    charge_t.effect_ids = vec![];
    sde.types.insert(996_800, charge_t);

    // 1. Validation failure (moved to Cargo before commit) MUST NOT stop active actor cycles.
    let db = Arc::new(WorldRepository::new_empty());
    let char_id = 96_960_001_i64;
    let sys_id = 30_000_142_u32;
    let ship_id = 1_509_960_001_i64;
    let cpu_a_id = 1_509_960_010_i64;
    let cpu_b_id = 1_509_960_011_i64;
    let heavy_id = 1_509_960_012_i64;
    let charge_id = 1_509_960_013_i64;
    db.provision_gm_account("t103_pilot", "pw", char_id, "T103Pilot");
    db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(
            ship_id,
            fitted_item(ship_id, 587, char_id, i64::from(sys_id), InventoryFlag::None, 1),
        );
        snap.items.insert(
            cpu_a_id,
            fitted_item(cpu_a_id, 996_960, char_id, ship_id, InventoryFlag::LoSlot0, 1),
        );
        snap.items.insert(
            heavy_id,
            fitted_item(heavy_id, 996_961, char_id, ship_id, InventoryFlag::HiSlot0, 1),
        );
        snap.items.insert(
            charge_id,
            fitted_item(charge_id, 996_800, char_id, ship_id, InventoryFlag::HiSlot0, 10),
        );
    });
    let ctx = ServerContext::with_sde_and_repository(Arc::new(sde), db);
    let sys = ctx.systems.get_or_spawn(sys_id);
    sys.spawn_ball_with_combat(
        Ball {
            id: ship_id,
            type_id: 587,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1e6,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
        CombatState::default(),
    )
    .await
    .unwrap();
    let add_cycle = |mid: i64| crate::system_actor::ActiveModuleCycle {
        ship_id,
        module_id: mid,
        module_type_id: 996_961,
        owner_char_id: Some(char_id),
        effect_name: "targetAttack".into(),
        duration_s: 10.0,
        ..Default::default()
    };
    sys.add_module_cycle(add_cycle(heavy_id)).await.unwrap();
    sys.add_module_cycle(add_cycle(cpu_a_id)).await.unwrap();

    let space_sess = SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        corporation_id: Some(1_000_170),
        solar_system_id: Some(sys_id),
        station_id: None,
        structure_id: None,
        ship_id: Some(ship_id),
        ..Default::default()
    };

    // Prepare offlining cpu_a_id (which initially expects heavy_id to cascade), then burn out cpu_a_id in space.
    let prepared_fail = prepare_dogma_take_module_offline(&ctx, &space_sess, char_id, ship_id, cpu_a_id)
        .await
        .expect("prepare");
    assert!(prepared_fail.offline_mod_ids.contains(&heavy_id));
    ctx.db.with_mut_snapshot(|snap| {
        snap.items
            .get_mut(&cpu_a_id)
            .unwrap()
            .dynamic_attributes
            .insert(attr_ids::DAMAGE, 40.0);
    });
    let burn_err = commit_dogma_take_module_offline(&ctx, &space_sess, char_id, ship_id, cpu_a_id, prepared_fail)
        .await
        .expect_err("burned out module must fail validation in commit");
    assert_eq!(burn_err.code, "ModuleBurnedOut");
    assert!(
        sys.has_active_module_cycle_sync(ship_id, cpu_a_id)
            && sys.has_active_module_cycle_sync(ship_id, heavy_id),
        "failed validation in commit must NEVER stop actor cycles prematurely"
    );

    // Clear burnout, concurrently fit cpu_b_id so heavy_id no longer cascades, and commit cpu_a_id offline:
    // heavy_id's live actor cycle MUST remain running!
    ctx.db.with_mut_snapshot(|snap| {
        snap.items
            .get_mut(&cpu_a_id)
            .unwrap()
            .dynamic_attributes
            .remove(&attr_ids::DAMAGE);
    });
    let prepared_keep_heavy =
        prepare_dogma_take_module_offline(&ctx, &space_sess, char_id, ship_id, cpu_a_id)
            .await
            .expect("prepare before concurrent cpu_b");
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            cpu_b_id,
            fitted_item(cpu_b_id, 996_960, char_id, ship_id, InventoryFlag::LoSlot1, 1),
        );
        snap.module_online_states.insert(cpu_b_id, true);
    });
    commit_dogma_take_module_offline(&ctx, &space_sess, char_id, ship_id, cpu_a_id, prepared_keep_heavy)
        .await
        .expect("commit with resolved cascade");
    assert!(!sys.has_active_module_cycle_sync(ship_id, cpu_a_id));
    assert!(
        sys.has_active_module_cycle_sync(ship_id, heavy_id),
        "resolved cascade module must keep its active actor cycle running"
    );

    // 2. Canonical rebuild parity: recompute_take_module_offline_in_snap reflects active states,
    //    loaded category-8 charges on idle modules, persisted ship_fit_inputs (overload/stance), and snap.skills.
    ctx.db.with_mut_snapshot(|snap| {
        snap.module_online_states.insert(cpu_a_id, true);
        snap.module_active_states.insert(heavy_id);
        snap.ship_fit_inputs.insert(
            ship_id,
            ShipFitInputsRecord {
                overloaded_modules: std::collections::BTreeSet::from([heavy_id]),
                ..Default::default()
            },
        );
        snap.skills.entry(char_id).or_default().insert(
            3426,
            TrainedSkillRecord {
                type_id: 3426,
                level: 5,
                skill_points: 256_000.0,
            },
        );
    });
    let ext = ctx.collect_ship_fitting_external_inputs(char_id, ship_id, 587, &[]);
    let (rebuilt_fit, _, _, _) = ctx.db.with_snapshot(|snap| {
        recompute_take_module_offline_in_snap(snap, &ctx, char_id, ship_id, cpu_a_id, 996_960, &ext)
    })
    .expect("recompute_take_module_offline_in_snap");
    let rebuilt_heavy = rebuilt_fit.modules.get(&heavy_id).expect("heavy module present");
    assert_eq!(rebuilt_heavy.charge_type_id, Some(996_800));
    assert_eq!(rebuilt_heavy.charge_quantity, 10);
    assert_eq!(rebuilt_heavy.state, ModuleState::Overloaded);
    assert_eq!(rebuilt_fit.character_skills.get(&3426).copied(), Some(5));

    // 3. Session without solar_system_id still resolves live v.solar_system_id inside commit TX and
    //    stops live actor cycles (or fails closed with SystemUnavailable if that system actor stopped).
    let no_sys_sess = SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        corporation_id: Some(1_000_170),
        solar_system_id: None,
        station_id: None,
        structure_id: None,
        ship_id: Some(ship_id),
        ..Default::default()
    };
    sys.add_module_cycle(add_cycle(cpu_a_id)).await.unwrap();
    let prep_no_sess_sys =
        prepare_dogma_take_module_offline(&ctx, &no_sys_sess, char_id, ship_id, cpu_a_id)
            .await
            .expect("prepare with session.solar_system_id = None");
    commit_dogma_take_module_offline(&ctx, &no_sys_sess, char_id, ship_id, cpu_a_id, prep_no_sess_sys)
        .await
        .expect("commit with session.solar_system_id = None stops live actor cycle via DB sys_id");
    assert!(
        !sys.has_active_module_cycle_sync(ship_id, cpu_a_id),
        "live actor cycle must be stopped even when session.solar_system_id is None"
    );

    // 4. stop_cycles_before_offline_commit records (sys_id, mid) ONLY when Some(sys) succeeds;
    //    cascade offline modules also have their live actor cycles stopped via NeedsActorStop.
    ctx.db.with_mut_snapshot(|snap| {
        snap.module_online_states.insert(cpu_a_id, true);
        snap.items.remove(&cpu_b_id);
        snap.module_online_states.remove(&cpu_b_id);
    });
    ctx.invalidate_ship_fitting(ship_id);
    // `heavy_id` still has its active cycle from step 2; re-add cycle on `cpu_a_id`.
    assert!(sys.has_active_module_cycle_sync(ship_id, heavy_id));
    sys.add_module_cycle(add_cycle(cpu_a_id)).await.unwrap();
    let prep_cascade =
        prepare_dogma_take_module_offline(&ctx, &space_sess, char_id, ship_id, cpu_a_id)
            .await
            .expect("prepare cascade");
    assert!(prep_cascade.offline_mod_ids.contains(&heavy_id));
    commit_dogma_take_module_offline(&ctx, &space_sess, char_id, ship_id, cpu_a_id, prep_cascade)
        .await
        .expect("commit with cascade");
    assert!(
        !sys.has_active_module_cycle_sync(ship_id, cpu_a_id)
            && !sys.has_active_module_cycle_sync(ship_id, heavy_id),
        "both primary and cascaded offline modules must have actor cycles stopped before DB commit"
    );

    let mut stopped_mining = HashSet::new();
    let mut stopped_actors = HashSet::new();
    let mut rem_delay = None;
    stop_cycles_before_offline_commit(
        &ctx,
        None,
        char_id,
        ship_id,
        cpu_a_id,
        &[cpu_a_id],
        &mut stopped_mining,
        &mut stopped_actors,
        &mut rem_delay,
    )
    .await
    .expect("None sys_opt skips actor removal");
    assert!(
        !stopped_actors.contains(&(sys_id, cpu_a_id)),
        "None sys_opt must NOT record (sys_id, mid) in stopped_actor_mods"
    );

    let stopped_sys = sys.clone();
    assert!(ctx.systems.stop_system(sys_id).await);
    let mut stopped_mining2 = HashSet::new();
    let stopped_err = stop_cycles_before_offline_commit(
        &ctx,
        Some(&stopped_sys),
        char_id,
        ship_id,
        cpu_a_id,
        &[cpu_a_id],
        &mut stopped_mining2,
        &mut stopped_actors,
        &mut rem_delay,
    )
    .await
    .expect_err("stopped actor handle must surface SystemUnavailable");
    assert_eq!(stopped_err.code, "SystemUnavailable");
    assert!(
        !stopped_actors.contains(&(sys_id, cpu_a_id)),
        "failed remove_module_cycle must NOT record (sys_id, mid) in stopped_actor_mods"
    );

    // GH1509-T1-R3-02 (1): Failing `mining_cycle::deactivate` must fail closed before recording
    // `stopped_mining_mods` or committing DB `module_online_states[mid] = false`.
    let race_sys = ctx.systems.get_or_spawn(sys_id);
    let race_mid = 960_950_777_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            race_mid,
            fitted_item(race_mid, 996_960, char_id, ship_id, InventoryFlag::LoSlot1, 1),
        );
        snap.module_online_states.insert(race_mid, true);
    });
    ctx.invalidate_ship_fitting(ship_id);
    let _ = race_sys.try_insert_mining_cycle_sync(crate::services::mining_cycle::ActiveMiningCycle {
        char_id: char_id + 1,
        ship_id,
        module_id: race_mid,
        target_id: 40_000_001,
        solar_system_id: sys_id,
        kind: crate::services::mining_cycle::MiningKind::Asteroid,
        effect_name: "miningLaser".into(),
        cycle_start_ms: 0,
        duration_ms: 60_000,
    });
    let mut mining_fail_set = HashSet::new();
    let mut actor_fail_set = HashSet::new();
    let mut fail_rem = None;
    let prep_mining_err =
        prepare_dogma_take_module_offline(&ctx, &space_sess, char_id, ship_id, race_mid)
            .await
            .expect("prepare mining fail-closed case");
    let offline_mining_err =
        commit_dogma_take_module_offline(&ctx, &space_sess, char_id, ship_id, race_mid, prep_mining_err)
            .await
            .expect_err("failing mining deactivation must abort TakeModuleOffline before DB commit");
    assert!(!offline_mining_err.code.is_empty());
    assert_eq!(
        ctx.db.with_snapshot(|s| s.module_online_states.get(&race_mid).copied()),
        Some(true),
        "DB online state must stay true when mining deactivation errors"
    );
    let direct_stop_err = stop_cycles_before_offline_commit(
        &ctx,
        Some(&race_sys),
        char_id,
        ship_id,
        race_mid,
        &[race_mid],
        &mut mining_fail_set,
        &mut actor_fail_set,
        &mut fail_rem,
    )
    .await
    .expect_err("direct stop_cycles_before_offline_commit must propagate mining error");
    assert!(!direct_stop_err.code.is_empty());
    assert!(
        !mining_fail_set.contains(&race_mid),
        "failed mining deactivation must NOT insert module into stopped_mining_mods"
    );
    let _ = race_sys.remove_mining_cycle_sync(race_mid);

    // GH1509-T1-R3-02 (2): Concurrent cycle restart between pre-commit stop and DB commit must
    // still be cleared by the post-commit sweep so no offline module keeps an active cycle.
    for _ in 0..8 {
        ctx.db.with_mut_snapshot(|snap| {
            snap.module_online_states.insert(race_mid, true);
        });
        ctx.invalidate_ship_fitting(ship_id);
        race_sys.add_module_cycle(add_cycle(race_mid)).await.unwrap();
        let prep_race =
            prepare_dogma_take_module_offline(&ctx, &space_sess, char_id, ship_id, race_mid)
                .await
                .expect("prepare TOCTOU race");
        let done_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_clone = std::sync::Arc::clone(&done_flag);
        let racer_sys = race_sys.clone();
        let racer_ctx = ctx.clone();
        let race_cycle = add_cycle(race_mid);
        let racer = tokio::spawn(async move {
            while !done_clone.load(std::sync::atomic::Ordering::Relaxed) {
                let is_still_online = racer_ctx
                    .db
                    .with_snapshot(|s| s.module_online_states.get(&race_mid).copied().unwrap_or(false));
                if is_still_online {
                    let _ = racer_sys.add_module_cycle(race_cycle.clone()).await;
                }
                tokio::task::yield_now().await;
            }
        });
        let res =
            commit_dogma_take_module_offline(&ctx, &space_sess, char_id, ship_id, race_mid, prep_race)
                .await;
        done_flag.store(true, std::sync::atomic::Ordering::Relaxed);
        racer.await.unwrap();
        if res.is_ok() {
            assert_eq!(
                ctx.db.with_snapshot(|s| s.module_online_states.get(&race_mid).copied()),
                Some(false)
            );
            assert!(
                !race_sys.has_active_module_cycle_sync(ship_id, race_mid),
                "post-commit sweep must leave zero active actor cycles on an offlined module"
            );
        }
    }
}
