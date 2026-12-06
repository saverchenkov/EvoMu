#![forbid(unsafe_code)]

use super::*;
use eve_db::{InventoryFlag, InventoryItemRecord, VirtualServerClock, WorldRepository};
use eve_dogma::{FittedModule, ModuleState, ShipFittingEngine};
use eve_proto::PyRep;
use eve_sde::{InvType, SdeRegistry};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn custom_inv_type(
    sde: &SdeRegistry,
    type_id: u32,
    group_id: u32,
    category_id: u32,
    name: &str,
    attrs: &[(u16, f64)],
    effects: &[u16],
) -> InvType {
    let mut t = sde.types.get(&587).expect("seed type").clone();
    t.type_id = type_id;
    t.group_id = group_id;
    t.category_id = category_id;
    t.name = name.into();
    t.default_attributes.clear();
    for &(k, v) in attrs {
        t.default_attributes.insert(k, v);
    }
    t.effect_ids = effects.to_vec();
    t
}

fn test_ctx_with_custom<F: FnOnce(&mut SdeRegistry)>(mutate_sde: F) -> ServerContext {
    let mut sde = (*shared_sde()).clone();
    mutate_sde(&mut sde);
    let db = Arc::new(WorldRepository::with_demo_seed());
    let ctx = ServerContext::with_sde_and_repository(Arc::new(sde), db);
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    ctx
}

#[test]
fn overload_multiplier_avoids_double_application_for_category5_effects() {
    let ctx = test_ctx_with_custom(|sde| {
        let mut eff = sde.effects.values().next().expect("seed effect").clone();
        eff.effect_id = 65_001;
        eff.name = "overloadTestEffect".into();
        eff.effect_category = 5;
        sde.effects.insert(65_001, eff);
    });

    let plain_mod = custom_inv_type(&ctx.sde, 990_101, 62, 7, "Plain Armor Repairer", &[], &[11]);
    let cat5_mod = custom_inv_type(&ctx.sde, 990_102, 62, 7, "Cat5 Armor Repairer", &[], &[11, 65_001]);

    assert!(!has_category5_overload(&plain_mod, &ctx.sde));
    assert!(has_category5_overload(&cat5_mod, &ctx.sde));

    assert!((compute_overload_multiplier(false, &plain_mod, &ctx.sde) - 1.0).abs() < 1e-9);
    assert!((compute_overload_multiplier(true, &plain_mod, &ctx.sde) - 1.20).abs() < 1e-9);
    assert!((compute_overload_multiplier(true, &cat5_mod, &ctx.sde) - 1.0).abs() < 1e-9);
}

#[test]
fn prepare_ancillary_module_handles_asb_and_aar_fueled_and_unfueled_states() {
    let ctx = test_ctx_with_custom(|sde| {
        sde.types.insert(
            990_201,
            custom_inv_type(
                sde,
                990_201,
                1156,
                7,
                "Medium Ancillary Shield Booster",
                &[(6, 120.0), (73, 4_000.0)],
                &[13],
            ),
        );
        sde.types.insert(
            990_202,
            custom_inv_type(
                sde,
                990_202,
                1199,
                7,
                "Medium Ancillary Armor Repairer",
                &[(6, 80.0), (56, 4.0), (73, 5_000.0), (84, 150.0)],
                &[11],
            ),
        );
        sde.types.insert(
            990_203,
            custom_inv_type(
                sde,
                990_203,
                1698,
                7,
                "Medium Ancillary Remote Armor Repairer",
                &[(6, 90.0), (56, 4.0), (73, 5_000.0), (84, 120.0)],
                &[12],
            ),
        );
    });

    let char_id = 95_000_001;
    let ship_id = 1_000_950_001;
    let asb_id = 1_000_950_002;
    let cap_charge_id = 1_000_950_003;
    let aar_id = 1_000_950_004;
    let paste_id = 1_000_950_005;
    let raar_id = 1_000_950_006;

    let mut fit = ShipFittingEngine::from_sde(ship_id, 587, &ctx.sde);
    fit.modules.insert(
        asb_id,
        FittedModule {
            item_id: asb_id,
            type_id: 990_201,
            flag_id: InventoryFlag::MedSlot0 as u16,
            state: ModuleState::Active,
            charge_type_id: Some(11283),
            charge_quantity: 1,
            damage_hp: 0.0,
            max_hp: 40.0,
            dynamic_attribute_overrides: HashMap::new(),
        },
    );
    fit.modules.insert(
        aar_id,
        FittedModule {
            item_id: aar_id,
            type_id: 990_202,
            flag_id: InventoryFlag::LoSlot0 as u16,
            state: ModuleState::Active,
            charge_type_id: Some(28668),
            charge_quantity: 4,
            damage_hp: 0.0,
            max_hp: 40.0,
            dynamic_attribute_overrides: HashMap::new(),
        },
    );
    fit.modules.insert(
        raar_id,
        FittedModule {
            item_id: raar_id,
            type_id: 990_203,
            flag_id: InventoryFlag::HiSlot0 as u16,
            state: ModuleState::Active,
            charge_type_id: None,
            charge_quantity: 0,
            damage_hp: 0.0,
            max_hp: 40.0,
            dynamic_attribute_overrides: HashMap::new(),
        },
    );
    fit.recalculate_stats(&ctx.sde);

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            cap_charge_id,
            InventoryItemRecord {
                item_id: cap_charge_id,
                type_id: 11283,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::MedSlot0,
                quantity: 1,
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            paste_id,
            InventoryItemRecord {
                item_id: paste_id,
                type_id: 28668,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::LoSlot0,
                quantity: 4,
                singleton: false,
                ..Default::default()
            },
        );
    });

    let asb_type = ctx.sde.types.get(&990_201).unwrap();
    // 1st ASB cycle consumes the single cap booster charge -> 0.0 cap_need, charge removed
    let prep1 = prepare_ancillary_module(
        &ctx,
        ship_id,
        asb_id,
        InventoryFlag::MedSlot0 as u16,
        asb_type,
        &fit,
        false,
        120.0,
        0.0,
        0.0,
        1.0,
    );
    assert!(prep1.is_asb);
    assert!((prep1.cap_need - 0.0).abs() < 1e-6);
    assert!((prep1.asb_fallback_cap_need - 120.0).abs() < 1e-6);
    assert!(ctx.db.with_snapshot(|s| !s.items.contains_key(&cap_charge_id)));

    // 2nd ASB cycle is unfueled -> falls back to asb_fallback_cap_need (120.0)
    let prep2 = prepare_ancillary_module(
        &ctx,
        ship_id,
        asb_id,
        InventoryFlag::MedSlot0 as u16,
        asb_type,
        &fit,
        false,
        120.0,
        0.0,
        0.0,
        1.0,
    );
    assert!((prep2.cap_need - 120.0).abs() < 1e-6);

    // 1st AAR cycle consumes 4 Nanite Repair Paste -> 3x armor repair (450.0)
    let aar_type = ctx.sde.types.get(&990_202).unwrap();
    let aar_fueled = prepare_ancillary_module(
        &ctx,
        ship_id,
        aar_id,
        InventoryFlag::LoSlot0 as u16,
        aar_type,
        &fit,
        false,
        80.0,
        150.0,
        0.0,
        1.0,
    );
    assert!(aar_fueled.is_aar);
    assert_eq!(aar_fueled.aar_paste_rate, 4);
    assert!((aar_fueled.armor_repair_amount - 450.0).abs() < 1e-6);

    // 2nd AAR cycle is unfueled -> 1x armor repair (150.0)
    let aar_unfueled = prepare_ancillary_module(
        &ctx,
        ship_id,
        aar_id,
        InventoryFlag::LoSlot0 as u16,
        aar_type,
        &fit,
        false,
        80.0,
        150.0,
        0.0,
        1.0,
    );
    assert!((aar_unfueled.armor_repair_amount - 150.0).abs() < 1e-6);

    // Unfueled Remote Ancillary Armor Repairer (group 1698) -> 1x remote_armor_amount
    let raar_type = ctx.sde.types.get(&990_203).unwrap();
    let raar_prep = prepare_ancillary_module(
        &ctx,
        ship_id,
        raar_id,
        InventoryFlag::HiSlot0 as u16,
        raar_type,
        &fit,
        false,
        90.0,
        0.0,
        120.0,
        1.0,
    );
    assert!(raar_prep.is_aar);
    assert!((raar_prep.remote_armor_amount - 120.0).abs() < 1e-6);
}

#[tokio::test]
async fn handle_active_overload_toggle_and_nanite_lockout_check() {
    let ctx = test_ctx_with_custom(|_| {});
    let char_id = 95_000_010;
    let sys_id = 30_000_142;
    let ship_id = 1_000_950_010;
    let mod_id = 1_000_950_011;
    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = char_id as u64;
        snap.characters.insert(char_id, ch);
        snap.accounts.insert(
            format!("user_{char_id}"),
            eve_db::AccountRecord {
                user_id: char_id as u64,
                username: format!("user_{char_id}"),
                password_token: String::new(),
                role: 0,
                banned_until_unix: None,
                ban_reason: None,
            },
        );
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_id,
            InventoryItemRecord {
                item_id: mod_id,
                type_id: 439,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::MedSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(mod_id, true);
    });
    let _ = ctx
        .db
        .acquire_online_lock(char_id as u64, char_id as u64, Some(char_id), true, ctx.now_unix_secs());

    let sys = ctx.systems.get_or_spawn(sys_id);
    assert!(check_nanite_repair_overheat_lockout(&sys, ship_id, mod_id, "Overload", ModuleState::Online).is_ok());

    let mut fit = ShipFittingEngine::from_sde(ship_id, 587, &ctx.sde);
    fit.modules.insert(
        mod_id,
        FittedModule {
            item_id: mod_id,
            type_id: 439,
            flag_id: InventoryFlag::MedSlot0 as u16,
            state: ModuleState::Online,
            charge_type_id: None,
            charge_quantity: 0,
            damage_hp: 0.0,
            max_hp: 40.0,
            dynamic_attribute_overrides: HashMap::new(),
        },
    );
    fit.recalculate_stats(&ctx.sde);

    let rep_pre = handle_active_overload_toggle(&ctx, &sys, char_id, ship_id, mod_id, fit.clone(), false).await;
    assert_eq!(rep_pre.dict_get("moduleID").and_then(|v| v.as_i64()), Some(mod_id));
    assert_eq!(rep_pre.dict_get("overloaded").and_then(|v| v.as_bool()), Some(true));
    let overheat_notes = ctx.drain_notifications_for_char(char_id);
    assert!(
        overheat_notes.iter().any(|n| {
            n.event == "OnHeatAdded"
                && n.args == vec![PyRep::Integer(1176), PyRep::Integer(mod_id)]
        }),
        "expected OnHeatAdded([1176, mod_id]), got: {overheat_notes:?}"
    );
    assert_eq!(
        ctx.fit(char_id, ship_id).unwrap().modules[&mod_id].state,
        ModuleState::Overloaded
    );

    let rep_active = handle_active_overload_toggle(&ctx, &sys, char_id, ship_id, mod_id, fit, true).await;
    assert_eq!(rep_active.dict_get("overloaded").and_then(|v| v.as_bool()), Some(true));
}

#[test]
fn rack_heat_mapping_covers_hi_med_low_slots_and_db_fallback() {
    assert_eq!(rack_index_for_flag(InventoryFlag::HiSlot0 as u16), Some(0));
    assert_eq!(rack_index_for_flag(InventoryFlag::HiSlot7 as u16), Some(0));
    assert_eq!(rack_index_for_flag(InventoryFlag::MedSlot0 as u16), Some(1));
    assert_eq!(rack_index_for_flag(InventoryFlag::MedSlot7 as u16), Some(1));
    assert_eq!(rack_index_for_flag(InventoryFlag::LoSlot0 as u16), Some(2));
    assert_eq!(rack_index_for_flag(InventoryFlag::LoSlot7 as u16), Some(2));
    assert_eq!(rack_index_for_flag(InventoryFlag::Cargo as u16), None);

    assert_eq!(rack_heat_attr_id_for_rack(0), 1175);
    assert_eq!(rack_heat_attr_id_for_rack(1), 1176);
    assert_eq!(rack_heat_attr_id_for_rack(2), 1177);
    assert_eq!(rack_heat_attr_id_for_flag(InventoryFlag::HiSlot2 as u16), 1175);
    assert_eq!(rack_heat_attr_id_for_flag(InventoryFlag::MedSlot3 as u16), 1176);
    assert_eq!(rack_heat_attr_id_for_flag(InventoryFlag::LoSlot4 as u16), 1177);

    let ctx = test_ctx_with_custom(|_| {});
    let ship_id = 1_000_956_001i64;
    let mod_hi_fit = 1_000_956_002i64;
    let mod_med_db_only = 1_000_956_003i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            mod_med_db_only,
            InventoryItemRecord {
                item_id: mod_med_db_only,
                type_id: 439,
                owner_id: 95_600_001,
                location_id: ship_id,
                flag: InventoryFlag::MedSlot1,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });

    let mut fit = ShipFittingEngine::from_sde(ship_id, 587, &ctx.sde);
    fit.modules.insert(
        mod_hi_fit,
        FittedModule {
            item_id: mod_hi_fit,
            type_id: 3041,
            flag_id: InventoryFlag::HiSlot0 as u16,
            state: ModuleState::Online,
            charge_type_id: None,
            charge_quantity: 0,
            damage_hp: 0.0,
            max_hp: 40.0,
            dynamic_attribute_overrides: HashMap::new(),
        },
    );
    assert_eq!(resolve_module_heat_id(&ctx, &fit, mod_hi_fit), 1175);
    assert_eq!(resolve_module_heat_id(&ctx, &fit, mod_med_db_only), 1176);
}

#[tokio::test]
async fn ancillary_overload_lockout_and_rack_heat_mutants() {
    use crate::rng::{MechanicRng, TEST_MODE_DEFAULT_SEED};
    use crate::services::inventory_fitting::fitting_mining_lasers::compute_nanite_repair_params;
    use crate::services::tactical_module_mechanics::{
        apply_overheat_rack_and_damage_on_cycle, deduct_paste_from_cargo_in_snap,
        evaluate_ship_thermodynamics, refund_paste_to_cargo_capped_in_snap,
        ship_free_cargo_m3_in_snap, step_rack_heat_per_tick, RACK_HEAT_ATTR_IDS,
    };
    use crate::system_actor::{ActiveModuleCycle, ActiveNaniteRepair};
    use eve_db::TrainedSkillRecord;

    let ctx = test_ctx_with_custom(|sde| {
        sde.types.insert(
            990_301,
            custom_inv_type(sde, 990_301, 1697, 7, "Capital ASB", &[(6, 100.0), (73, 4_000.0)], &[13]),
        );
        sde.types.insert(
            990_302,
            custom_inv_type(sde, 990_302, 1698, 7, "Remote AAR", &[(6, 90.0), (56, 2.6), (73, 5_000.0), (84, 200.0)], &[13]),
        );
        sde.types.insert(
            990_303,
            custom_inv_type(sde, 990_303, 1199, 7, "Clamp AAR", &[(6, 50.0), (56, 0.0), (84, 100.0)], &[13]),
        );
        sde.types.insert(
            990_304,
            custom_inv_type(sde, 990_304, 1199, 7, "Default Rate AAR", &[(6, 50.0), (84, 100.0)], &[13]),
        );
        sde.types.insert(
            990_305,
            custom_inv_type(
                sde,
                990_305,
                62,
                7,
                "Plain Thermal Laser",
                &[(6, 30.0), (73, 1_000.0), (1180, 0.05), (1211, 20.0), (attr_ids::HP_STRUCT, 40.0)],
                &[11],
            ),
        );
    })
    .with_seeded_rng(TEST_MODE_DEFAULT_SEED);

    // 1. Overloaded non-cat5 ancillary AAR vs non-ancillary plain module & group 1697/1698 & paste rounding/clamping
    let char_id = 95_000_077;
    let ship_id = 1_000_950_077;
    let mod_cap_asb = 1_000_950_078;
    let mod_raar = 1_000_950_079;
    let mod_clamp_aar = 1_000_950_080;
    let mod_default_aar = 1_000_950_081;
    let mod_plain = 1_000_950_082;
    let paste_raar = 1_000_950_083;
    let paste_clamp = 1_000_950_084;
    let cap_charge = 1_000_950_085;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = char_id as u64;
        snap.characters.insert(char_id, ch);
        let mk = |item_id, type_id, flag, qty, singleton| InventoryItemRecord {
            item_id,
            type_id,
            owner_id: char_id,
            location_id: ship_id,
            flag,
            quantity: qty,
            singleton,
            version: 1,
            dynamic_attributes: HashMap::new(),
            source_mutaplasmid_id: None,
            insured_payout_isk: 0.0,
            is_blueprint_copy: false,
            blueprint_runs_remaining: None,
        };
        snap.items.insert(ship_id, InventoryItemRecord {
            location_id: 60_003_760,
            ..mk(ship_id, 587, InventoryFlag::Hangar, 1, true)
        });
        snap.items.insert(mod_cap_asb, mk(mod_cap_asb, 990_301, InventoryFlag::MedSlot0, 1, true));
        snap.items.insert(cap_charge, mk(cap_charge, 32014, InventoryFlag::MedSlot0, 1, false));
        snap.items.insert(mod_raar, mk(mod_raar, 990_302, InventoryFlag::HiSlot0, 1, true));
        // Exact rounded paste threshold: round(2.6) = 3; seed 3 so fueled succeeds and removes stack
        snap.items.insert(paste_raar, mk(paste_raar, 28668, InventoryFlag::HiSlot0, 3, false));
        snap.items.insert(mod_clamp_aar, mk(mod_clamp_aar, 990_303, InventoryFlag::LoSlot0, 1, true));
        // Quantity 0 fails >= 1 check after max(1.0) clamp
        snap.items.insert(paste_clamp, mk(paste_clamp, 28668, InventoryFlag::LoSlot0, 0, false));
        snap.items.insert(mod_default_aar, mk(mod_default_aar, 990_304, InventoryFlag::LoSlot1, 1, true));
        snap.items.insert(mod_plain, mk(mod_plain, 990_305, InventoryFlag::HiSlot1, 1, true));
    });

    let mut fit = ShipFittingEngine::from_sde(ship_id, 587, &ctx.sde);
    for (mid, tid, flag, charge) in [
        (mod_cap_asb, 990_301, InventoryFlag::MedSlot0 as u16, Some(32014)),
        (mod_raar, 990_302, InventoryFlag::HiSlot0 as u16, Some(28668)),
        (mod_clamp_aar, 990_303, InventoryFlag::LoSlot0 as u16, Some(28668)),
        (mod_default_aar, 990_304, InventoryFlag::LoSlot1 as u16, None),
        (mod_plain, 990_305, InventoryFlag::HiSlot1 as u16, None),
    ] {
        fit.modules.insert(
            mid,
            FittedModule {
                item_id: mid,
                type_id: tid,
                flag_id: flag,
                state: ModuleState::Online,
                charge_type_id: charge,
                charge_quantity: 1,
                damage_hp: 0.0,
                max_hp: 40.0,
                dynamic_attribute_overrides: HashMap::new(),
            },
        );
    }
    fit.recalculate_stats(&ctx.sde);

    // Group 1697 fueled -> cap_need 0.0; second call unfueled -> fallback cap_need 100.0
    let p_asb_fueled = prepare_ancillary_module(
        &ctx, ship_id, mod_cap_asb, InventoryFlag::MedSlot0 as u16,
        ctx.sde.types.get(&990_301).unwrap(), &fit, false, 100.0, 0.0, 0.0, 1.0,
    );
    assert!(p_asb_fueled.is_asb && (p_asb_fueled.cap_need - 0.0).abs() < 1e-6);
    assert!((p_asb_fueled.asb_fallback_cap_need - 100.0).abs() < 1e-6);
    let p_asb_unfueled = prepare_ancillary_module(
        &ctx, ship_id, mod_cap_asb, InventoryFlag::MedSlot0 as u16,
        ctx.sde.types.get(&990_301).unwrap(), &fit, false, 100.0, 0.0, 0.0, 1.0,
    );
    assert!((p_asb_unfueled.cap_need - 100.0).abs() < 1e-6);

    // Group 1698 fueled: paste rate round(2.6)=3, remote_armor_amount = 3.0 * initial_remote_armor (armor_repair_amount untouched)
    let p_raar = prepare_ancillary_module(
        &ctx, ship_id, mod_raar, InventoryFlag::HiSlot0 as u16,
        ctx.sde.types.get(&990_302).unwrap(), &fit, false, 90.0, 12.0, 200.0, 1.0,
    );
    assert!(p_raar.is_aar && !p_raar.is_asb);
    assert_eq!(p_raar.aar_paste_rate, 3);
    assert!((p_raar.remote_armor_amount - 600.0).abs() < 1e-6);
    assert!((p_raar.armor_repair_amount - 12.0).abs() < 1e-6);
    assert!(ctx.db.with_snapshot(|s| !s.items.contains_key(&paste_raar)));

    // Group 1199 clamp 0.0 -> max(1.0) = 1, qty=0 unfueled -> base * overload_mult (1.20) = 120.0
    let p_clamp = prepare_ancillary_module(
        &ctx, ship_id, mod_clamp_aar, InventoryFlag::LoSlot0 as u16,
        ctx.sde.types.get(&990_303).unwrap(), &fit, true, 50.0, 100.0, 0.0, 1.20,
    );
    assert_eq!(p_clamp.aar_paste_rate, 1);
    assert!((p_clamp.armor_repair_amount - 120.0).abs() < 1e-6);

    // Missing attr 56 defaults to 4
    let p_def = prepare_ancillary_module(
        &ctx, ship_id, mod_default_aar, InventoryFlag::LoSlot1 as u16,
        ctx.sde.types.get(&990_304).unwrap(), &fit, false, 50.0, 100.0, 0.0, 1.0,
    );
    assert_eq!(p_def.aar_paste_rate, 4);

    // Non-ancillary module returns inputs verbatim
    let p_plain = prepare_ancillary_module(
        &ctx, ship_id, mod_plain, InventoryFlag::HiSlot1 as u16,
        ctx.sde.types.get(&990_305).unwrap(), &fit, false, 30.0, 77.0, 55.0, 1.0,
    );
    assert!(!p_plain.is_asb && !p_plain.is_aar);
    assert!((p_plain.cap_need - 30.0).abs() < 1e-6);
    assert!((p_plain.armor_repair_amount - 77.0).abs() < 1e-6);
    assert!((p_plain.remote_armor_amount - 55.0).abs() < 1e-6);
    assert!((p_plain.aar_base_armor_repair - 0.0).abs() < 1e-6);

    // 2. Nanite repair overheat lockouts (CannotActivateRepairingModule & CannotOverheatWhileRepairing)
    let sys = ctx.systems.get_or_spawn(30_000_142);
    sys.start_nanite_repair(ActiveNaniteRepair {
        char_id,
        ship_id,
        module_id: mod_plain,
        initial_damage_hp: 15.0,
        paste_total_needed: 8,
        paste_consumed_so_far: 0,
        duration_s: 2.0,
        elapsed_s: 0.0,
    })
    .await
    .unwrap();
    assert_eq!(
        check_nanite_repair_overheat_lockout(&sys, ship_id, mod_plain, "Activate", ModuleState::Online)
            .unwrap_err()
            .code,
        "CannotActivateRepairingModule"
    );
    assert_eq!(
        check_nanite_repair_overheat_lockout(&sys, ship_id, mod_raar, "Overload", ModuleState::Online)
            .unwrap_err()
            .code,
        "CannotOverheatWhileRepairing"
    );
    assert_eq!(
        check_nanite_repair_overheat_lockout(&sys, ship_id, mod_raar, "Activate", ModuleState::Overloaded)
            .unwrap_err()
            .code,
        "CannotOverheatWhileRepairing"
    );
    assert!(check_nanite_repair_overheat_lockout(&sys, ship_id, mod_raar, "Activate", ModuleState::Online).is_ok());

    // 3. compute_nanite_repair_params + cargo paste deduct & capped refund
    assert_eq!(compute_nanite_repair_params(None, 0.0, 40.0, 0, 0, 0).0, 0);
    let (p_tiny, r_tiny, d_tiny) = compute_nanite_repair_params(None, 0.001, 40.0, 0, 5, 0);
    assert_eq!(p_tiny, 1);
    assert!((r_tiny - 10.0).abs() < 1e-6);
    assert!((d_tiny - 1.0).abs() < 1e-6);
    let (p_scaled, r_scaled, d_scaled) = compute_nanite_repair_params(None, 40.0, 40.0, 0, 5, 5);
    assert_eq!(p_scaled, 15); // ceil(40 * 0.5 * 0.75) = 15
    assert!((r_scaled - 20.0).abs() < 1e-6);
    assert!((d_scaled - 2.0).abs() < 1e-6);

    ctx.db.with_mut_snapshot(|snap| {
        let ship_cap = snap.items[&ship_id].type_id;
        let hull_cap = ctx.sde.types[&ship_cap].capacity;
        let free0 = ship_free_cargo_m3_in_snap(snap, &ctx.sde, ship_id);
        assert!((free0 - hull_cap).abs() < 1e-6);
        // Zero/negative refund no-op
        assert_eq!(refund_paste_to_cargo_capped_in_snap(snap, &ctx.sde, char_id, ship_id, 0), 0);
        // Occupy cargo with tritanium (tid 34, 0.01 m3) leaving room for only ~5 paste units
        let paste_vol = ctx.sde.types.get(&28668).map(|t| t.volume.max(1e-6)).unwrap_or(0.01);
        let fill_qty = ((hull_cap - 5.0 * paste_vol) / 0.01).floor().max(0.0) as i32;
        snap.items.insert(1_000_950_090, InventoryItemRecord {
            item_id: 1_000_950_090,
            type_id: 34,
            owner_id: char_id,
            location_id: ship_id,
            flag: InventoryFlag::Cargo,
            quantity: fill_qty,
            singleton: false,
            version: 1,
            dynamic_attributes: HashMap::new(),
            source_mutaplasmid_id: None,
            insured_payout_isk: 0.0,
            is_blueprint_copy: false,
            blueprint_runs_remaining: None,
        });
        let free1 = ship_free_cargo_m3_in_snap(snap, &ctx.sde, ship_id);
        let expected_fit = ((free1 + 1e-9) / paste_vol).floor().max(0.0) as i32;
        assert_eq!(
            refund_paste_to_cargo_capped_in_snap(snap, &ctx.sde, char_id, ship_id, 100),
            expected_fit
        );
        // Partial deduct removes only needed units, full deduct removes stack
        assert_eq!(deduct_paste_from_cargo_in_snap(snap, char_id, ship_id, 2), 2);
        assert_eq!(
            refund_paste_to_cargo_capped_in_snap(snap, &ctx.sde, char_id, ship_id, 1),
            1
        );
    });

    // 4. evaluate_ship_thermodynamics + step_rack_heat_per_tick + apply_overheat_rack_and_damage_on_cycle
    let def_eval = evaluate_ship_thermodynamics(ship_id, &None, &None);
    assert!((def_eval.slot_ratio - 1.0).abs() < 1e-9);
    let missing_eval = evaluate_ship_thermodynamics(9_999_999, &Some(Arc::clone(&ctx.sde)), &Some(Arc::clone(&ctx.db)));
    assert!((missing_eval.slot_ratio - 1.0).abs() < 1e-9);

    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(char_id).or_default().insert(28164, TrainedSkillRecord {
            type_id: 28164,
            level: 5,
            skill_points: 256_000.0,
        });
        // Mark mod_cap_asb offline so slot_ratio counts only online hi/mid/low modules
        snap.module_online_states.insert(mod_cap_asb, false);
        // Seed legacy dynamic_attributes rack heat on ship for migration check
        let sh = snap.items.get_mut(&ship_id).unwrap();
        sh.dynamic_attributes.insert(RACK_HEAT_ATTR_IDS[0], 0.90);
        sh.dynamic_attributes.insert(RACK_HEAT_ATTR_IDS[1], 0.0);
        sh.dynamic_attributes.insert(RACK_HEAT_ATTR_IDS[2], 1.5);
    });
    let real_eval = evaluate_ship_thermodynamics(ship_id, &Some(Arc::clone(&ctx.sde)), &Some(Arc::clone(&ctx.db)));
    assert!(real_eval.slot_ratio > 0.0 && real_eval.slot_ratio <= 1.0);

    let mut rack_map = HashMap::new();
    let cycle_hi = ActiveModuleCycle {
        ship_id,
        module_id: mod_plain,
        module_type_id: 990_305,
        is_overloaded: true,
        rack_idx: 0,
        heat_damage_per_cycle: 20.0,
        ..Default::default()
    };
    let cycle_rack_clamp = ActiveModuleCycle {
        ship_id,
        module_id: mod_clamp_aar,
        module_type_id: 990_303,
        is_overloaded: true,
        rack_idx: 9, // clamps via .min(2) into low rack (idx 2)
        heat_damage_per_cycle: 0.0,
        ..Default::default()
    };
    // dt <= 0 / NaN are no-ops
    step_rack_heat_per_tick(&mut rack_map, &[cycle_hi.clone()], &Some(Arc::clone(&ctx.sde)), &Some(Arc::clone(&ctx.db)), 0.0);
    assert!(rack_map.is_empty());
    step_rack_heat_per_tick(&mut rack_map, &[cycle_hi.clone()], &Some(Arc::clone(&ctx.sde)), &Some(Arc::clone(&ctx.db)), f64::NAN);
    assert!(rack_map.is_empty());

    // Normal dt migrates legacy attrs ([0.90, 0.0 removed, 1.5->1.0]) and integrates heating
    step_rack_heat_per_tick(
        &mut rack_map,
        &[cycle_hi.clone(), cycle_rack_clamp],
        &Some(Arc::clone(&ctx.sde)),
        &Some(Arc::clone(&ctx.db)),
        1.0,
    );
    assert!(rack_map[&ship_id][0] >= 0.90);
    assert!((rack_map[&ship_id][1] - 0.0).abs() < 1e-9);
    assert!(ctx.db.with_snapshot(|s| !s.items[&ship_id].dynamic_attributes.contains_key(&RACK_HEAT_ATTR_IDS[0])));

    // Large cooling dt drops idle ship rack heat below 1e-6 threshold and clears transient attrs
    step_rack_heat_per_tick(&mut rack_map, &[], &Some(Arc::clone(&ctx.sde)), &Some(Arc::clone(&ctx.db)), 10_000.0);
    assert!(!rack_map.contains_key(&ship_id));
    assert!(ctx.db.with_snapshot(|s| !s.transient_item_attributes.contains_key(&ship_id)));

    // Set max rack heat on high rack (`0`) and trigger deterministic burnout on adjacent high slot (`mod_raar`)
    ctx.db.with_mut_snapshot(|snap| {
        snap.transient_item_attributes.entry(ship_id).or_default().insert(RACK_HEAT_ATTR_IDS[0], 1.0);
        // Set existing high damage on mod_raar (26.0 + eff_dmg 15.0 = 41.0 >= 40.0 -> burns out neighbor)
        snap.items.get_mut(&mod_raar).unwrap().dynamic_attributes.insert(attr_ids::DAMAGE, 26.0);
    });
    let rng = Arc::new(MechanicRng::seeded(TEST_MODE_DEFAULT_SEED));
    let mut burned_out = false;
    let mut burned_ship_modules = Vec::new();
    for _ in 0..12 {
        apply_overheat_rack_and_damage_on_cycle(
            &cycle_hi,
            &mut rack_map,
            &Some(Arc::clone(&ctx.sde)),
            &Some(Arc::clone(&ctx.db)),
            &Some(Arc::clone(&rng)),
            &mut burned_out,
            &mut burned_ship_modules,
        );
    }
    assert!(burned_out || !burned_ship_modules.is_empty(), "seeded heat propagation should burn at least one high-rack module");
    // Mid-rack and low-rack modules must NOT take high-rack overflow heat damage
    assert!(ctx.db.with_snapshot(|s| !s.items[&mod_clamp_aar].dynamic_attributes.contains_key(&attr_ids::DAMAGE)));
}

#[test]
fn can_overload_module_and_burnout_guards_enforce_cat5_thermo_and_damage() {
    let ctx = test_ctx_with_custom(|sde| {
        let mut eff = sde.effects.values().next().expect("seed effect").clone();
        eff.effect_id = 65_002;
        eff.name = "overloadTestEffect".into();
        eff.effect_category = 5;
        sde.effects.insert(65_002, eff);
        sde.types.insert(
            990_901,
            custom_inv_type(sde, 990_901, 55, 7, "Cat5 Autocannon", &[(40, 40.0), (1212, 1.0)], &[12, 65_002]),
        );
        sde.types.insert(
            990_902,
            custom_inv_type(sde, 990_902, 60, 7, "Passive DCU", &[(40, 40.0)], &[11]),
        );
    });
    let char_id = 91_234_500i64;
    // Cat5 + requiredThermoDynamicsSkill (1212) = 1.0
    assert!(!can_overload_module(&ctx, 990_901, 0), "thermo L0 must reject overload");
    assert!(can_overload_module(&ctx, 990_901, 1), "thermo L1 must allow cat5 module");
    // Passive module lacking cat5 effects fails even at Thermo V
    assert!(!can_overload_module(&ctx, 990_902, 5), "passive module must not be overloadable");
    assert!(!can_overload_module(&ctx, 999_999_999, 5), "unknown type must return false");

    assert_eq!(pilot_thermodynamics_level(&ctx, char_id), 0);
    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        snap.characters.insert(char_id, ch);
        snap.skills.entry(char_id).or_default().insert(
            28164,
            eve_db::TrainedSkillRecord {
                type_id: 28164,
                level: 3,
                skill_points: 64_000.0,
            },
        );
    });
    assert_eq!(pilot_thermodynamics_level(&ctx, char_id), 3);

    let mod_id = 91_234_501i64;
    let fm_ok = FittedModule {
        item_id: mod_id,
        type_id: 990_901,
        flag_id: 27,
        state: eve_dogma::ModuleState::Online,
        charge_type_id: None,
        charge_quantity: 0,
        damage_hp: 10.0,
        max_hp: 40.0,
        dynamic_attribute_overrides: HashMap::new(),
    };
    assert!(!is_module_burned_out(&ctx, &fm_ok, mod_id));
    let mut fm_burned = fm_ok.clone();
    fm_burned.damage_hp = 40.0;
    assert!(is_module_burned_out(&ctx, &fm_burned, mod_id));
    ctx.db.with_mut_snapshot(|snap| {
        let mut rec = InventoryItemRecord {
            item_id: mod_id,
            type_id: 990_901,
            owner_id: char_id,
            location_id: 1,
            flag: InventoryFlag::HiSlot0,
            quantity: 1,
            singleton: true,
            ..Default::default()
        };
        rec.dynamic_attributes.insert(eve_sde::attr_ids::DAMAGE, 40.0);
        snap.items.insert(mod_id, rec);
    });
    assert!(is_module_burned_out(&ctx, &fm_ok, mod_id));
}

#[test]
fn check_can_overload_module_and_bank_burnout_guards() {
    let ctx = test_ctx_with_custom(|sde| {
        let mut eff = sde.effects.values().next().expect("seed effect").clone();
        eff.effect_id = 65_001;
        eff.name = "overloadTestEffect".into();
        eff.effect_category = 5;
        sde.effects.insert(65_001, eff);

        let plain = custom_inv_type(sde, 990_911, 62, 7, "Plain Mod", &[(9, 40.0)], &[11]);
        let cat5_l1 = custom_inv_type(
            sde,
            990_912,
            55,
            7,
            "Cat5 Turret L1",
            &[(9, 40.0), (1212, 1.0)],
            &[11, 65_001],
        );
        let cat5_l3 = custom_inv_type(
            sde,
            990_913,
            55,
            7,
            "Cat5 Turret L3",
            &[(9, 40.0), (1212, 3.0)],
            &[11, 65_001],
        );
        sde.types.insert(990_911, plain);
        sde.types.insert(990_912, cat5_l1);
        sde.types.insert(990_913, cat5_l3);
    });

    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(sk) = snap.skills.get_mut(&char_id) {
            sk.remove(&28_164);
        }
    });

    assert_eq!(
        super::check_can_overload_module(&ctx, char_id, 990_999).unwrap_err().code,
        "ModuleNotFound"
    );
    assert_eq!(
        super::check_can_overload_module(&ctx, char_id, 990_911).unwrap_err().code,
        "CannotOverloadModule"
    );
    assert_eq!(
        super::check_can_overload_module(&ctx, char_id, 990_912).unwrap_err().code,
        "DontHaveThermoDynamicsSkillz"
    );

    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(char_id).or_default().insert(
            28_164,
            eve_db::TrainedSkillRecord {
                type_id: 28_164,
                level: 1,
                skill_points: 250.0,
            },
        );
    });
    assert!(super::check_can_overload_module(&ctx, char_id, 990_912).is_ok());
    assert_eq!(
        super::check_can_overload_module(&ctx, char_id, 990_913).unwrap_err().code,
        "DontHaveThermoDynamicsSkillz"
    );

    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.get_mut(&char_id).unwrap().get_mut(&28_164).unwrap().level = 3;
    });
    assert!(super::check_can_overload_module(&ctx, char_id, 990_913).is_ok());

    let mod_a = 91_234_601_i64;
    let mod_b = 91_234_602_i64;
    ctx.db.with_mut_snapshot(|snap| {
        for (id, flag) in [(mod_a, InventoryFlag::HiSlot0), (mod_b, InventoryFlag::HiSlot1)] {
            snap.items.insert(
                id,
                InventoryItemRecord {
                    item_id: id,
                    type_id: 990_912,
                    owner_id: char_id,
                    location_id: ship_id,
                    flag,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
        }
        snap.weapon_banks
            .entry(ship_id)
            .or_default()
            .insert(mod_a, vec![mod_a, mod_b]);
    });
    let fm_ok = FittedModule {
        item_id: mod_a,
        type_id: 990_912,
        flag_id: 27,
        state: eve_dogma::ModuleState::Online,
        charge_type_id: None,
        charge_quantity: 0,
        damage_hp: 0.0,
        max_hp: 40.0,
        dynamic_attribute_overrides: HashMap::new(),
    };
    assert!(super::check_module_or_bank_not_burned_out(&ctx, ship_id, mod_a, &fm_ok).is_ok());

    let mut fm_burned = fm_ok.clone();
    fm_burned.damage_hp = 40.0;
    assert_eq!(
        super::check_module_or_bank_not_burned_out(&ctx, ship_id, mod_a, &fm_burned)
            .unwrap_err()
            .code,
        "ModuleBurnedOut"
    );

    ctx.db.with_mut_snapshot(|snap| {
        snap.items
            .get_mut(&mod_b)
            .unwrap()
            .dynamic_attributes
            .insert(eve_sde::attr_ids::DAMAGE, 40.0);
    });
    assert_eq!(
        super::check_module_or_bank_not_burned_out(&ctx, ship_id, mod_a, &fm_ok)
            .unwrap_err()
            .code,
        "ModuleBurnedOut"
    );
}

#[tokio::test]
async fn overload_propulsion_module_ignores_effect_id_arg_without_target() {
    let ctx = test_ctx_with_custom(|sde| {
        let mut eff = sde.effects.values().next().expect("seed effect").clone();
        eff.effect_id = 3175;
        eff.name = "overloadSelfSpeedBonus".into();
        eff.effect_category = 5;
        sde.effects.insert(3175, eff);

        let mwd = custom_inv_type(
            sde,
            434,
            46,
            7,
            "5MN Microwarpdrive I",
            &[
                (9, 40.0),    // hp
                (6, 5.0),     // capacitorNeed
                (30, 5.0),    // power
                (50, 10.0),   // cpu
                (73, 10_000.0), // duration
                (1212, 1.0),  // Thermodynamics requiredLevel
            ],
            &[13, 3175], // req med slot + cat5 overload
        );
        sde.types.insert(434, mwd);
    });

    let char_id = 95_000_020_i64;
    let sys_id = 30_000_142_u32;
    let ship_id = 1_000_950_020_i64;
    let mod_id = 1_000_950_021_i64;
    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = char_id as u64;
        ch.solar_system_id = sys_id;
        ch.station_id = None;
        ch.structure_id = None;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        snap.skills.entry(char_id).or_default().insert(
            28_164,
            eve_db::TrainedSkillRecord {
                type_id: 28_164,
                level: 3,
                skill_points: 8_000.0,
            },
        );
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_id,
            InventoryItemRecord {
                item_id: mod_id,
                type_id: 434,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::MedSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(mod_id, true);
    });

    let sys = ctx.systems.get_or_spawn(sys_id);
    let _ = sys
        .spawn_ball_with_combat(
            eve_destiny::Ball {
                id: ship_id,
                type_id: 587,
                position: glam::DVec3::ZERO,
                velocity: glam::DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 1.0,
                mass: 1_000_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: eve_destiny::MovementMode::Stop,
            },
            eve_destiny::CombatState {
                capacitor: 500.0,
                max_capacitor: 500.0,
                shield_hp: 400.0,
                max_shield_hp: 400.0,
                armor_hp: 400.0,
                max_armor_hp: 400.0,
                structure_hp: 400.0,
                max_structure_hp: 400.0,
                ..Default::default()
            },
        )
        .await;

    let mut sess = eve_machonet::SessionState::new(9520);
    sess.user_id = Some(char_id as u64);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(1_000_001);
    sess.solar_system_id = Some(sys_id);
    sess.ship_id = Some(ship_id);
    sess.role = eve_machonet::service_roles::ROLE_PLAYER_DEFAULT;

    // #1336 + P1-OVERLOAD-IDLE-PROPULSION-ACTIVATES: client sends dogmaIM.Overload(moduleID, effectID=3175)
    // on an idle MWD; must pre-overload WITHOUT starting an active cycle or draining capacitor.
    let res = crate::services::inventory_fitting::handle(
        &ctx,
        &mut sess,
        None,
        "dogmaIM",
        "Overload",
        &[PyRep::Integer(mod_id), PyRep::Integer(3175)],
        &std::collections::HashMap::new(),
    )
    .await
    .expect("Overload method must dispatch")
    .expect("Overload(moduleID, 3175) must not treat effectID 3175 as a targetID");
    assert_eq!(res.dict_get("overloaded").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(
        ctx.fit(char_id, ship_id).unwrap().modules[&mod_id].state,
        ModuleState::Overloaded
    );
    assert!(
        ctx.db.with_snapshot(|snap| !snap.module_active_states.contains(&mod_id)),
        "pre-overloading an idle MWD must not insert module_active_states"
    );
    let pre_combat = sys.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!((pre_combat.capacitor - 500.0).abs() < 1e-6, "idle Overload must not drain capacitor");

    // Subsequent Activate transitions the pre-overloaded MWD into an active overloaded cycle.
    crate::services::inventory_fitting::handle(
        &ctx,
        &mut sess,
        None,
        "dogmaIM",
        "Activate",
        &[PyRep::Integer(mod_id)],
        &std::collections::HashMap::new(),
    )
    .await
    .expect("Activate method must dispatch")
    .expect("Activate on pre-overloaded MWD must succeed");
    assert!(
        ctx.db.with_snapshot(|snap| snap.module_active_states.contains(&mod_id)),
        "Activate after Overload must start an active cycle"
    );
    assert_eq!(
        ctx.fit(char_id, ship_id).unwrap().modules[&mod_id].state,
        ModuleState::Overloaded
    );

    // Same pre-overload semantics must apply to local armor repairer (523) and shield booster (399).
    for (offset, tid, flag) in [
        (1, 523_u32, InventoryFlag::LoSlot0),
        (2, 399_u32, InventoryFlag::MedSlot1),
    ] {
        let m_id = 88_004_001 + offset;
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                m_id,
                eve_db::InventoryItemRecord {
                    item_id: m_id,
                    type_id: tid,
                    owner_id: char_id,
                    location_id: ship_id,
                    flag,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            snap.module_online_states.insert(m_id, true);
        });
        let ovl = crate::services::inventory_fitting::handle(
            &ctx,
            &mut sess,
            None,
            "dogmaIM",
            "Overload",
            &[PyRep::Integer(m_id)],
            &std::collections::HashMap::new(),
        )
        .await
        .expect("Overload local module dispatches")
        .expect("Overload local module succeeds");
        assert_eq!(ovl.dict_get("overloaded").and_then(|v| v.as_bool()), Some(true));
        assert!(
            ctx.db.with_snapshot(|snap| !snap.module_active_states.contains(&m_id)),
            "pre-overloading idle type {tid} must not activate cycle"
        );
    }
}

#[tokio::test]
async fn idle_hardener_pre_overload_leaves_combat_state_resonances_untouched_until_activate() {
    let ctx = ServerContext::new();
    let char_id = 95_000_030_i64;
    let sys_id = 30_000_142_u32;
    let ship_id = 1_000_950_030_i64;
    let hardener_id = 1_000_950_031_i64;
    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = char_id as u64;
        ch.solar_system_id = sys_id;
        ch.station_id = None;
        ch.structure_id = None;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        snap.skills.entry(char_id).or_default().insert(
            28_164,
            eve_db::TrainedSkillRecord { type_id: 28_164, level: 4, skill_points: 64_000.0 },
        );
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            hardener_id,
            InventoryItemRecord {
                item_id: hardener_id,
                type_id: 2281, // Multispectrum Shield Hardener II
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::MedSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(hardener_id, true);
    });

    let sys = ctx.systems.get_or_spawn(sys_id);
    let _ = sys
        .spawn_ball_with_combat(
            eve_destiny::Ball {
                id: ship_id,
                type_id: 587,
                position: glam::DVec3::ZERO,
                velocity: glam::DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 1.0,
                mass: 1_000_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: eve_destiny::MovementMode::Stop,
            },
            eve_destiny::CombatState {
                capacitor: 500.0,
                max_capacitor: 500.0,
                shield_hp: 400.0,
                max_shield_hp: 400.0,
                armor_hp: 400.0,
                max_armor_hp: 400.0,
                structure_hp: 400.0,
                max_structure_hp: 400.0,
                ..Default::default()
            },
        )
        .await;
    ctx.invalidate_and_push_fit(ship_id);
    let _ = ctx.fit(char_id, ship_id).unwrap();

    let mut sess = eve_machonet::SessionState::new(9530);
    sess.user_id = Some(char_id as u64);
    sess.character_id = Some(char_id);
    sess.solar_system_id = Some(sys_id);
    sess.ship_id = Some(ship_id);
    sess.role = eve_machonet::service_roles::ROLE_PLAYER_DEFAULT;

    // Seed baseline resonances synchronously via Online projection
    let base_res = ctx
        .fit(char_id, ship_id)
        .unwrap()
        .to_projection(ctx.current_fit_rev(ship_id), &ctx.sde)
        .baseline
        .shield_resonance;
    let _ = crate::services::inventory_fitting::handle(
        &ctx,
        &mut sess,
        None,
        "dogmaIM",
        "Overload",
        &[PyRep::Integer(hardener_id)],
        &std::collections::HashMap::new(),
    )
    .await
    .unwrap()
    .expect("idle hardener Overload must succeed");
    let after_pre_fit = ctx.fit(char_id, ship_id).unwrap();
    assert!(after_pre_fit.pending_overload_modules.contains(&hardener_id));
    let pre_proj_res = after_pre_fit
        .to_projection(ctx.current_fit_rev(ship_id), &ctx.sde)
        .baseline
        .shield_resonance;
    assert_eq!(pre_proj_res, base_res, "idle pre-overload must not grant active hardener resonances");

    // StopOverload on idle hardener clears pending overload cleanly
    let stop_res = crate::services::inventory_fitting::handle(
        &ctx,
        &mut sess,
        None,
        "dogmaIM",
        "StopOverload",
        &[PyRep::Integer(hardener_id)],
        &std::collections::HashMap::new(),
    )
    .await
    .unwrap()
    .expect("StopOverload succeeds");
    assert_eq!(stop_res.dict_get("overloaded").and_then(|v| v.as_bool()), Some(false));
    assert!(!ctx.fit(char_id, ship_id).unwrap().pending_overload_modules.contains(&hardener_id));

    // Re-Overload while idle, confirm still inactive, then Activate and verify resonances drop
    let _ = crate::services::inventory_fitting::handle(
        &ctx,
        &mut sess,
        None,
        "dogmaIM",
        "Overload",
        &[PyRep::Integer(hardener_id)],
        &std::collections::HashMap::new(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        ctx.fit(char_id, ship_id)
            .unwrap()
            .to_projection(ctx.current_fit_rev(ship_id), &ctx.sde)
            .baseline
            .shield_resonance,
        base_res
    );

    let _ = crate::services::inventory_fitting::handle(
        &ctx,
        &mut sess,
        None,
        "dogmaIM",
        "Activate",
        &[PyRep::Integer(hardener_id)],
        &std::collections::HashMap::new(),
    )
    .await
    .unwrap()
    .expect("Activate on pre-overloaded hardener must succeed");
    let active_fit = ctx.fit(char_id, ship_id).unwrap();
    assert!(!active_fit.pending_overload_modules.contains(&hardener_id));
    let active_res = active_fit
        .to_projection(ctx.current_fit_rev(ship_id), &ctx.sde)
        .baseline
        .shield_resonance;
    assert!(
        active_res[0] < base_res[0] && active_res[1] < base_res[1],
        "activating overloaded hardener must apply resistance bonuses: base={base_res:?}, active={active_res:?}"
    );
    let cs_after = sys.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!(cs_after.shield_resonance[0] < base_res[0], "live CombatState resonance must update after Activate");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn issue_1509_rt69_eco93_reconcile_avoids_db_write_on_clean_or_stale_cache_and_unifies_hp() {
    let sde = shared_sde();
    let db = Arc::new(WorldRepository::new_empty());
    let char_id = 91_509_001_i64;
    let ship_id = 1_509_000_001_i64;
    let mod_id = 1_509_000_010_i64;
    let sys_id = 30_000_142_u32;
    db.provision_gm_account("rt69_pilot", "pw", char_id, "Rt69Pilot");
    db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_id,
            InventoryItemRecord {
                item_id: mod_id,
                type_id: 439,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::MedSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });
    let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), db);

    // Seed stale cached ModuleState::Active while DB module_active_states is clean.
    let mut fit = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).unwrap();
    fit.modules.get_mut(&mod_id).unwrap().state = ModuleState::Active;
    ctx.store_ship_fitting(ship_id, fit.clone());
    let mut m = fit.modules[&mod_id].clone();

    let commits_before = ctx.db.tx_commit_count();
    let (in_delay, already_active) =
        reconcile_module_active_state(&ctx, ship_id, mod_id, false, false, true, &mut m, &mut fit);
    assert!(!in_delay);
    assert!(!already_active);
    assert_eq!(m.state, ModuleState::Online);
    assert_eq!(fit.modules[&mod_id].state, ModuleState::Online);
    assert_eq!(
        ctx.get_or_rebuild_ship_fitting(char_id, ship_id)
            .unwrap()
            .modules[&mod_id]
            .state,
        ModuleState::Online,
        "RT-69: cached ShipFittingEngine must also clear stale Active -> Online"
    );
    assert_eq!(
        ctx.db.tx_commit_count(),
        commits_before,
        "RT-69: reconciling stale cache when DB has no active state must perform 0 DB writes"
    );

    // When DB DOES hold a stale module_active_states entry, reconcile clears it in 1 DB write.
    ctx.db.with_mut_snapshot(|snap| {
        snap.module_active_states.insert(mod_id);
    });
    let commits_before_clear = ctx.db.tx_commit_count();
    let (in_delay2, already_active2) =
        reconcile_module_active_state(&ctx, ship_id, mod_id, false, false, true, &mut m, &mut fit);
    assert!(!in_delay2);
    assert!(!already_active2);
    assert!(!ctx.db.with_snapshot(|s| s.module_active_states.contains(&mod_id)));
    assert_eq!(ctx.db.tx_commit_count(), commits_before_clear + 1);

    // ECO-93: shared module_structure_hp / is_item_record_burned_out use consistent HP precedence.
    let undamaged = InventoryItemRecord {
        item_id: 1,
        type_id: 999_999,
        ..Default::default()
    };
    assert!((module_structure_hp(&sde, Some(&undamaged), None) - 40.0).abs() < 1e-6);
    assert!(!is_item_record_burned_out(&sde, Some(&undamaged), None));
    let mut burned = undamaged.clone();
    burned.dynamic_attributes.insert(eve_sde::attr_ids::HP_STRUCT, 25.0);
    burned.dynamic_attributes.insert(eve_sde::attr_ids::DAMAGE, 25.0);
    assert!((module_structure_hp(&sde, Some(&burned), None) - 25.0).abs() < 1e-6);
    assert!(is_item_record_burned_out(&sde, Some(&burned), None));
}

#[test]
fn check_can_overload_module_missing_type_emits_module_not_found_facts() {
    use crate::services::account_services::account_services_tests::test_ctx;
    use eve_proto::{ClientError, RejectionFacts, UserErrorKey};

    let ctx = test_ctx();
    let char_id = 92_601_001_i64;
    let overload_err = check_can_overload_module(&ctx, char_id, 999_999_888)
        .expect_err("unknown module type must fail with ModuleNotFound");
    assert_eq!(overload_err.code, "ModuleNotFound");
    let mapping = overload_err.to_client_error_mapped("dogmaIM", "Overload");
    assert!(!mapping.used_unmapped_custom_info_fallback);
    let fr = crate::flight_recorder::FlightRecorder::new();
    let (wire_err, used_fb) = crate::router::rpc_fault_policy::map_call_req_error_with_telemetry(
        &fr,
        Some(char_id),
        "dogmaIM",
        "Overload",
        &overload_err,
    );
    assert!(!used_fb);
    assert_eq!(fr.unmapped_custom_info_fallback_total(), 0);
    assert_eq!(wire_err, mapping.client_error);
    let ClientError::Rejected { key, .. } = mapping.client_error else {
        panic!("expected ClientError::Rejected(ItemNotFound)");
    };
    assert_eq!(key, UserErrorKey::ItemNotFound);
    assert_eq!(
        overload_err
            .rejection_facts()
            .expect("migrated error must carry RejectionFacts"),
        &RejectionFacts::ModuleNotFound {
            module_id: 0,
            owner_entity_id: Some(char_id),
            type_id: Some(999_999_888),
        }
    );
}

