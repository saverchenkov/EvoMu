//! Unit tests for `inventory_fitting` (`csprng_unit_f64`, `invbroker.GetItemDescriptor`, `invbroker.List`, `invbroker.ListByFlags`, `invbroker.Add` for cargo & module fitting, and fallback routing).

use super::*;
use eve_db::{InventoryFlag, InventoryItemRecord, TrainedSkillRecord, WorldRepository};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

#[tokio::test]
async fn inventory_fitting_get_item_descriptor_list_and_add_module_and_cargo() {
    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    let u = csprng_unit_f64(&ctx);
    assert!((0.0..1.0).contains(&u));

    let char_id = 96_500_001i64;
    let station_id = 60_003_760i64;
    let ship_id = 96_500_100i64;
    let mod_id = 96_500_200i64;
    let cargo_id = 96_500_300i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = 1;
        ch.name = "InvFitPilot".into();
        ch.corporation_id = 1_000_009;
        ch.station_id = Some(station_id);
        ch.solar_system_id = 30_000_142;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        let sk = snap.skills.entry(char_id).or_default();
        for sid in [3300_u32, 3302] {
            sk.insert(
                sid,
                eve_db::TrainedSkillRecord {
                    type_id: sid,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }

        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587, // Rifter
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_id,
            InventoryItemRecord {
                item_id: mod_id,
                type_id: 484, // 125mm Gatling AutoCannon I
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            cargo_id,
            InventoryItemRecord {
                item_id: cargo_id,
                type_id: 34, // Tritanium
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 500,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        for &sk in &[3300u32, 3302, 3318, 3392, 3426] {
            snap.skills.entry(char_id).or_default().insert(
                sk,
                TrainedSkillRecord {
                    type_id: sk,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }
    });

    let mut session = SessionState::default();
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.corporation_id = Some(1_000_009);
    session.station_id = Some(station_id);
    session.solar_system_id = Some(30_000_142);
    session.ship_id = Some(ship_id);

    // 1. GetItemDescriptor
    let desc = handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "GetItemDescriptor",
        &[],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("GetItemDescriptor ok");
    assert_ne!(desc, PyRep::None);

    // 2. List & ListByFlags
    let list_res = handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "List",
        &[PyRep::Integer(InventoryFlag::Hangar as i64)],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("List ok");
    assert_ne!(list_res, PyRep::None);

    let list_flags_res = handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "ListByFlags",
        &[PyRep::List(vec![PyRep::Integer(InventoryFlag::Hangar as i64)])],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("ListByFlags ok");
    assert_ne!(list_flags_res, PyRep::None);

    // 3. Add module to HiSlot0 (flag 27)
    let fit_res = handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "Add",
        &[
            PyRep::Integer(mod_id),
            PyRep::Integer(ship_id),
            PyRep::Integer(InventoryFlag::HiSlot0 as i64),
        ],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("Add module ok");
    assert_ne!(fit_res, PyRep::None);
    let mod_loc = ctx
        .db
        .with_snapshot(|s| s.items.get(&mod_id).map(|i| (i.location_id, i.flag)));
    assert_eq!(mod_loc, Some((ship_id, InventoryFlag::HiSlot0)));

    // 4. Add split stack of Tritanium to ship Cargo (flag 5)
    let mut kwargs = HashMap::new();
    kwargs.insert("qty".into(), PyRep::Integer(200));
    let cargo_res = handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "Add",
        &[
            PyRep::Integer(cargo_id),
            PyRep::Integer(ship_id),
            PyRep::Integer(InventoryFlag::Cargo as i64),
        ],
        &kwargs,
    )
    .await
    .expect("handled")
    .expect("Add cargo split ok");
    assert_ne!(cargo_res, PyRep::None);
    let rem_qty = ctx
        .db
        .with_snapshot(|s| s.items.get(&cargo_id).map(|i| i.quantity));
    assert_eq!(rem_qty, Some(300));
}

#[tokio::test]
async fn r9_p0_549_director_take_and_invbroker_add_refuse_impounded_locked_and_unpaid_asset_safety() {
    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    let char_id = 90_000_001_i64;
    let corp_id = 98_000_001_i64;
    let station_id = 60_003_760_i64;
    let ship_id = 96_500_900_i64;
    let kw = HashMap::new();
    let mut session = SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        corporation_id: Some(corp_id),
        station_id: Some(station_id),
        solar_system_id: Some(30_000_142),
        ship_id: Some(ship_id),
        corp_role: eve_db::corp_roles::ROLE_DIRECTOR,
        ..Default::default()
    };

    let impounded_corp_item = 96_600_901_i64;
    let locked_corp_item = 96_600_902_i64;
    let safety_wrap_item = 96_600_903_i64;
    let safety_wrap_id = 96_600_950_i64;
    let paid_wrap_id = 96_600_951_i64;
    let paid_delivery_item = 96_600_904_i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
            ch.station_id = Some(station_id);
            ch.active_ship_id = ship_id;
        }
        if let Some(corp) = snap.corporations.get_mut(&corp_id) {
            corp.ceo_id = char_id;
            corp.member_roles.insert(char_id, u64::MAX);
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            impounded_corp_item,
            InventoryItemRecord {
                item_id: impounded_corp_item,
                type_id: 34,
                owner_id: corp_id,
                location_id: station_id,
                flag: InventoryFlag::Impounded,
                quantity: 10,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            locked_corp_item,
            InventoryItemRecord {
                item_id: locked_corp_item,
                type_id: 34,
                owner_id: corp_id,
                location_id: station_id,
                flag: InventoryFlag::Locked,
                quantity: 10,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            safety_wrap_item,
            InventoryItemRecord {
                item_id: safety_wrap_item,
                type_id: 34,
                owner_id: corp_id,
                location_id: safety_wrap_id,
                flag: InventoryFlag::Cargo,
                quantity: 10,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            safety_wrap_id,
            InventoryItemRecord {
                item_id: safety_wrap_id,
                type_id: 60,
                owner_id: corp_id,
                location_id: station_id,
                flag: InventoryFlag::Deliveries,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            paid_delivery_item,
            InventoryItemRecord {
                item_id: paid_delivery_item,
                type_id: 34,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Deliveries,
                quantity: 5,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        let mut ext = crate::services::station_structure::structure_upwell_ops::load_ext_state(snap);
        ext.asset_safety_wraps.insert(
            96_600_980,
            crate::services::station_structure::structure_upwell_ops::AssetSafetyWrapRecord {
                wrap_id: 96_600_980,
                owner_id: corp_id,
                is_corp: true,
                source_structure_id: 1_000_000_000_001,
                source_structure_name: "Keepstar".into(),
                solar_system_id: 30_000_142,
                created_unix: 1,
                deliverable_after_unix: 1,
                delivered_to_id: Some(station_id),
                item_ids: vec![safety_wrap_item],
                estimated_value_isk: 1_000.0,
                nearest_npc_station_id: Some(station_id),
                auto_delivered: true,
                retrieval_fee_paid: false,
            },
        );
        ext.asset_safety_wraps.insert(
            paid_wrap_id,
            crate::services::station_structure::structure_upwell_ops::AssetSafetyWrapRecord {
                wrap_id: paid_wrap_id,
                owner_id: char_id,
                is_corp: false,
                source_structure_id: 1_000_000_000_001,
                source_structure_name: "Keepstar".into(),
                solar_system_id: 30_000_142,
                created_unix: 1,
                deliverable_after_unix: 1,
                delivered_to_id: Some(station_id),
                item_ids: vec![paid_delivery_item],
                estimated_value_isk: 1_000.0,
                nearest_npc_station_id: Some(station_id),
                auto_delivered: false,
                retrieval_fee_paid: true,
            },
        );
        crate::services::station_structure::structure_upwell_ops::save_ext_state(snap, &ext);
    });

    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            crate::services::inventory_bound::validate_corp_source_item_take_access_in_snap(
                &ctx,
                snap,
                char_id,
                corp_id,
                &snap.items[&impounded_corp_item],
            )
            .unwrap_err()
            .code,
            "ImpoundedItem"
        );
        assert_eq!(
            crate::services::inventory_bound::validate_corp_source_item_take_access_in_snap(
                &ctx,
                snap,
                char_id,
                corp_id,
                &snap.items[&locked_corp_item],
            )
            .unwrap_err()
            .code,
            "ItemLocked"
        );
        assert_eq!(
            crate::services::inventory_bound::validate_corp_source_item_take_access_in_snap(
                &ctx,
                snap,
                char_id,
                corp_id,
                &snap.items[&safety_wrap_item],
            )
            .unwrap_err()
            .code,
            "AssetSafetyLocked"
        );
    });

    for (id, expected_code) in [
        (impounded_corp_item, "ImpoundedItem"),
        (locked_corp_item, "ItemLocked"),
        (safety_wrap_item, "AssetSafetyLocked"),
    ] {
        let err = handle(
            &ctx,
            &mut session,
            None,
            "invbroker",
            "Add",
            &[PyRep::Integer(id), PyRep::Integer(ship_id), PyRep::Integer(5)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err.code, expected_code);

        let m_err = handle(
            &ctx,
            &mut session,
            None,
            "invbroker",
            "MultiAdd",
            &[
                PyRep::List(vec![PyRep::Integer(id)]),
                PyRep::Integer(ship_id),
                PyRep::Integer(5),
            ],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(m_err.code, expected_code);
    }

    for bad_flag in [36_i64, 63, 72] {
        let err = handle(
            &ctx,
            &mut session,
            None,
            "invbroker",
            "MultiAdd",
            &[
                PyRep::List(vec![PyRep::Integer(paid_delivery_item)]),
                PyRep::Integer(station_id),
                PyRep::Integer(bad_flag),
            ],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(
            matches!(err.code.as_str(), "ImpoundedItem" | "AssetSafetyLocked" | "ItemLocked"),
            "unexpected error code for flag {bad_flag}: {}",
            err.code
        );
    }

    handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "Add",
        &[
            PyRep::Integer(paid_delivery_item),
            PyRep::Integer(station_id),
            PyRep::Integer(InventoryFlag::Hangar as i64),
        ],
        &kw,
    )
    .await
    .unwrap()
    .expect("paid delivery item moves to Hangar");
    assert_eq!(
        ctx.db.with_snapshot(|s| s.items[&paid_delivery_item].flag),
        InventoryFlag::Hangar
    );
}

#[tokio::test]
async fn issue_630_fitting_module_sets_singleton_and_emits_dbrow_item_change() {
    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    let char_id = 96_500_630i64;
    let station_id = 60_003_760i64;
    let ship_id = 96_500_631i64;
    let stack_mod_id = 96_500_632i64;
    let single_mod_id = 96_500_633i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = 1;
        ch.name = "Issue630Pilot".into();
        ch.corporation_id = 1_000_009;
        ch.station_id = Some(station_id);
        ch.solar_system_id = 30_000_142;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        let sk = snap.skills.entry(char_id).or_default();
        for sid in [3300_u32, 3302] {
            sk.insert(
                sid,
                eve_db::TrainedSkillRecord {
                    type_id: sid,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }

        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587, // Rifter
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        // Stacked unpackaged modules (quantity=2, singleton=false) and single unpackaged module (quantity=1, singleton=false)
        snap.items.insert(
            stack_mod_id,
            InventoryItemRecord {
                item_id: stack_mod_id,
                type_id: 484, // 125mm Gatling AutoCannon I
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 2,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            single_mod_id,
            InventoryItemRecord {
                item_id: single_mod_id,
                type_id: 484,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        for &sk in &[3300u32, 3302, 3318, 3392, 3426] {
            snap.skills.entry(char_id).or_default().insert(
                sk,
                TrainedSkillRecord {
                    type_id: sk,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }
    });
    ctx.db
        .acquire_online_lock(1, 9630, Some(char_id), true, ctx.now_unix())
        .expect("char online");
    let _ = ctx.drain_notifications_for_char(char_id);

    let mut session = SessionState {
        session_id: 9630,
        user_id: Some(1),
        character_id: Some(char_id),
        corporation_id: Some(1_000_009),
        station_id: Some(station_id),
        solar_system_id: Some(30_000_142),
        ship_id: Some(ship_id),
        ..Default::default()
    };
    let kw = HashMap::new();

    // 1. Fit 1 module from the stack of 2 into HiSlot1 (28)
    let rep1 = handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "Add",
        &[
            PyRep::Integer(stack_mod_id),
            PyRep::Integer(ship_id),
            PyRep::Integer(28),
            PyRep::Integer(1),
        ],
        &kw,
    )
    .await
    .unwrap()
    .expect("fit split module");
    let fitted1_id = rep1.dict_get("itemID").and_then(PyRep::as_i64).expect("itemID");
    assert_ne!(fitted1_id, stack_mod_id);
    ctx.db.with_snapshot(|s| {
        let fitted = &s.items[&fitted1_id];
        assert!(fitted.singleton, "fitted split module must have singleton=true");
        assert_eq!(fitted.quantity, 1);
        assert_eq!(fitted.flag, InventoryFlag::HiSlot1);
        assert_eq!(s.items[&stack_mod_id].quantity, 1);
    });

    let notifs1 = ctx.drain_notifications_for_char(char_id);
    let int_dict_get = |rep: Option<&PyRep>, k: i64| -> Option<i64> {
        let Some(PyRep::Dict(entries)) = rep else { return None; };
        entries.iter().find(|(dk, _)| dk.as_i64() == Some(k)).and_then(|(_, v)| v.as_i64())
    };
    let orig_change = notifs1
        .iter()
        .find(|n| {
            n.event == "OnItemChange"
                && n.args.first().and_then(|r| r.dict_get("itemID")).and_then(PyRep::as_i64) == Some(stack_mod_id)
        })
        .expect("remaining hangar stack must emit OnItemChange");
    assert!(matches!(orig_change.args.first(), Some(PyRep::DBRow { .. })));
    assert_eq!(orig_change.args[0].dict_get("quantity").and_then(PyRep::as_i64), Some(1));
    assert_eq!(
        int_dict_get(orig_change.args.get(1), 9),
        Some(2),
        "remaining hangar stack change dict must use ixStackSize=9 with old qty"
    );

    let fit_change1 = notifs1
        .iter()
        .find(|n| {
            n.event == "OnItemChange"
                && n.args.first().and_then(|r| r.dict_get("itemID")).and_then(PyRep::as_i64) == Some(fitted1_id)
        })
        .expect("fitted module must emit OnItemChange");
    assert!(matches!(fit_change1.args.first(), Some(PyRep::DBRow { .. })));
    assert_eq!(fit_change1.args[0].dict_get("ownerID").and_then(PyRep::as_i64), Some(char_id));
    assert_eq!(fit_change1.args[0].dict_get("categoryID").and_then(PyRep::as_i64), Some(7));
    assert_eq!(
        fit_change1.args[0].dict_get("quantity").and_then(PyRep::as_i64),
        Some(-1),
        "fitted module DBRow quantity must be -1 so godma sees item.singleton == True"
    );
    assert_eq!(
        int_dict_get(fit_change1.args.get(1), 3),
        Some(0),
        "newly created split fitted module OnItemChange must record canonical creation dict {{3: 0}}"
    );

    // 2. Fit the standalone unpackaged module (qty=1, singleton=false) into HiSlot2 (29)
    handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "Add",
        &[
            PyRep::Integer(single_mod_id),
            PyRep::Integer(ship_id),
            PyRep::Integer(29),
        ],
        &kw,
    )
    .await
    .unwrap()
    .expect("fit standalone unpackaged module");
    ctx.db.with_snapshot(|s| {
        let fitted2 = &s.items[&single_mod_id];
        assert!(fitted2.singleton, "fitted standalone module must have singleton=true");
        assert_eq!(fitted2.quantity, 1);
        assert_eq!(fitted2.flag, InventoryFlag::HiSlot2);
    });
    let notifs2 = ctx.drain_notifications_for_char(char_id);
    let fit_change2 = notifs2
        .iter()
        .find(|n| {
            n.event == "OnItemChange"
                && n.args.first().and_then(|r| r.dict_get("itemID")).and_then(PyRep::as_i64) == Some(single_mod_id)
        })
        .expect("fitted standalone module must emit OnItemChange");
    assert_eq!(fit_change2.args[0].dict_get("quantity").and_then(PyRep::as_i64), Some(-1));
    assert_eq!(fit_change2.args[0].dict_get("flagID").and_then(PyRep::as_i64), Some(29));
    assert_eq!(
        int_dict_get(fit_change2.args.get(1), 10),
        Some(0),
        "fitted standalone unpackaged module OnItemChange must record prior singleton=0 for ixSingleton=10"
    );
}

#[tokio::test]
async fn invbroker_add_bound_ship_ignores_source_arg_and_autofits_slot_0() {
    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    let char_id = 96_510_001i64;
    let station_id = 60_003_760i64;
    let ship_id = 96_510_100i64;
    let gun1_id = 96_510_201i64;
    let gun2_id = 96_510_202i64;
    let gun3_id = 96_510_203i64;
    let gun4_id = 96_510_204i64;
    let cargo_id = 96_510_205i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = 1;
        ch.name = "AutoFitPilot".into();
        ch.corporation_id = 1_000_009;
        ch.station_id = Some(station_id);
        ch.solar_system_id = 30_000_142;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        let sk = snap.skills.entry(char_id).or_default();
        for sid in [3300_u32, 3302] {
            sk.insert(
                sid,
                eve_db::TrainedSkillRecord {
                    type_id: sid,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }

        let sk_map = snap.skills.entry(char_id).or_default();
        for sk in [3300_u32, 3301, 3302, 3426] {
            sk_map.insert(
                sk,
                TrainedSkillRecord {
                    type_id: sk,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }

        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587, // Rifter (3 high slots)
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        for gid in [gun1_id, gun2_id, gun3_id, gun4_id] {
            snap.items.insert(
                gid,
                InventoryItemRecord {
                    item_id: gid,
                    type_id: 484, // 125mm Gatling AutoCannon I
                    owner_id: char_id,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: 1,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        snap.items.insert(
            cargo_id,
            InventoryItemRecord {
                item_id: cargo_id,
                type_id: 34, // Tritanium
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 25,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    let mut session = SessionState::new(96_510);
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.corporation_id = Some(1_000_009);
    session.station_id = Some(station_id);
    session.solar_system_id = Some(30_000_142);
    session.ship_id = Some(ship_id);

    let ship_bound = crate::router::BoundObjectEntry {
        bound_id: 1,
        session_id: session.session_id,
        user_id: 1,
        character_id: char_id,
        service: "invbroker".into(),
        object_id: ship_id,
        oid_str: "bound_ship".into(),
        ref_id: 1,
        is_simulated_stub: false,
    };
    let kw = HashMap::new();

    // 1. Bound ship target ignores mismatched args[1] and resolves flag=0 to HiSlot0 (27), setting singleton=true
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[
            PyRep::Integer(gun1_id),
            PyRep::Integer(station_id + 999),
            PyRep::Integer(0),
            PyRep::Integer(1),
        ],
        &kw,
    )
    .await
    .expect("handled")
    .expect("autofit gun1");
    ctx.db.with_snapshot(|snap| {
        let g1 = &snap.items[&gun1_id];
        assert_eq!(g1.location_id, ship_id);
        assert_eq!(g1.flag, InventoryFlag::HiSlot0);
        assert!(g1.singleton, "fitted module must be singleton");
    });

    // 2. Subsequent flag=0 calls advance to HiSlot1 (28) and HiSlot2 (29)
    for (gid, expected_flag) in [
        (gun2_id, InventoryFlag::HiSlot1),
        (gun3_id, InventoryFlag::HiSlot2),
    ] {
        handle(
            &ctx,
            &mut session,
            Some(&ship_bound),
            "invbroker",
            "Add",
            &[PyRep::Integer(gid), PyRep::Integer(station_id), PyRep::Integer(0)],
            &kw,
        )
        .await
        .expect("handled")
        .expect("autofit next gun");
        assert_eq!(ctx.db.with_snapshot(|s| s.items[&gid].flag), expected_flag);
    }

    // 3. When all high slots on the Rifter are occupied, flag=0 returns NoFreeSlot
    let full_err = handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(gun4_id), PyRep::Integer(ship_id), PyRep::Integer(0)],
        &kw,
    )
    .await
    .expect("handled")
    .expect_err("full high rack must reject");
    assert_eq!(full_err.code, "NoFreeSlot");

    // 4. Non-module cargo item with flag=0 on ship resolves to Cargo (5)
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(cargo_id), PyRep::Integer(ship_id), PyRep::Integer(0)],
        &kw,
    )
    .await
    .expect("handled")
    .expect("autofit cargo");
    assert_eq!(
        ctx.db.with_snapshot(|s| (s.items[&cargo_id].location_id, s.items[&cargo_id].flag)),
        (ship_id, InventoryFlag::Cargo)
    );
}

#[tokio::test]
async fn bound_ship_add_with_station_arg_fits_into_ship_and_emits_full_dbrow_item_change() {
    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    let char_id = 96_500_501i64;
    let station_id = 60_003_760i64;
    let ship_id = 96_500_600i64;
    let gun_stack_id = 96_500_601i64;
    let gun_cargo_id = 96_500_602i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = 1;
        ch.name = "BoundAddPilot".into();
        ch.corporation_id = 1_000_009;
        ch.station_id = Some(station_id);
        ch.solar_system_id = 30_000_142;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        let sk = snap.skills.entry(char_id).or_default();
        for sid in [3300_u32, 3302] {
            sk.insert(
                sid,
                eve_db::TrainedSkillRecord {
                    type_id: sid,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }

        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587, // Rifter
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            gun_stack_id,
            InventoryItemRecord {
                item_id: gun_stack_id,
                type_id: 484, // 125mm Gatling AutoCannon I
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 5,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        // Module already inside ship cargo while V24 client still passes sourceLocationID = station_id
        snap.items.insert(
            gun_cargo_id,
            InventoryItemRecord {
                item_id: gun_cargo_id,
                type_id: 484,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        for &sk in &[3300u32, 3302, 3318, 3392, 3426] {
            snap.skills.entry(char_id).or_default().insert(
                sk,
                TrainedSkillRecord {
                    type_id: sk,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }
    });
    let _ = ctx
        .db
        .acquire_online_lock(1, 1, Some(char_id), true, ctx.now_unix_secs());

    let mut session = SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        corporation_id: Some(1_000_009),
        station_id: Some(station_id),
        solar_system_id: Some(30_000_142),
        ship_id: Some(ship_id),
        ..Default::default()
    };
    let ship_bound = crate::router::BoundObjectEntry {
        bound_id: 22_001,
        session_id: 1,
        user_id: 1,
        character_id: char_id,
        service: "invbroker".into(),
        object_id: ship_id,
        oid_str: format!("N=22001:{ship_id}"),
        ref_id: 1,
        is_simulated_stub: false,
    };
    let kw = HashMap::new();
    let _ = ctx.drain_notifications_for_char(char_id);

    // 1. V24 drag-to-slot: ship_inv.Add(gun_stack_id, station_id, qty=1, flag=27)
    let res1 = handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[
            PyRep::Integer(gun_stack_id),
            PyRep::Integer(station_id),
            PyRep::Integer(InventoryFlag::HiSlot0 as i64),
            PyRep::Integer(1),
        ],
        &kw,
    )
    .await
    .expect("handled")
    .expect("bound ship Add fits split module into HiSlot0");
    let fitted1_id = res1.dict_get("itemID").and_then(|v| v.as_i64()).unwrap();
    assert_eq!(res1.dict_get("locationID").and_then(|v| v.as_i64()), Some(ship_id));
    assert_eq!(
        res1.dict_get("flagID").and_then(|v| v.as_i64()),
        Some(InventoryFlag::HiSlot0 as i64)
    );

    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&gun_stack_id].quantity, 4);
        let fitted = &snap.items[&fitted1_id];
        assert_eq!(fitted.location_id, ship_id);
        assert_eq!(fitted.flag, InventoryFlag::HiSlot0);
        assert!(fitted.singleton);
    });

    let notifs1 = ctx.drain_notifications_for_char(char_id);
    let ic1: Vec<_> = notifs1.iter().filter(|n| n.event == "OnItemChange").collect();
    assert!(ic1.iter().any(|n| matches!(
        &n.args[0],
        PyRep::DBRow { columns, .. }
            if columns.iter().any(|(k, v)| k == "itemID" && v.as_i64() == Some(gun_stack_id))
            && columns.iter().any(|(k, v)| k == "quantity" && v.as_i64() == Some(4))
            && columns.iter().any(|(k, v)| k == "categoryID" && v.as_i64() == Some(7))
    )));
    assert!(ic1.iter().any(|n| matches!(
        &n.args[0],
        PyRep::DBRow { columns, .. }
            if columns.iter().any(|(k, v)| k == "itemID" && v.as_i64() == Some(fitted1_id))
            && columns.iter().any(|(k, v)| k == "locationID" && v.as_i64() == Some(ship_id))
            && columns.iter().any(|(k, v)| k == "flagID" && v.as_i64() == Some(InventoryFlag::HiSlot0 as i64))
            && columns.iter().any(|(k, v)| k == "quantity" && v.as_i64() == Some(-1))
    )));

    // 2. Even if item already sits in ship cargo while client passes station_id as sourceLocationID,
    // bound ship inventory still resolves target = ship_id (never station_id).
    let res2 = handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[
            PyRep::Integer(gun_cargo_id),
            PyRep::Integer(station_id),
            PyRep::Integer(InventoryFlag::HiSlot1 as i64),
            PyRep::Integer(1),
        ],
        &kw,
    )
    .await
    .expect("handled")
    .expect("bound ship Add fits from cargo even when args[1] = station_id");
    assert_eq!(res2.dict_get("locationID").and_then(|v| v.as_i64()), Some(ship_id));
    assert_eq!(
        res2.dict_get("flagID").and_then(|v| v.as_i64()),
        Some(InventoryFlag::HiSlot1 as i64)
    );
}

#[tokio::test]
async fn toctou_concurrent_invbroker_add_slot_and_cargo_cap() {
    let ctx = crate::services::account_services::account_services_tests::test_ctx();
    let char_id = 915_101_i64;
    let corp_id = 98_151_001_i64;
    let station_id = 60_003_760_i64;
    let sys_id = 30_000_142_u32;
    let ship_id = 915_201_i64;
    let mod_a = 915_301_i64;
    let mod_b = 915_302_i64;
    let ore_a = 915_401_i64;
    let ore_b = 915_402_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap
            .characters
            .values()
            .next()
            .cloned()
            .expect("seed character");
        ch.character_id = char_id;
        ch.user_id = char_id as u64;
        ch.corporation_id = corp_id;
        ch.station_id = Some(station_id);
        ch.structure_id = None;
        ch.solar_system_id = sys_id;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        let sk = snap.skills.entry(char_id).or_default();
        for sid in [3300_u32, 3302] {
            sk.insert(
                sid,
                eve_db::TrainedSkillRecord {
                    type_id: sid,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }

        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587, // Rifter (cargo capacity ~140 m3)
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        for mod_id in [mod_a, mod_b] {
            snap.items.insert(
                mod_id,
                InventoryItemRecord {
                    item_id: mod_id,
                    type_id: 484, // 125mm Gatling AutoCannon I (HiSlot)
                    owner_id: char_id,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        // Two 10,000-unit Tritanium stacks = 100 m3 each; 1 fits in Rifter cargo, 2 exceed capacity.
        for cargo_item in [ore_a, ore_b] {
            snap.items.insert(
                cargo_item,
                InventoryItemRecord {
                    item_id: cargo_item,
                    type_id: 34, // Tritanium (0.01 m3/unit)
                    owner_id: char_id,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: 10_000,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        for &sk in &[3300u32, 3302, 3318, 3392, 3426] {
            snap.skills.entry(char_id).or_default().insert(
                sk,
                TrainedSkillRecord {
                    type_id: sk,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }
    });

    let mut s1 = SessionState::default();
    s1.user_id = Some(char_id as u64);
    s1.character_id = Some(char_id);
    s1.corporation_id = Some(corp_id);
    s1.station_id = Some(station_id);
    s1.solar_system_id = Some(sys_id);
    s1.ship_id = Some(ship_id);
    let mut s2 = s1.clone();
    let kw = HashMap::new();

    // 1. Concurrent invbroker.Add into the same fitting slot HiSlot0: only one wins.
    let fit_args1 = [
        PyRep::Integer(mod_a),
        PyRep::Integer(ship_id),
        PyRep::Integer(InventoryFlag::HiSlot0 as i64),
    ];
    let fit_args2 = [
        PyRep::Integer(mod_b),
        PyRep::Integer(ship_id),
        PyRep::Integer(InventoryFlag::HiSlot0 as i64),
    ];
    let (r1, r2) = tokio::join!(
        handle(&ctx, &mut s1, None, "invbroker", "Add", &fit_args1, &kw),
        handle(&ctx, &mut s2, None, "invbroker", "Add", &fit_args2, &kw),
    );
    let ok_fit_count = [&r1, &r2].iter().filter(|r| matches!(r, Some(Ok(_)))).count();
    assert_eq!(ok_fit_count, 1, "only one concurrent Add may occupy HiSlot0: r1={r1:?} r2={r2:?}");
    let fitted_in_hi0 = ctx.db.with_snapshot(|snap| {
        snap.items
            .values()
            .filter(|i| i.location_id == ship_id && i.flag == InventoryFlag::HiSlot0)
            .count()
    });
    assert_eq!(fitted_in_hi0, 1);

    // 2. Concurrent invbroker.Add exceeding ship cargo capacity: at most one fits (100 m3 <= 140 m3 < 200 m3).
    let cargo_args1 = [
        PyRep::Integer(ore_a),
        PyRep::Integer(ship_id),
        PyRep::Integer(InventoryFlag::Cargo as i64),
    ];
    let cargo_args2 = [
        PyRep::Integer(ore_b),
        PyRep::Integer(ship_id),
        PyRep::Integer(InventoryFlag::Cargo as i64),
    ];
    let (c1, c2) = tokio::join!(
        handle(&ctx, &mut s1, None, "invbroker", "Add", &cargo_args1, &kw),
        handle(&ctx, &mut s2, None, "invbroker", "Add", &cargo_args2, &kw),
    );
    let ok_cargo_count = [&c1, &c2].iter().filter(|r| matches!(r, Some(Ok(_)))).count();
    assert_eq!(ok_cargo_count, 1, "only one 100 m3 stack fits in Rifter cargo: c1={c1:?} c2={c2:?}");
    let cargo_qty: i64 = ctx.db.with_snapshot(|snap| {
        snap.items
            .values()
            .filter(|i| i.location_id == ship_id && i.flag == InventoryFlag::Cargo)
            .map(|i| i64::from(i.quantity))
            .sum()
    });
    assert_eq!(cargo_qty, 10_000);
}

#[tokio::test]
async fn toctou_concurrent_ship_jettison_enforces_cooldown() {
    let ctx = crate::services::account_services::account_services_tests::test_ctx();
    let char_id = 915_501_i64;
    let corp_id = 98_155_001_i64;
    let sys_id = 30_000_142_u32;
    let ship_id = 915_601_i64;
    let item_a = 915_701_i64;
    let item_b = 915_702_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap
            .characters
            .values()
            .next()
            .cloned()
            .expect("seed character");
        ch.character_id = char_id;
        ch.user_id = char_id as u64;
        ch.corporation_id = corp_id;
        ch.station_id = None;
        ch.structure_id = None;
        ch.solar_system_id = sys_id;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        let sk = snap.skills.entry(char_id).or_default();
        for sid in [3300_u32, 3302] {
            sk.insert(
                sid,
                eve_db::TrainedSkillRecord {
                    type_id: sid,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }

        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        for item_id in [item_a, item_b] {
            snap.items.insert(
                item_id,
                InventoryItemRecord {
                    item_id,
                    type_id: 34,
                    owner_id: char_id,
                    location_id: ship_id,
                    flag: InventoryFlag::Cargo,
                    quantity: 10,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let _ = sys_handle
        .spawn_ball(eve_destiny::Ball {
            id: ship_id,
            type_id: 587,
            position: glam::DVec3::ZERO,
            velocity: glam::DVec3::ZERO,
            max_velocity: 350.0,
            inertia: 2.0,
            mass: 1_000_000.0,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await;

    let mut s1 = SessionState::default();
    s1.user_id = Some(char_id as u64);
    s1.character_id = Some(char_id);
    s1.corporation_id = Some(corp_id);
    s1.solar_system_id = Some(sys_id);
    s1.ship_id = Some(ship_id);
    let mut s2 = s1.clone();
    let kw = HashMap::new();

    let j_args1 = [PyRep::List(vec![PyRep::Integer(item_a)])];
    let j_args2 = [PyRep::List(vec![PyRep::Integer(item_b)])];
    let (r1, r2) = tokio::join!(
        handle(&ctx, &mut s1, None, "ship", "Jettison", &j_args1, &kw),
        handle(&ctx, &mut s2, None, "ship", "Jettison", &j_args2, &kw),
    );
    let ok_count = [r1.unwrap(), r2.unwrap()].iter().filter(|r| r.is_ok()).count();
    assert_eq!(ok_count, 1, "only one concurrent Jettison may bypass 180s cooldown");
}

#[tokio::test]
async fn toctou_concurrent_dock_stargate_anchor_filament_loot_hacking() {
    let mut ctx = crate::services::account_services::account_services_tests::test_ctx();
    let sys_a = 30_000_142_u32;
    let sys_b = 30_000_144_u32;
    let station_id = 60_003_760_i64;
    let gate_id = 50_001_991_i64;
    let dest_gate_id = 50_001_992_i64;

    {
        let sde_mut = std::sync::Arc::make_mut(&mut ctx.sde);
        if let Some(base_t) = sde_mut.types.values().next().cloned() {
            let mut da = base_t;
            da.type_id = 22_586;
            da.group_id = 538;
            da.name = "Data Analyzer I".into();
            da.published = true;
            da.default_attributes.insert(1909, 60.0);
            da.default_attributes.insert(1910, 30.0);
            da.default_attributes.insert(1911, 3.0);
            da.default_attributes.insert(54, 5_000.0);
            sde_mut.types.insert(22_586, da);
        }
        sde_mut.jumps.insert(
            gate_id,
            eve_sde::StargateJump {
                stargate_id: gate_id,
                from_solar_system_id: sys_a,
                to_solar_system_id: sys_b,
                destination_stargate_id: dest_gate_id,
                position: glam::DVec3::new(1_000.0, 0.0, 0.0),
            },
        );
        sde_mut.jumps.insert(
            dest_gate_id,
            eve_sde::StargateJump {
                stargate_id: dest_gate_id,
                from_solar_system_id: sys_b,
                to_solar_system_id: sys_a,
                destination_stargate_id: gate_id,
                position: glam::DVec3::new(-1_000.0, 0.0, 0.0),
            },
        );
    }

    let dock_char = 916_001_i64;
    let dock_ship = 916_101_i64;
    let gate_char = 916_002_i64;
    let gate_ship = 916_102_i64;
    let anchor_char = 916_003_i64;
    let anchor_ship = 916_103_i64;
    let depot_id = 916_203_i64;
    let fil_char = 916_004_i64;
    let fil_ship = 916_104_i64;
    let fil_id = 916_204_i64;
    let loot_char = 916_005_i64;
    let loot_ship = 916_105_i64;
    let wreck_id = 916_205_i64;
    let wreck_loot_id = 916_305_i64;
    let hack_char = 916_006_i64;
    let hack_peer = 916_007_i64;
    let hack_ship = 916_106_i64;
    let hack_peer_ship = 916_107_i64;
    let enemy_struct_id = 1_916_900_i64;
    let corp_id = 98_160_001_i64;
    let enemy_corp_id = 98_160_002_i64;

    let station_pos = ctx
        .sde
        .stations
        .get(&station_id)
        .map(|s| s.position)
        .unwrap_or(glam::DVec3::ZERO);

    ctx.db.with_mut_snapshot(|snap| {
        let base_ch = snap.characters.values().next().cloned().expect("seed char");
        let base_corp = snap.corporations.values().next().cloned().expect("seed corp");
        for cid in [corp_id, enemy_corp_id] {
            let mut c = base_corp.clone();
            c.corporation_id = cid;
            c.name = format!("Corp {cid}");
            snap.corporations.insert(cid, c);
        }
        for (cid, sid, in_sys) in [
            (dock_char, dock_ship, sys_a),
            (gate_char, gate_ship, sys_a),
            (anchor_char, anchor_ship, sys_a),
            (fil_char, fil_ship, sys_a),
            (loot_char, loot_ship, sys_a),
            (hack_char, hack_ship, sys_a),
            (hack_peer, hack_peer_ship, sys_a),
        ] {
            let mut ch = base_ch.clone();
            ch.character_id = cid;
            ch.user_id = cid as u64;
            ch.corporation_id = corp_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = in_sys;
            ch.active_ship_id = sid;
            if cid == fil_char {
                ch.fleet_id = Some(916_501);
            }
            snap.characters.insert(cid, ch);
            snap.items.insert(
                sid,
                InventoryItemRecord {
                    item_id: sid,
                    type_id: 587,
                    owner_id: cid,
                    location_id: in_sys as i64,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        snap.fleets.insert(
            916_501,
            eve_db::FleetRecord {
                fleet_id: 916_501,
                boss_id: fil_char,
                members: vec![fil_char],
                free_move: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            depot_id,
            InventoryItemRecord {
                item_id: depot_id,
                type_id: 33_474, // Mobile Depot
                owner_id: anchor_char,
                location_id: anchor_ship,
                flag: InventoryFlag::Cargo,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            fil_id,
            InventoryItemRecord {
                item_id: fil_id,
                type_id: 56_071, // Pochven entry filament
                owner_id: fil_char,
                location_id: fil_ship,
                flag: InventoryFlag::Cargo,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            wreck_id,
            InventoryItemRecord {
                item_id: wreck_id,
                type_id: 26_557,
                owner_id: hack_peer,
                location_id: sys_a as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            wreck_loot_id,
            InventoryItemRecord {
                item_id: wreck_loot_id,
                type_id: 34,
                owner_id: hack_peer,
                location_id: wreck_id,
                flag: InventoryFlag::Cargo,
                quantity: 5,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.structures.insert(
            enemy_struct_id,
            eve_db::UpwellStructureRecord {
                structure_id: enemy_struct_id,
                type_id: 35_832,
                owner_corp_id: enemy_corp_id,
                solar_system_id: sys_a,
                name: "Enemy Astrahus".into(),
                position: [50_000.0, 0.0, 0.0],
                state: "Online".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                ..Default::default()
            },
        );
        for (mod_iid, owner_cid, ship_iid) in [
            (916_401_i64, hack_char, hack_ship),
            (916_402_i64, hack_peer, hack_peer_ship),
        ] {
            snap.items.insert(
                mod_iid,
                InventoryItemRecord {
                    item_id: mod_iid,
                    type_id: 22_586, // Data Analyzer I
                    owner_id: owner_cid,
                    location_id: ship_iid,
                    flag: InventoryFlag::MedSlot0,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });

    let sys_handle = ctx.systems.get_or_spawn(sys_a);
    let mk = |id: i64, tid: u32, pos: glam::DVec3| eve_destiny::Ball {
        id,
        type_id: tid,
        position: pos,
        velocity: glam::DVec3::ZERO,
        max_velocity: 350.0,
        inertia: 2.0,
        mass: 1_000_000.0,
        radius: 50.0,
        speed_fraction: 0.0,
        mode: eve_destiny::MovementMode::Stop,
    };
    let _ = sys_handle.spawn_ball(mk(dock_ship, 587, station_pos)).await;
    let _ = sys_handle
        .spawn_ball_with_combat(
            mk(gate_ship, 587, glam::DVec3::new(1_000.0, 0.0, 0.0)),
            eve_destiny::CombatState {
                capacitor: 500.0,
                max_capacitor: 500.0,
                ..Default::default()
            },
        )
        .await;
    let _ = sys_handle.spawn_ball(mk(anchor_ship, 587, glam::DVec3::new(200_000.0, 0.0, 0.0))).await;
    let _ = sys_handle
        .spawn_ball_with_combat(
            mk(fil_ship, 587, glam::DVec3::new(1.5e13, -2.1e13, 0.9e13)),
            eve_destiny::CombatState::default(),
        )
        .await;
    let _ = sys_handle.spawn_ball(mk(loot_ship, 587, glam::DVec3::new(500.0, 0.0, 0.0))).await;
    let _ = sys_handle.spawn_ball(mk(wreck_id, 26_557, glam::DVec3::new(500.0, 0.0, 0.0))).await;
    let _ = sys_handle.spawn_ball(mk(hack_ship, 587, glam::DVec3::new(50_000.0, 0.0, 0.0))).await;
    let _ = sys_handle.spawn_ball(mk(hack_peer_ship, 587, glam::DVec3::new(50_000.0, 0.0, 0.0))).await;
    let _ = sys_handle.spawn_ball(mk(enemy_struct_id, 35_832, glam::DVec3::new(50_000.0, 0.0, 0.0))).await;
    crate::services::combat_crimewatch::set_char_safety_level(
        &ctx,
        loot_char,
        crate::services::combat_crimewatch::SafetyLevel::Red,
    );

    let mk_sess = |cid: i64, sid: i64, fleet_id: Option<i64>| {
        let mut s = SessionState::default();
        s.user_id = Some(cid as u64);
        s.character_id = Some(cid);
        s.corporation_id = Some(corp_id);
        s.solar_system_id = Some(sys_a);
        s.ship_id = Some(sid);
        s.fleet_id = fleet_id;
        s
    };
    let kw = HashMap::new();

    // 1. Concurrent stationSvc.Dock
    let mut d1 = mk_sess(dock_char, dock_ship, None);
    let mut d2 = d1.clone();
    let d_args1 = [PyRep::Integer(station_id)];
    let d_args2 = [PyRep::Integer(station_id)];
    let (dr1, dr2) = tokio::join!(
        crate::services::station_structure::handle(&ctx, &mut d1, "stationSvc", "Dock", &d_args1, &kw),
        crate::services::station_structure::handle(&ctx, &mut d2, "stationSvc", "Dock", &d_args2, &kw),
    );
    assert_eq!(
        [dr1.unwrap(), dr2.unwrap()].iter().filter(|r| r.is_ok()).count(),
        1,
        "only one concurrent Dock may succeed"
    );

    // 2. Concurrent beyonce.CmdStargateJump
    let mut g1 = mk_sess(gate_char, gate_ship, None);
    let mut g2 = g1.clone();
    let g_args1 = [PyRep::Integer(gate_id)];
    let g_args2 = [PyRep::Integer(gate_id)];
    let (gr1, gr2) = tokio::join!(
        crate::services::space_destiny::handle(&ctx, &mut g1, None, "beyonce", "CmdStargateJump", &g_args1, &kw),
        crate::services::space_destiny::handle(&ctx, &mut g2, None, "beyonce", "CmdStargateJump", &g_args2, &kw),
    );
    assert_eq!(
        [gr1.unwrap(), gr2.unwrap()].iter().filter(|r| r.is_ok()).count(),
        1,
        "only one concurrent CmdStargateJump may transition system"
    );

    // 3. Concurrent posMgr.AnchorStructure on same depot
    let mut a1 = mk_sess(anchor_char, anchor_ship, None);
    let mut a2 = a1.clone();
    let a_args1 = [PyRep::Integer(depot_id)];
    let a_args2 = [PyRep::Integer(depot_id)];
    let (ar1, ar2) = tokio::join!(
        crate::services::station_structure::handle(&ctx, &mut a1, "posMgr", "AnchorStructure", &a_args1, &kw),
        crate::services::station_structure::handle(&ctx, &mut a2, "posMgr", "AnchorStructure", &a_args2, &kw),
    );
    assert_eq!(
        [ar1.unwrap(), ar2.unwrap()].iter().filter(|r| r.is_ok()).count(),
        1,
        "only one concurrent AnchorStructure may consume & anchor depot"
    );

    // 4. Concurrent randomJumpMgr.ActivateRandomJumpFilament on qty=1 filament
    let mut f1 = mk_sess(fil_char, fil_ship, Some(916_501));
    let mut f2 = f1.clone();
    let f_args1 = [PyRep::Integer(fil_id)];
    let f_args2 = [PyRep::Integer(fil_id)];
    let (fr1, fr2) = tokio::join!(
        crate::services::space_destiny::handle(&ctx, &mut f1, None, "randomJumpMgr", "ActivateRandomJumpFilament", &f_args1, &kw),
        crate::services::space_destiny::handle(&ctx, &mut f2, None, "randomJumpMgr", "ActivateRandomJumpFilament", &f_args2, &kw),
    );
    assert_eq!(
        [fr1.unwrap(), fr2.unwrap()].iter().filter(|r| r.is_ok()).count(),
        1,
        "only one concurrent ActivateRandomJumpFilament may consume qty=1 filament"
    );

    // 5. Concurrent invbroker.LootAll on 1-item foreign wreck
    let mut l1 = mk_sess(loot_char, loot_ship, None);
    let mut l2 = l1.clone();
    let l_args1 = [PyRep::Integer(wreck_id)];
    let l_args2 = [PyRep::Integer(wreck_id)];
    let _ = tokio::join!(
        crate::services::combat_crimewatch::handle(&ctx, &mut l1, "invbroker", "LootAll", &l_args1, &kw),
        crate::services::combat_crimewatch::handle(&ctx, &mut l2, "invbroker", "LootAll", &l_args2, &kw),
    );
    let remaining_in_wreck = ctx.db.with_snapshot(|snap| {
        snap.items
            .values()
            .filter(|i| i.location_id == wreck_id)
            .count()
    });
    assert_eq!(remaining_in_wreck, 0);
    let in_looter_cargo: i64 = ctx.db.with_snapshot(|snap| {
        snap.items
            .values()
            .filter(|i| i.location_id == loot_ship && i.flag == InventoryFlag::Cargo)
            .map(|i| i64::from(i.quantity))
            .sum()
    });
    assert_eq!(in_looter_cargo, 5, "loot quantity must never duplicate");

    // 6. Concurrent hackingMgr.StartNewGameInstance on the same structure
    let mut h1 = mk_sess(hack_char, hack_ship, None);
    let mut h2 = mk_sess(hack_peer, hack_peer_ship, None);
    let h_args1 = [PyRep::Integer(1), PyRep::Integer(enemy_struct_id)];
    let h_args2 = [PyRep::Integer(1), PyRep::Integer(enemy_struct_id)];
    let (hr1, hr2) = tokio::join!(
        crate::services::pve_hacking_sites::handle_pve_hacking(&ctx, &mut h1, "hackingMgr", "StartNewGameInstance", &h_args1, &kw),
        crate::services::pve_hacking_sites::handle_pve_hacking(&ctx, &mut h2, "hackingMgr", "StartNewGameInstance", &h_args2, &kw),
    );
    assert_eq!(
        [&hr1, &hr2].iter().filter(|r| matches!(r, Some(Ok(_)))).count(),
        1,
        "only one concurrent StartNewGameInstance may claim an in-progress structure hack: hr1={hr1:?} hr2={hr2:?}"
    );
}

#[tokio::test]
async fn unfitting_charged_probe_launcher_without_explicit_flag_uses_hangar_and_clears_fit_1639() {
    let mut sde = eve_sde::SdeRegistry::with_canonical_seed();
    let hi_template = sde
        .lowest_matching_type(|t| t.group_id == 53)
        .cloned()
        .expect("canonical SDE seed includes a turret weapon type");
    let base_template = sde
        .lowest_matching_type(|t| t.type_id == 34)
        .or_else(|| sde.lowest_matching_type(|_| true))
        .cloned()
        .expect("canonical SDE seed includes a base item type");

    let launcher_tid = 17_938_u32;
    let probe_tid = 30_013_u32;
    sde.types.entry(launcher_tid).or_insert_with(|| {
        let mut launcher = hi_template;
        launcher.type_id = launcher_tid;
        launcher.name = "Core Probe Launcher I".into();
        launcher.volume = 5.0;
        launcher.capacity = 0.8;
        launcher
    });
    sde.types.entry(probe_tid).or_insert_with(|| {
        let mut probe = base_template;
        probe.type_id = probe_tid;
        probe.group_id = 479;
        probe.category_id = 8;
        probe.name = "Core Scanner Probe I".into();
        probe.volume = 0.1;
        probe.capacity = 0.0;
        probe
    });

    let db = Arc::new(WorldRepository::with_demo_seed());
    let char_id = 91_639_001_i64;
    let station_id = 60_003_760_i64;
    let ship_id = 91_639_002_i64;
    let launcher_id = 91_639_003_i64;
    let probe_id = 91_639_004_i64;
    let hi_slot_1 = InventoryFlag::from_u16(28);

    db.with_mut_snapshot(|snap| {
        snap.characters.insert(
            char_id,
            eve_db::CharacterRecord {
                character_id: char_id,
                user_id: 1,
                name: "Probe Unfit Test".into(),
                active_ship_id: ship_id,
                station_id: Some(station_id),
                solar_system_id: 30_000_142,
                ..Default::default()
            },
        );
        snap.items.insert(
            ship_id,
            eve_db::InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            launcher_id,
            eve_db::InventoryItemRecord {
                item_id: launcher_id,
                type_id: launcher_tid,
                owner_id: char_id,
                location_id: ship_id,
                flag: hi_slot_1,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            probe_id,
            eve_db::InventoryItemRecord {
                item_id: probe_id,
                type_id: probe_tid,
                owner_id: char_id,
                location_id: ship_id,
                flag: hi_slot_1,
                quantity: 8,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(launcher_id, true);
    });

    let ctx = ServerContext::with_sde_and_repository(Arc::new(sde), db);
    let mut sess = eve_machonet::SessionState::new(91_639);
    sess.session_id = 91_639;
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    ctx.sync_session(&mut sess);
    ctx.db
        .acquire_online_lock(1, 91_639, Some(char_id), true, ctx.now_unix())
        .expect("char online");

    let fit_before = ctx
        .get_or_rebuild_ship_fitting(char_id, ship_id)
        .expect("fit before unfit");
    assert_eq!(fit_before.modules.len(), 1);
    let cpu_before = fit_before.ship.get_attribute(eve_sde::attr_ids::CPU_LOAD, &ctx.sde);
    let pg_before = fit_before.ship.get_attribute(eve_sde::attr_ids::POWER_LOAD, &ctx.sde);
    let _ = ctx.drain_notifications_for_char(char_id);

    // 1. Two-arg invbroker.Add(launcher_id, station_id) with omitted flag must land in Hangar (4), not Cargo (5).
    let kw = HashMap::new();
    let unfit_rep = handle(
        &ctx,
        &mut sess,
        None,
        "invbroker",
        "Add",
        &[PyRep::Integer(launcher_id), PyRep::Integer(station_id)],
        &kw,
    )
    .await
    .expect("handled")
    .expect("two-arg unfit to station succeeds");
    assert_eq!(unfit_rep.dict_get("locationID").and_then(|v| v.as_i64()), Some(station_id));
    assert_eq!(
        unfit_rep.dict_get("flagID").and_then(|v| v.as_i64()),
        Some(InventoryFlag::Hangar as i64)
    );

    let launcher_after = ctx.db.get_item(launcher_id).expect("launcher exists");
    assert_eq!(launcher_after.location_id, station_id);
    assert_eq!(launcher_after.flag, InventoryFlag::Hangar);
    let probe_after = ctx.db.get_item(probe_id).expect("probe exists");
    assert_eq!(probe_after.location_id, station_id);
    assert_eq!(probe_after.flag, InventoryFlag::Hangar);
    assert_eq!(probe_after.quantity, 8);
    assert!(ctx.db.with_snapshot(|s| !s.module_online_states.contains_key(&launcher_id)));

    let fit_after = ctx
        .get_or_rebuild_ship_fitting(char_id, ship_id)
        .expect("fit after unfit");
    assert!(fit_after.modules.is_empty());
    let cpu_after = fit_after.ship.get_attribute(eve_sde::attr_ids::CPU_LOAD, &ctx.sde);
    let pg_after = fit_after.ship.get_attribute(eve_sde::attr_ids::POWER_LOAD, &ctx.sde);
    assert_eq!(cpu_after, 0.0);
    assert_eq!(pg_after, 0.0);
    assert!(cpu_after <= cpu_before && pg_after <= pg_before);

    let notifs = ctx.drain_notifications_for_char(char_id);
    let launcher_change = notifs
        .iter()
        .find(|n| {
            n.event == "OnItemChange"
                && n.args.first().and_then(|r| r.dict_get("itemID")).and_then(PyRep::as_i64)
                    == Some(launcher_id)
        })
        .expect("expected OnItemChange for unfitted launcher");
    assert_eq!(
        launcher_change.args[0].dict_get("locationID").and_then(PyRep::as_i64),
        Some(station_id)
    );
    assert_eq!(
        launcher_change.args[0].dict_get("flagID").and_then(PyRep::as_i64),
        Some(InventoryFlag::Hangar as i64)
    );
    let probe_change = notifs
        .iter()
        .find(|n| {
            n.event == "OnItemChange"
                && n.args.first().and_then(|r| r.dict_get("itemID")).and_then(PyRep::as_i64)
                    == Some(probe_id)
        })
        .expect("expected OnItemChange for relocated probes");
    assert_eq!(
        probe_change.args[0].dict_get("locationID").and_then(PyRep::as_i64),
        Some(station_id)
    );
    assert_eq!(
        probe_change.args[0].dict_get("flagID").and_then(PyRep::as_i64),
        Some(InventoryFlag::Hangar as i64)
    );
    assert!(notifs.iter().any(|n| n.event == "OnGodmaShipEffect"));
    assert!(notifs.iter().any(|n| n.event == "OnModuleAttributeChanges"));

    // 2. Re-fit launcher + charge into slot 28, move only the charge to ship Cargo via 2-arg Add,
    //    and verify no spurious OnGodmaShipEffect is emitted for the charge; then unfit launcher with flag=0.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(m) = snap.items.get_mut(&launcher_id) {
            m.location_id = ship_id;
            m.flag = hi_slot_1;
            m.singleton = true;
            m.version += 1;
        }
        if let Some(p) = snap.items.get_mut(&probe_id) {
            p.location_id = ship_id;
            p.flag = hi_slot_1;
            p.version += 1;
        }
        snap.module_online_states.insert(launcher_id, true);
    });
    ctx.invalidate_ship_fitting(ship_id);
    let _ = ctx.drain_notifications_for_char(char_id);

    let charge_rep = handle(
        &ctx,
        &mut sess,
        None,
        "invbroker",
        "Add",
        &[PyRep::Integer(probe_id), PyRep::Integer(ship_id)],
        &kw,
    )
    .await
    .expect("handled")
    .expect("two-arg charge unload to ship cargo succeeds");
    assert_eq!(charge_rep.dict_get("locationID").and_then(|v| v.as_i64()), Some(ship_id));
    assert_eq!(
        charge_rep.dict_get("flagID").and_then(|v| v.as_i64()),
        Some(InventoryFlag::Cargo as i64)
    );
    let charge_notifs = ctx.drain_notifications_for_char(char_id);
    let charge_change = charge_notifs
        .iter()
        .find(|n| {
            n.event == "OnItemChange"
                && n.args.first().and_then(|r| r.dict_get("itemID")).and_then(PyRep::as_i64)
                    == Some(probe_id)
        })
        .expect("expected OnItemChange for unloaded probes");
    assert_eq!(
        charge_change.args[0].dict_get("locationID").and_then(PyRep::as_i64),
        Some(ship_id)
    );
    assert_eq!(
        charge_change.args[0].dict_get("flagID").and_then(PyRep::as_i64),
        Some(InventoryFlag::Cargo as i64)
    );
    assert!(
        !charge_notifs.iter().any(|n| n.event == "OnGodmaShipEffect"),
        "unloading a charge via invbroker.Add must not emit module OnGodmaShipEffect: {charge_notifs:?}"
    );

    let autofit_station_rep = handle(
        &ctx,
        &mut sess,
        None,
        "invbroker",
        "Add",
        &[PyRep::Integer(launcher_id), PyRep::Integer(station_id), PyRep::Integer(0)],
        &kw,
    )
    .await
    .expect("handled")
    .expect("unfit to station with flagAutoFit (0) resolves to Hangar (4)");
    assert_eq!(
        autofit_station_rep.dict_get("flagID").and_then(|v| v.as_i64()),
        Some(InventoryFlag::Hangar as i64)
    );
    let launcher_final = ctx.db.get_item(launcher_id).expect("launcher exists");
    assert_eq!(launcher_final.location_id, station_id);
    assert_eq!(launcher_final.flag, InventoryFlag::Hangar);
    let autofit_notifs = ctx.drain_notifications_for_char(char_id);
    let autofit_change = autofit_notifs
        .iter()
        .find(|n| {
            n.event == "OnItemChange"
                && n.args.first().and_then(|r| r.dict_get("itemID")).and_then(PyRep::as_i64)
                    == Some(launcher_id)
        })
        .expect("expected OnItemChange for flagAutoFit station unfit");
    assert_eq!(
        autofit_change.args[0].dict_get("flagID").and_then(PyRep::as_i64),
        Some(InventoryFlag::Hangar as i64)
    );
    assert!(autofit_notifs.iter().any(|n| n.event == "OnGodmaShipEffect"));
    assert!(autofit_notifs.iter().any(|n| n.event == "OnModuleAttributeChanges"));
}

#[tokio::test]
async fn unfitting_loaded_module_relocates_charge_and_emits_on_item_change_947() {
    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    let char_id = 91_609_470_i64;
    let station_id = 60_003_760_i64;
    let sys_id = 30_000_142_u32;
    let ship_id = 91_609_471_i64;
    let gun_id = 91_609_472_i64;
    let charge_id = 91_609_473_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = 1;
        ch.station_id = Some(station_id);
        ch.solar_system_id = sys_id;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        let sk = snap.skills.entry(char_id).or_default();
        for sid in [3300_u32, 3302] {
            sk.insert(
                sid,
                eve_db::TrainedSkillRecord {
                    type_id: sid,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }

        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            gun_id,
            InventoryItemRecord {
                item_id: gun_id,
                type_id: 484, // 125mm Gatling AutoCannon I
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            charge_id,
            InventoryItemRecord {
                item_id: charge_id,
                type_id: 179, // Depleted Uranium S
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 40,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(gun_id, true);
        snap.weapon_banks
            .entry(ship_id)
            .or_default()
            .insert(gun_id, vec![gun_id, 91_609_499]);
    });

    let mut session = SessionState {
        user_id: Some(1),
        character_id: Some(char_id),
        station_id: Some(station_id),
        solar_system_id: Some(sys_id),
        ship_id: Some(ship_id),
        ..Default::default()
    };
    ctx.db
        .acquire_online_lock(1, 1, Some(char_id), true, ctx.now_unix_secs())
        .expect("online lock");

    let _ = ctx.drain_notifications_for_char(char_id);
    let unfit_res = handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "Add",
        &[
            PyRep::Integer(gun_id),
            PyRep::Integer(station_id),
            PyRep::Integer(InventoryFlag::Hangar as i64),
        ],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("unfit module to station hangar");
    assert_eq!(unfit_res.dict_get("locationID").and_then(|v| v.as_i64()), Some(station_id));
    assert!(
        ctx.db.with_snapshot(|s| s.weapon_banks.get(&ship_id).is_none_or(|b| b.is_empty())),
        "unfitting banked weapon must remove it from ship weapon_banks"
    );

    let gun_after = ctx.db.get_item(gun_id).expect("gun exists");
    assert_eq!(gun_after.location_id, station_id);
    assert_eq!(gun_after.flag, InventoryFlag::Hangar);

    let charge_after = ctx.db.get_item(charge_id).expect("charge exists");
    assert_eq!(
        charge_after.location_id, station_id,
        "loaded charge must move with unfitted module instead of staying stranded on ship (#947)"
    );
    assert_eq!(charge_after.flag, InventoryFlag::Hangar);
    assert_eq!(charge_after.quantity, 40);

    let notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        notifs.iter().any(|n| n.event == "OnItemChange" && format!("{:?}", n.args).contains(&charge_id.to_string())),
        "unfitting loaded module must emit OnItemChange for the relocated charge (#947), got {notifs:?}"
    );

    // 2. Re-fit module + charge into HiSlot0, then move module directly from HiSlot0 -> HiSlot1:
    //    loaded charge must move with the module to HiSlot1 (never stranded in HiSlot0).
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(g) = snap.items.get_mut(&gun_id) {
            g.location_id = ship_id;
            g.flag = InventoryFlag::HiSlot0;
            g.singleton = true;
        }
        if let Some(c) = snap.items.get_mut(&charge_id) {
            c.location_id = ship_id;
            c.flag = InventoryFlag::HiSlot0;
            c.singleton = false;
        }
        snap.module_online_states.insert(gun_id, true);
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "Add",
        &[
            PyRep::Integer(gun_id),
            PyRep::Integer(ship_id),
            PyRep::Integer(InventoryFlag::HiSlot1 as i64),
        ],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("reslot module HiSlot0 -> HiSlot1");
    assert_eq!(ctx.db.get_item(gun_id).unwrap().flag, InventoryFlag::HiSlot1);
    assert_eq!(
        ctx.db.get_item(charge_id).unwrap().flag,
        InventoryFlag::HiSlot1,
        "reslotting fitted module must move loaded charge to new slot flag"
    );
    let reslot_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        reslot_notifs.iter().any(|n| n.event == "OnItemChange"
            && format!("{:?}", n.args).contains(&charge_id.to_string())
            && format!("{:?}", n.args).contains(&(InventoryFlag::HiSlot0 as i64).to_string())
            && format!("{:?}", n.args).contains(&(InventoryFlag::HiSlot1 as i64).to_string())),
        "reslotting fitted module HiSlot0 -> HiSlot1 must emit OnItemChange for relocated charge (#947), got {reslot_notifs:?}"
    );

    // 3. Unfitting loaded module to ship Cargo or cargo container fails when module + charge volume exceeds capacity
    let cont_id = 91_609_474_i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.items.get_mut(&charge_id) {
            c.quantity = 100_000;
        }
        snap.items.insert(
            cont_id,
            InventoryItemRecord {
                item_id: cont_id,
                type_id: 3297, // Small Standard Container (120 m3 capacity; fits 5 m3 gun alone, not gun + 100k charges)
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });
    let cap_err = handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "Add",
        &[
            PyRep::Integer(gun_id),
            PyRep::Integer(ship_id),
            PyRep::Integer(InventoryFlag::Cargo as i64),
        ],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .unwrap_err();
    assert!(
        cap_err.code.contains("NotEnoughCargoSpace"),
        "expected NotEnoughCargoSpace when loaded charge overflows ship hold capacity, got {cap_err:?}"
    );

    let cont_err = handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "Add",
        &[
            PyRep::Integer(gun_id),
            PyRep::Integer(cont_id),
            PyRep::Integer(InventoryFlag::Cargo as i64),
        ],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .unwrap_err();
    assert_eq!(
        cont_err.code, "CapacityExceeded",
        "expected CapacityExceeded when loaded charge overflows container capacity, got {cont_err:?}"
    );
}

#[tokio::test]
async fn invbroker_add_insufficient_cpu_encodes_module_name_and_reason() {
    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    let ab_type_id = 439_u32;
    let ab_name = ctx
        .sde
        .get_type(ab_type_id)
        .expect("1MN Afterburner I (439) in SDE")
        .name
        .clone();
    assert!(!ab_name.is_empty());

    let char_id = 96_509_569_i64;
    let station_id = 60_003_760_i64;
    let ship_id = 96_509_570_i64;
    let ab_item_id = 96_509_571_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = 1;
        ch.name = "AfterburnerCpuPilot".into();
        ch.corporation_id = 1_000_009;
        ch.station_id = Some(station_id);
        ch.structure_id = None;
        ch.solar_system_id = 30_000_142;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);

        let skills = snap.skills.entry(char_id).or_default();
        for (req_skill, level) in ctx
            .sde
            .required_skills_for_type(ab_type_id)
            .into_iter()
            .chain(ctx.sde.required_skills_for_type(587))
        {
            skills.insert(
                req_skill,
                TrainedSkillRecord {
                    type_id: req_skill,
                    level: level.max(1),
                    skill_points: 256_000.0,
                },
            );
        }

        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587, // Rifter (130 CPU output without CPU Management)
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        // Occupy 120 CPU across LoSlot0..LoSlot2 (3x Ballistic Control System II @ 40 CPU each).
        for (idx, flag) in [
            InventoryFlag::LoSlot0,
            InventoryFlag::LoSlot1,
            InventoryFlag::LoSlot2,
        ]
        .into_iter()
        .enumerate()
        {
            let fitted_id = 96_509_580_i64 + idx as i64;
            snap.items.insert(
                fitted_id,
                InventoryItemRecord {
                    item_id: fitted_id,
                    type_id: 22291,
                    owner_id: char_id,
                    location_id: ship_id,
                    flag,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            snap.module_online_states.insert(fitted_id, true);
        }
        snap.items.insert(
            ab_item_id,
            InventoryItemRecord {
                item_id: ab_item_id,
                type_id: ab_type_id,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });

    let mut session = SessionState::default();
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.corporation_id = Some(1_000_009);
    session.station_id = Some(station_id);
    session.solar_system_id = Some(30_000_142);
    session.ship_id = Some(ship_id);

    let err = handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "Add",
        &[
            PyRep::Integer(ab_item_id),
            PyRep::Integer(ship_id),
            PyRep::Integer(InventoryFlag::MedSlot0 as i64),
        ],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect_err("fitting 1MN Afterburner I without enough CPU must fail");

    assert_eq!(err.code, "FittingValidationFailed");
    assert!(
        err.message.contains("Insufficient CPU"),
        "expected Insufficient CPU reason, got {:?}",
        err.message
    );
    assert_eq!(
        err.rejection_facts(),
        Some(&eve_proto::RejectionFacts::FittingValidationFailed {
            ship_id: Some(ship_id),
            item_id: Some(ab_item_id),
            module_type_id: Some(i64::from(ab_type_id)),
            reason: err.message.clone(),
        })
    );

    let ce = err.to_client_error("invbroker", "Add");
    let (key, args) = ce.as_user_error().expect("ClientError UserError");
    assert_eq!(key, eve_proto::UserErrorKey::ModuleFitFailed);
    let mod_name_val = args
        .iter()
        .find(|(k, _)| k == "moduleName")
        .and_then(|(_, v)| v.as_str());
    let reason_val = args
        .iter()
        .find(|(k, _)| k == "reason")
        .and_then(|(_, v)| v.as_str());
    assert_eq!(mod_name_val, Some(ab_name.as_str()));
    assert_eq!(reason_val, Some(err.message.as_str()));
}

#[tokio::test]
async fn seeded_pilot_90000001_fits_core_probe_launcher_i_with_starter_astrometrics() {
    let sde = shared_sde();
    let ctx = ServerContext::with_sde_and_repository(
        Arc::clone(&sde),
        Arc::new(WorldRepository::with_demo_seed()),
    );

    let char_id = 90_000_001i64;
    let launcher_type_id = 17_938u32; // Core Probe Launcher I (requires Astrometrics 3412 L1)
    let launcher_item_id = 96_509_601i64;
    let missing_launcher_item_id = 96_509_602i64;

    let (station_id, ship_id, astrometrics_level) = ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get(&char_id).expect("seeded pilot 90000001");
        let st_id = ch.station_id.expect("seeded station");
        let sh_id = ch.active_ship_id;
        let astro_lvl = snap
            .skills
            .get(&char_id)
            .and_then(|sk| sk.get(&3412))
            .map(|rec| rec.level)
            .unwrap_or(0);
        for item_id in [launcher_item_id, missing_launcher_item_id] {
            snap.items.insert(
                item_id,
                InventoryItemRecord {
                    item_id,
                    type_id: launcher_type_id,
                    owner_id: char_id,
                    location_id: st_id,
                    flag: InventoryFlag::Hangar,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        (st_id, sh_id, astro_lvl)
    });
    assert!(
        astrometrics_level >= 1,
        "seeded pilot 90000001 must start with Astrometrics (3412) >= level 1, got {astrometrics_level}"
    );

    let mut session = SessionState::default();
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.corporation_id = Some(1_000_170);
    session.station_id = Some(station_id);
    session.solar_system_id = Some(30_000_142);
    session.ship_id = Some(ship_id);

    let fit_res = handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "Add",
        &[
            PyRep::Integer(launcher_item_id),
            PyRep::Integer(ship_id),
            PyRep::Integer(InventoryFlag::HiSlot2 as i64),
        ],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("seeded pilot 90000001 should fit Core Probe Launcher I via starter Astrometrics");
    assert_eq!(fit_res.dict_get("itemID"), Some(&PyRep::Integer(launcher_item_id)));
    assert_eq!(
        fit_res.dict_get("flagID"),
        Some(&PyRep::Integer(InventoryFlag::HiSlot2 as i64))
    );
    let fitted_loc = ctx
        .db
        .with_snapshot(|s| s.items.get(&launcher_item_id).map(|i| (i.location_id, i.flag)));
    assert_eq!(fitted_loc, Some((ship_id, InventoryFlag::HiSlot2)));

    // Negative control: unfit back to station hangar and remove Astrometrics (3412) to verify ModuleFitFailed.
    let unfit_res = handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "Add",
        &[
            PyRep::Integer(launcher_item_id),
            PyRep::Integer(station_id),
            PyRep::Integer(InventoryFlag::Hangar as i64),
        ],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("unfitting Core Probe Launcher I back to Hangar succeeds");
    assert_eq!(
        unfit_res.dict_get("flagID"),
        Some(&PyRep::Integer(InventoryFlag::Hangar as i64))
    );
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(sk) = snap.skills.get_mut(&char_id) {
            sk.remove(&3412);
        }
    });
    let err = handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "Add",
        &[
            PyRep::Integer(missing_launcher_item_id),
            PyRep::Integer(ship_id),
            PyRep::Integer(InventoryFlag::HiSlot2 as i64),
        ],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect_err("fitting Core Probe Launcher I without Astrometrics must fail");
    assert_eq!(err.code, "FittingValidationFailed");
    assert!(
        err.message.contains("3412"),
        "expected missing skill 3412 reason, got {:?}",
        err.message
    );
}

#[tokio::test]
async fn gh1195_t1_cannot_fit_stacked_module_emits_cannot_perform_on_multiple_items_with_facts() {
    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    let char_id = 96_599_001i64;
    let station_id = 60_003_760i64;
    let ship_id = 96_599_100i64;
    let stacked_mod_id = 96_599_200i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = 96_599_1;
        ch.name = "StackedFitPilot".into();
        ch.corporation_id = 1_000_009;
        ch.station_id = Some(station_id);
        ch.solar_system_id = 30_000_142;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        for sk in [3300u32, 3302] {
            snap.skills.entry(char_id).or_default().insert(
                sk,
                TrainedSkillRecord {
                    type_id: sk,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            stacked_mod_id,
            InventoryItemRecord {
                item_id: stacked_mod_id,
                type_id: 484,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 3,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    let mut session = SessionState::default();
    session.user_id = Some(96_599_1);
    session.character_id = Some(char_id);
    session.corporation_id = Some(1_000_009);
    session.station_id = Some(station_id);
    session.solar_system_id = Some(30_000_142);
    session.ship_id = Some(ship_id);

    let err = handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "Add",
        &[
            PyRep::Integer(stacked_mod_id),
            PyRep::Integer(ship_id),
            PyRep::Integer(InventoryFlag::HiSlot0 as i64),
        ],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect_err("fitting stacked module must fail");
    assert_eq!(err.code, "CannotFitStackedModule");
    assert_eq!(
        err.to_client_error("invbroker", "Add").as_user_error().map(|(k, _)| k),
        Some(eve_proto::UserErrorKey::CannotPerformOnMultipleItems)
    );
    assert_eq!(
        err.rejection_facts(),
        Some(&eve_proto::RejectionFacts::CannotFitStackedModule {
            ship_id: Some(ship_id),
            item_id: Some(stacked_mod_id),
            quantity: 3,
        })
    );
}

#[tokio::test]
async fn cold_system_station_unfit_via_invbroker_add_does_not_spawn_system() {
    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    let char_id = 96_588_001_i64;
    let user_id = 96_588_1_u64;
    let station_id = 60_003_760_i64;
    let sys_id = 30_000_142_u32;
    let ship_id = 96_588_100_i64;
    let mod_id = 96_588_200_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = user_id;
        ch.name = "ColdStationUnfitPilot".into();
        ch.corporation_id = 1_000_009;
        ch.station_id = Some(station_id);
        ch.structure_id = None;
        ch.solar_system_id = sys_id;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_id,
            InventoryItemRecord {
                item_id: mod_id,
                type_id: 484,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });

    let mut session = SessionState::new(96_588_010);
    session.user_id = Some(user_id);
    session.character_id = Some(char_id);
    session.corporation_id = Some(1_000_009);
    session.station_id = Some(station_id);
    session.solar_system_id = Some(sys_id);
    session.ship_id = Some(ship_id);

    assert!(ctx.systems.get_handle(sys_id).is_none());
    assert_eq!(
        ctx.systems.system_lifecycle_state(sys_id),
        crate::system_actor::SystemLifecycleState::Cold
    );

    let unfit_rep = handle(
        &ctx,
        &mut session,
        None,
        "invbroker",
        "Add",
        &[
            PyRep::Integer(mod_id),
            PyRep::Integer(station_id),
            PyRep::Integer(InventoryFlag::Hangar as i64),
        ],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("station unfit via invbroker.Add must succeed");
    assert_ne!(unfit_rep, PyRep::None);

    ctx.db.with_snapshot(|snap| {
        let item = &snap.items[&mod_id];
        assert_eq!(item.location_id, station_id);
        assert_eq!(item.flag, InventoryFlag::Hangar);
    });
    assert!(ctx.systems.get_handle(sys_id).is_none());
    assert_eq!(
        ctx.systems.system_lifecycle_state(sys_id),
        crate::system_actor::SystemLifecycleState::Cold
    );
}

async fn setup_charged_venture_1639(
    char_id: i64,
    station_id: i64,
    ship_id: i64,
    launcher_id: i64,
    loaded_probe_id: i64,
    hangar_probe_id: Option<i64>,
) -> (ServerContext, SessionState, BoundObjectEntry) {
    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = 1;
        ch.name = "ProbeVenturePilot".into();
        ch.corporation_id = 1_000_009;
        ch.station_id = Some(station_id);
        ch.solar_system_id = 30_000_142;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        let sk_map = snap.skills.entry(char_id).or_default();
        for sid in [3300_u32, 3318, 3412, 3413, 3426, 33_275] {
            sk_map.insert(
                sid,
                TrainedSkillRecord {
                    type_id: sid,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 32_880, // Venture
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            launcher_id,
            InventoryItemRecord {
                item_id: launcher_id,
                type_id: 17_938, // Core Probe Launcher I
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot1, // slot 28
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(launcher_id, true);
        snap.items.insert(
            loaded_probe_id,
            InventoryItemRecord {
                item_id: loaded_probe_id,
                type_id: 30_013, // Core Scanner Probe I
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot1, // slot 28
                quantity: 8,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        if let Some(hp_id) = hangar_probe_id {
            snap.items.insert(
                hp_id,
                InventoryItemRecord {
                    item_id: hp_id,
                    type_id: 30_013, // Core Scanner Probe I
                    owner_id: char_id,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: 16,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });

    let mut session = SessionState::new(char_id as u64);
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.corporation_id = Some(1_000_009);
    session.station_id = Some(station_id);
    session.solar_system_id = Some(30_000_142);
    session.ship_id = Some(ship_id);
    ctx.sync_session(&mut session);
    ctx.db
        .acquire_online_lock(1, session.session_id, Some(char_id), true, ctx.now_unix())
        .expect("char online");

    let hangar_bound = crate::router::BoundObjectEntry {
        bound_id: 1,
        session_id: session.session_id,
        user_id: 1,
        character_id: char_id,
        service: "invbroker".into(),
        object_id: station_id,
        oid_str: "bound_station".into(),
        ref_id: 1,
        is_simulated_stub: false,
    };
    (ctx, session, hangar_bound)
}

fn find_module_attr_delta(
    notifs: &[crate::router::PendingMachoNotification],
    ship_id: i64,
    slot_flag: Option<u16>,
    type_or_item_id: i64,
    attr_id: u16,
) -> Option<(f64, f64)> {
    for n in notifs {
        if n.event != "OnModuleAttributeChanges" {
            continue;
        }
        let Some(PyRep::List(entries)) = n.args.first() else { continue };
        for e in entries {
            let (PyRep::Tuple(t) | PyRep::List(t)) = e else { continue };
            let slice = if t.first().and_then(|v| v.as_str()) == Some("OnModuleAttributeChange") {
                &t[1..]
            } else {
                t.as_slice()
            };
            if slice.len() < 6 {
                continue;
            }
            if slice[2].as_i64() != Some(i64::from(attr_id)) {
                continue;
            }
            let key_ok = match slot_flag {
                Some(sf) => matches!(
                    &slice[1],
                    PyRep::Tuple(sub)
                        if sub.len() == 3
                            && sub[0].as_i64() == Some(ship_id)
                            && sub[1].as_i64() == Some(i64::from(sf))
                            && sub[2].as_i64() == Some(type_or_item_id)
                ),
                None => slice[1].as_i64() == Some(type_or_item_id),
            };
            if key_ok {
                if let (Some(new_v), Some(old_v)) = (slice[4].as_f64(), slice[5].as_f64()) {
                    return Some((old_v, new_v));
                }
            }
        }
    }
    None
}

#[tokio::test]
async fn flight_recorder_unload_ammo_then_bound_station_unfit_launcher_converges_and_orders_flush_1639()
{
    let (char_id, station_id, ship_id) = (96_581_001_i64, 60_003_760_i64, 96_581_100_i64);
    let (launcher_id, loaded_probe_id, hangar_probe_id) =
        (96_581_201_i64, 96_581_202_i64, 96_581_203_i64);
    let (ctx, mut session, hangar_bound) = setup_charged_venture_1639(
        char_id,
        station_id,
        ship_id,
        launcher_id,
        loaded_probe_id,
        Some(hangar_probe_id),
    )
    .await;
    let mut shadow = eve_testkit::shadow_client::ShadowClient::from_world(
        char_id,
        &ctx.db,
        Some(&ctx.sde),
    );
    let _ = ctx.drain_notifications_for_char(char_id);
    let kw = HashMap::new();

    // 1. V24 UnloadModuleToContainer first invokes dogmaIM.UnloadAmmo(ship_id, launcher_id, station_id).
    handle(
        &ctx,
        &mut session,
        None,
        "dogmaIM",
        "UnloadAmmo",
        &[
            PyRep::Integer(ship_id),
            PyRep::Integer(launcher_id),
            PyRep::Integer(station_id),
        ],
        &kw,
    )
    .await
    .expect("handled")
    .expect("UnloadAmmo succeeds");

    let unload_notifs = ctx.drain_notifications_for_char(char_id);
    assert_eq!(
        find_module_attr_delta(
            &unload_notifs,
            ship_id,
            Some(28),
            30_013,
            eve_sde::attr_ids::QUANTITY
        ),
        Some((8.0, 0.0)),
        "UnloadAmmo must clear sublocation attr 805 -> 0.0"
    );
    for n in &unload_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }
    shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));

    // 2. V24 UnloadModuleToContainer then calls bound invbroker@60003760.Add(launcher_id, ship_id) with 2 args.
    let rep = handle(
        &ctx,
        &mut session,
        Some(&hangar_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(launcher_id), PyRep::Integer(ship_id)],
        &kw,
    )
    .await
    .expect("handled")
    .expect("2-arg bound-station Add unfits launcher to Hangar");
    assert_eq!(
        rep.dict_get("locationID"),
        Some(&PyRep::Integer(station_id))
    );
    assert_eq!(
        rep.dict_get("flagID"),
        Some(&PyRep::Integer(InventoryFlag::Hangar as i64))
    );

    ctx.db.with_snapshot(|snap| {
        let launcher = &snap.items[&launcher_id];
        assert_eq!(launcher.location_id, station_id);
        assert_eq!(launcher.flag, InventoryFlag::Hangar);
        assert!(!snap.module_online_states.contains_key(&launcher_id));
        let unloaded = &snap.items[&loaded_probe_id];
        assert_eq!(unloaded.location_id, station_id);
        assert_eq!(unloaded.flag, InventoryFlag::Hangar);
        assert_eq!(unloaded.quantity, 8);
        let probes = &snap.items[&hangar_probe_id];
        assert_eq!(probes.location_id, station_id);
        assert_eq!(probes.flag, InventoryFlag::Hangar);
        assert_eq!(probes.quantity, 16);
    });

    let unfit_notifs = ctx.drain_notifications_for_char(char_id);
    for n in &unfit_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }
    shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));

    let post_fit = ctx
        .get_or_rebuild_ship_fitting(char_id, ship_id)
        .expect("rebuild fit after unfit");
    assert_eq!(
        post_fit
            .ship
            .get_attribute(eve_sde::attr_ids::CPU_LOAD, &ctx.sde),
        0.0
    );
    assert_eq!(
        post_fit
            .ship
            .get_attribute(eve_sde::attr_ids::POWER_LOAD, &ctx.sde),
        0.0
    );

    assert_eq!(
        find_module_attr_delta(&unfit_notifs, ship_id, None, ship_id, eve_sde::attr_ids::CPU_LOAD)
            .map(|(_, new_v)| new_v),
        Some(0.0),
        "ship cpuLoad must drop to 0.0 on unfit: {unfit_notifs:?}"
    );
    assert_eq!(
        find_module_attr_delta(
            &unfit_notifs,
            ship_id,
            None,
            ship_id,
            eve_sde::attr_ids::POWER_LOAD
        )
        .map(|(_, new_v)| new_v),
        Some(0.0),
        "ship powerLoad must drop to 0.0 on unfit: {unfit_notifs:?}"
    );
    assert_eq!(
        find_module_attr_delta(
            &unfit_notifs,
            ship_id,
            None,
            launcher_id,
            2, // const.attributeIsOnline
        ),
        Some((1.0, 0.0)),
        "module isOnline must drop 1.0 -> 0.0"
    );

    let ic_idx = unfit_notifs
        .iter()
        .position(|n| n.event == "OnItemChange")
        .expect("OnItemChange emitted");
    let pic_idx = unfit_notifs
        .iter()
        .position(|n| n.event == "ProcessInventoryChange")
        .expect("ProcessInventoryChange emitted");
    let godma_idx = unfit_notifs
        .iter()
        .position(|n| n.event == "OnGodmaShipEffect")
        .expect("OnGodmaShipEffect emitted");
    let attr_idx = unfit_notifs
        .iter()
        .rposition(|n| n.event == "OnModuleAttributeChanges")
        .expect("OnModuleAttributeChanges emitted");
    let flush_idx = unfit_notifs
        .iter()
        .position(|n| n.event == "OnGodmaFlushLocationProfile")
        .expect("OnGodmaFlushLocationProfile emitted");
    assert!(
        ic_idx < flush_idx && pic_idx < flush_idx && godma_idx < flush_idx && attr_idx < flush_idx,
        "OnGodmaFlushLocationProfile must fire AFTER OnItemChange/ProcessInventoryChange/OnGodmaShipEffect/OnModuleAttributeChanges: {unfit_notifs:?}"
    );
    assert_eq!(
        unfit_notifs[flush_idx].args,
        vec![
            PyRep::Integer(ship_id),
            PyRep::Tuple(vec![
                PyRep::String("effect".into()),
                PyRep::Integer(launcher_id),
            ]),
        ]
    );
}

#[tokio::test]
async fn direct_charged_unfit_charge_merge_reslot_and_failed_unfit_no_flush_1639() {
    let kw = HashMap::new();

    // A. Direct 2-arg bound-station Add(launcher_id, ship_id) without prior UnloadAmmo.
    {
        let (char_id, station_id, ship_id) = (96_582_001_i64, 60_003_760_i64, 96_582_100_i64);
        let (launcher_id, loaded_probe_id) = (96_582_201_i64, 96_582_202_i64);
        let (ctx, mut session, hangar_bound) = setup_charged_venture_1639(
            char_id,
            station_id,
            ship_id,
            launcher_id,
            loaded_probe_id,
            None,
        )
        .await;
        let mut shadow = eve_testkit::shadow_client::ShadowClient::from_world(
            char_id,
            &ctx.db,
            Some(&ctx.sde),
        );
        let _ = ctx.drain_notifications_for_char(char_id);

        handle(
            &ctx,
            &mut session,
            Some(&hangar_bound),
            "invbroker",
            "Add",
            &[PyRep::Integer(launcher_id), PyRep::Integer(ship_id)],
            &kw,
        )
        .await
        .expect("handled")
        .expect("direct charged unfit succeeds");

        let notifs = ctx.drain_notifications_for_char(char_id);
        for n in &notifs {
            shadow.apply_notification(&n.event, &n.args);
        }
        shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));

        assert_eq!(
            find_module_attr_delta(&notifs, ship_id, Some(28), 30_013, eve_sde::attr_ids::QUANTITY),
            Some((8.0, 0.0)),
            "direct charged unfit must expel sublocation attr 805 -> 0.0"
        );
        let proc_count = notifs
            .iter()
            .filter(|n| n.event == "ProcessInventoryChange")
            .count();
        assert_eq!(
            proc_count, 2,
            "ProcessInventoryChange must emit for both unfitted launcher and relocated probes"
        );
        let flush_idx = notifs
            .iter()
            .position(|n| n.event == "OnGodmaFlushLocationProfile")
            .expect("OnGodmaFlushLocationProfile");
        let last_attr_idx = notifs
            .iter()
            .rposition(|n| n.event == "OnModuleAttributeChanges")
            .expect("OnModuleAttributeChanges");
        assert!(last_attr_idx < flush_idx);
    }

    // B. Direct charge merge out of fitting slot (Merged arm, both partial split and full merge)
    //    when moving Core Scanner Probe I directly into ship Cargo (flag 5) onto an existing stack.
    {
        let (char_id, station_id, ship_id) = (96_583_001_i64, 60_003_760_i64, 96_583_100_i64);
        let (launcher_id, loaded_probe_id, cargo_probe_id) =
            (96_583_201_i64, 96_583_202_i64, 96_583_203_i64);
        let (ctx, mut session, _) = setup_charged_venture_1639(
            char_id,
            station_id,
            ship_id,
            launcher_id,
            loaded_probe_id,
            None,
        )
        .await;
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                cargo_probe_id,
                InventoryItemRecord {
                    item_id: cargo_probe_id,
                    type_id: 30_013, // Core Scanner Probe I
                    owner_id: char_id,
                    location_id: ship_id,
                    flag: InventoryFlag::Cargo,
                    quantity: 16,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        });
        let mut shadow = eve_testkit::shadow_client::ShadowClient::from_world(
            char_id,
            &ctx.db,
            Some(&ctx.sde),
        );
        let _ = ctx.drain_notifications_for_char(char_id);

        // B1. Partial split-merge (qty=3) into ship Cargo leaves 5 probes in slot 28 and 19 in Cargo.
        let mut split_kw = HashMap::new();
        split_kw.insert("qty".into(), PyRep::Integer(3));
        let partial_rep = handle(
            &ctx,
            &mut session,
            None,
            "invbroker",
            "Add",
            &[
                PyRep::Integer(loaded_probe_id),
                PyRep::Integer(ship_id),
                PyRep::Integer(InventoryFlag::Cargo as i64),
            ],
            &split_kw,
        )
        .await
        .expect("handled")
        .expect("partial split-merge into cargo stack succeeds");
        assert_eq!(partial_rep.dict_get("itemID"), Some(&PyRep::Integer(cargo_probe_id)));
        assert_eq!(partial_rep.dict_get("quantity"), Some(&PyRep::Integer(19)));
        ctx.db.with_snapshot(|snap| {
            assert_eq!(snap.items[&loaded_probe_id].quantity, 5);
            assert_eq!(snap.items[&loaded_probe_id].flag, InventoryFlag::HiSlot1);
            assert_eq!(snap.items[&cargo_probe_id].quantity, 19);
        });

        let partial_notifs = ctx.drain_notifications_for_char(char_id);
        for n in &partial_notifs {
            shadow.apply_notification(&n.event, &n.args);
        }
        shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));
        assert_eq!(
            find_module_attr_delta(&partial_notifs, ship_id, Some(28), 30_013, eve_sde::attr_ids::QUANTITY),
            Some((8.0, 5.0)),
            "partial Merged charge unload must set sublocation attr 805 -> 5.0"
        );

        // B2. Full merge of remaining 5 probes into ship Cargo deletes loaded_probe_id and clears slot 28 -> 0.0.
        let full_rep = handle(
            &ctx,
            &mut session,
            None,
            "invbroker",
            "Add",
            &[
                PyRep::Integer(loaded_probe_id),
                PyRep::Integer(ship_id),
                PyRep::Integer(InventoryFlag::Cargo as i64),
            ],
            &kw,
        )
        .await
        .expect("handled")
        .expect("full direct charge merge into cargo stack succeeds");
        assert_eq!(full_rep.dict_get("itemID"), Some(&PyRep::Integer(cargo_probe_id)));
        assert_eq!(full_rep.dict_get("quantity"), Some(&PyRep::Integer(24)));
        ctx.db.with_snapshot(|snap| {
            assert!(
                !snap.items.contains_key(&loaded_probe_id),
                "source stack must be deleted on Merged outcome"
            );
            assert_eq!(snap.items[&cargo_probe_id].quantity, 24);
        });

        let notifs = ctx.drain_notifications_for_char(char_id);
        for n in &notifs {
            shadow.apply_notification(&n.event, &n.args);
        }
        shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));
        assert_eq!(
            find_module_attr_delta(&notifs, ship_id, Some(28), 30_013, eve_sde::attr_ids::QUANTITY),
            Some((5.0, 0.0)),
            "Merged direct charge unload must clear sublocation attr 805 -> 0.0"
        );
        assert!(
            !notifs.iter().any(|n| n.event == "OnGodmaFlushLocationProfile" || n.event == "OnGodmaShipEffect"),
            "direct charge unload must not flush or offline host launcher"
        );
    }

    // C. Reslot charged module HiSlot1 (28) -> HiSlot0 (27) clears old sublocation and primes new slot,
    //    and D. Failed unfit (NotEnoughCargoSpace) emits ZERO flush/EWAR/effect notices.
    {
        let (char_id, station_id, ship_id) = (96_584_001_i64, 60_003_760_i64, 96_584_100_i64);
        let (launcher_id, loaded_probe_id) = (96_584_201_i64, 96_584_202_i64);
        let (ctx, mut session, _hangar_bound) = setup_charged_venture_1639(
            char_id,
            station_id,
            ship_id,
            launcher_id,
            loaded_probe_id,
            None,
        )
        .await;
        let mut shadow = eve_testkit::shadow_client::ShadowClient::from_world(
            char_id,
            &ctx.db,
            Some(&ctx.sde),
        );
        let _ = ctx.drain_notifications_for_char(char_id);

        handle(
            &ctx,
            &mut session,
            None,
            "invbroker",
            "Add",
            &[
                PyRep::Integer(launcher_id),
                PyRep::Integer(ship_id),
                PyRep::Integer(InventoryFlag::HiSlot0 as i64),
            ],
            &kw,
        )
        .await
        .expect("handled")
        .expect("reslot HiSlot1 -> HiSlot0 succeeds");

        let reslot_notifs = ctx.drain_notifications_for_char(char_id);
        for n in &reslot_notifs {
            shadow.apply_notification(&n.event, &n.args);
        }
        shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));
        assert_eq!(
            find_module_attr_delta(&reslot_notifs, ship_id, Some(28), 30_013, eve_sde::attr_ids::QUANTITY),
            Some((8.0, 0.0)),
            "reslot must clear old slot 28 sublocation attr 805 -> 0.0"
        );
        assert!(
            reslot_notifs.iter().any(|n| n.event == "OnGodmaPrimeItem"
                && n.args.first().and_then(PyRep::as_i64) == Some(ship_id)
                && matches!(
                    n.args.get(1).and_then(|row| row.dict_get("itemID")),
                    Some(PyRep::Tuple(sub))
                        if sub.len() == 3
                            && sub[0].as_i64() == Some(ship_id)
                            && sub[1].as_i64() == Some(27)
                            && sub[2].as_i64() == Some(30_013)
                )),
            "reslot must prime new slot 27 charge sublocation: {reslot_notifs:?}"
        );
        assert_eq!(
            find_module_attr_delta(&reslot_notifs, ship_id, Some(27), 30_013, eve_sde::attr_ids::QUANTITY),
            Some((0.0, 8.0)),
            "reslot must register new slot 27 sublocation in clientDogmaLocation via attr 805 -> 8.0"
        );
        assert!(
            !reslot_notifs.iter().any(|n| n.event == "OnGodmaFlushLocationProfile"),
            "same-ship reslot must NOT emit OnGodmaFlushLocationProfile"
        );

        // Fill Venture Cargo (50 m3) so unfitting charged Core Probe Launcher I to Cargo fails cleanly.
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                96_584_999,
                InventoryItemRecord {
                    item_id: 96_584_999,
                    type_id: 34, // Tritanium (0.01 m3/unit -> 5000 units = 50.0 m3)
                    owner_id: char_id,
                    location_id: ship_id,
                    flag: InventoryFlag::Cargo,
                    quantity: 5_000,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        });
        let _sys_handle = ctx.systems.get_or_spawn(30_000_142);
        ctx.record_active_ewar_start_for_test(
            Some(30_000_142),
            ship_id,
            launcher_id,
            96_584_888,
            "warpScrambler",
        );
        assert_eq!(
            ctx.ewar_starts_count_for_test(),
            1,
            "active EWAR entry must be recorded in spawned system 30000142"
        );
        let _ = ctx.drain_notifications_for_char(char_id);

        let err = handle(
            &ctx,
            &mut session,
            None,
            "invbroker",
            "Add",
            &[
                PyRep::Integer(launcher_id),
                PyRep::Integer(ship_id),
                PyRep::Integer(InventoryFlag::Cargo as i64),
            ],
            &kw,
        )
        .await
        .expect("handled")
        .expect_err("overfull cargo must reject unfit");
        assert_eq!(err.code, "NotEnoughCargoSpace");
        assert_eq!(
            ctx.ewar_starts_count_for_test(),
            1,
            "rejected unfit must preserve active EWAR entry on spawned system"
        );

        let failed_notifs = ctx.drain_notifications_for_char(char_id);
        assert!(
            !failed_notifs.iter().any(|n| matches!(
                n.event.as_str(),
                "OnGodmaFlushLocationProfile" | "OnEwarEnd" | "OnGodmaShipEffect"
            )),
            "failed unfit must NEVER emit OnGodmaFlushLocationProfile, OnEwarEnd, or OnGodmaShipEffect: {failed_notifs:?}"
        );
        ctx.db.with_snapshot(|snap| {
            let launcher = &snap.items[&launcher_id];
            assert_eq!(launcher.location_id, ship_id);
            assert_eq!(launcher.flag, InventoryFlag::HiSlot0);
            let probes = &snap.items[&loaded_probe_id];
            assert_eq!(probes.location_id, ship_id);
            assert_eq!(probes.flag, InventoryFlag::HiSlot0);
        });
    }
}

/// Faithful mirror of V24.02 `clientDogmaLocation.DogmaLocation.OnModuleAttributeChanges` (L391-413),
/// `UnfitAndUnloadItem` (L621), `baseDogmaLocation.UnfitItemFromLocation` (L849 `dogmaItems[itemID]`),
/// `LocationDogmaItem.SetSubLocation` (L63-64), and legacy `godma.StateManager` sublocation priming.
///
/// Crucially, `clientDogmaLocation` does NOT subscribe to `OnGodmaPrimeItem`; once a ship is active
/// (`_MakeShipActive` returns early when `GetCurrentShipID() == shipID`, including across undock),
/// `dogma_items` ONLY registers a new sublocation `(ship_id, flag_id, type_id)` via
/// `OnModuleAttributeChanges` carrying `attributeQuantity (805)` with `newValue > 0`.
struct V24ClientDogmaSublocationTracker {
    active_ship_id: i64,
    dogma_items: HashMap<(i64, u16, u32), f64>,
    sublocations_by_flag: HashMap<(i64, u16), (i64, u16, u32)>,
    godma_primed: HashMap<(i64, u16, u32), f64>,
}

impl V24ClientDogmaSublocationTracker {
    fn new(active_ship_id: i64) -> Self {
        Self {
            active_ship_id,
            dogma_items: HashMap::new(),
            sublocations_by_flag: HashMap::new(),
            godma_primed: HashMap::new(),
        }
    }

    /// Mirrors `clientDogmaLocation._MakeShipActive`: same active ship (e.g. undock) returns early
    /// without reloading sublocations from `shipState[1]`.
    fn on_same_ship_session_refresh(&self, ship_id: i64) {
        assert_eq!(self.active_ship_id, ship_id);
    }

    fn apply(
        &mut self,
        notifs: &[crate::router::PendingMachoNotification],
    ) -> Result<(), String> {
        for n in notifs {
            match n.event.as_str() {
                "OnGodmaPrimeItem" => {
                    if let Some(row) = n.args.get(1) {
                        if let Some(PyRep::Tuple(sub)) = row.dict_get("itemID") {
                            if sub.len() == 3 {
                                if let (Some(ship_id), Some(flag_i64), Some(type_i64)) =
                                    (sub[0].as_i64(), sub[1].as_i64(), sub[2].as_i64())
                                {
                                    let qty = match row.dict_get("attributes") {
                                        Some(PyRep::Dict(entries)) => entries
                                            .iter()
                                            .find(|(k, _)| {
                                                k.as_i64()
                                                    == Some(i64::from(eve_sde::attr_ids::QUANTITY))
                                            })
                                            .and_then(|(_, v)| v.as_f64())
                                            .unwrap_or(0.0),
                                        _ => 0.0,
                                    };
                                    self.godma_primed.insert(
                                        (ship_id, flag_i64 as u16, type_i64 as u32),
                                        qty,
                                    );
                                }
                            }
                        }
                    }
                }
                "OnModuleAttributeChanges" => {
                    let Some(PyRep::List(entries)) = n.args.first() else {
                        continue;
                    };
                    for e in entries {
                        let (PyRep::Tuple(t) | PyRep::List(t)) = e else {
                            continue;
                        };
                        let slice = if t.first().and_then(|v| v.as_str())
                            == Some("OnModuleAttributeChange")
                        {
                            &t[1..]
                        } else {
                            t.as_slice()
                        };
                        if slice.len() < 6 {
                            continue;
                        }
                        if slice[2].as_i64() != Some(i64::from(eve_sde::attr_ids::QUANTITY)) {
                            continue;
                        }
                        let PyRep::Tuple(sub) = &slice[1] else {
                            continue;
                        };
                        if sub.len() != 3 {
                            continue;
                        }
                        let (Some(ship_id), Some(flag_i64), Some(type_i64)) =
                            (sub[0].as_i64(), sub[1].as_i64(), sub[2].as_i64())
                        else {
                            continue;
                        };
                        let Some(new_val) = slice[4].as_f64() else {
                            continue;
                        };
                        let key = (ship_id, flag_i64 as u16, type_i64 as u32);
                        // clientDogmaLocation.py:401: ignore if ship isn't loaded.
                        if ship_id != self.active_ship_id {
                            continue;
                        }
                        if new_val == 0.0 {
                            // clientDogmaLocation.py:407 -> UnfitAndUnloadItem -> baseDogmaLocation.py:849
                            if self.dogma_items.remove(&key).is_none() {
                                return Err(format!(
                                    "KeyError: ({}, {}, {}) in baseDogmaLocation.UnfitItemFromLocation",
                                    key.0, key.1, key.2
                                ));
                            }
                            if self.sublocations_by_flag.get(&(key.0, key.1)) == Some(&key) {
                                self.sublocations_by_flag.remove(&(key.0, key.1));
                            }
                            self.godma_primed.remove(&key);
                        } else {
                            // clientDogmaLocation.py:410-413 + LocationDogmaItem.SetSubLocation L63-64
                            if self.sublocations_by_flag.get(&(key.0, key.1)) != Some(&key) {
                                if let Some(existing) =
                                    self.sublocations_by_flag.get(&(key.0, key.1))
                                {
                                    return Err(format!(
                                        "SetSubLocation collision at flag {}: existing {existing:?}, new {key:?}",
                                        key.1
                                    ));
                                }
                                self.sublocations_by_flag.insert((key.0, key.1), key);
                            }
                            self.dogma_items.insert(key, new_val);
                            if let Some(gp) = self.godma_primed.get_mut(&key) {
                                *gp = new_val;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn has_sublocation_prime(
    notifs: &[crate::router::PendingMachoNotification],
    ship_id: i64,
    flag_u16: u16,
    type_id: u32,
    expected_qty: f64,
) -> Option<usize> {
    notifs.iter().position(|n| {
        if n.event != "OnGodmaPrimeItem"
            || n.args.first().and_then(PyRep::as_i64) != Some(ship_id)
        {
            return false;
        }
        let Some(row) = n.args.get(1) else {
            return false;
        };
        let key_ok = matches!(
            row.dict_get("itemID"),
            Some(PyRep::Tuple(sub))
                if sub.len() == 3
                    && sub[0].as_i64() == Some(ship_id)
                    && sub[1].as_i64() == Some(i64::from(flag_u16))
                    && sub[2].as_i64() == Some(i64::from(type_id))
        );
        let qty_ok = match row.dict_get("attributes") {
            Some(PyRep::Dict(entries)) => entries.iter().any(|(k, v)| {
                k.as_i64() == Some(i64::from(eve_sde::attr_ids::QUANTITY))
                    && v.as_f64().is_some_and(|q| (q - expected_qty).abs() < 1e-6)
            }),
            _ => false,
        };
        key_ok && qty_ok && matches!(row.dict_get("invItem"), Some(PyRep::None))
    })
}

fn setup_rifter_docked_for_sublocation_test(
    char_id: i64,
    station_id: i64,
    ship_id: i64,
) -> (ServerContext, SessionState, BoundObjectEntry, BoundObjectEntry) {
    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = 1;
        ch.name = "SublocRifterPilot".into();
        ch.corporation_id = 1_000_170;
        ch.station_id = Some(station_id);
        ch.structure_id = None;
        ch.solar_system_id = 30_000_142;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        let sk_map = snap.skills.entry(char_id).or_default();
        for sid in [
            3300_u32, 3302, 3318, 3402, 3412, 3413, 3425, 3426, 3432, 13_278, 21_718, 25_810,
            25_811, 25_812,
        ] {
            sk_map.insert(
                sid,
                TrainedSkillRecord {
                    type_id: sid,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587, // Rifter
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });

    let mut session = SessionState::new(char_id as u64);
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.corporation_id = Some(1_000_170);
    session.station_id = Some(station_id);
    session.solar_system_id = Some(30_000_142);
    session.ship_id = Some(ship_id);
    ctx.sync_session(&mut session);
    ctx.db
        .acquire_online_lock(1, session.session_id, Some(char_id), true, ctx.now_unix())
        .expect("char online");

    let ship_bound = crate::router::BoundObjectEntry {
        bound_id: 1,
        session_id: session.session_id,
        user_id: 1,
        character_id: char_id,
        service: "invbroker".into(),
        object_id: ship_id,
        oid_str: "bound_ship".into(),
        ref_id: 1,
        is_simulated_stub: false,
    };
    let hangar_bound = crate::router::BoundObjectEntry {
        bound_id: 2,
        session_id: session.session_id,
        user_id: 1,
        character_id: char_id,
        service: "invbroker".into(),
        object_id: station_id,
        oid_str: "bound_station".into(),
        ref_id: 2,
        is_simulated_stub: false,
    };
    (ctx, session, ship_bound, hangar_bound)
}

#[tokio::test]
async fn invbroker_add_ammo_into_slot_registers_sublocation_before_unload_1780() {
    // Reproduces #1780: docked Rifter fits autocannon (484) in HiSlot1 (28), loads 40x Carbonized
    // Lead S (178) via inv_ship.Add(ammo_id, station_id, flag=28), takes module offline, then
    // unloads ammo via inv_hangar.Add(ammo_id, ship_id, flag=4).
    let (char_id, station_id, ship_id) = (96_680_001_i64, 60_003_760_i64, 96_680_100_i64);
    let (turret_id, ammo_id) = (200_023_775_i64, 200_023_778_i64);
    let (ctx, mut session, ship_bound, hangar_bound) =
        setup_rifter_docked_for_sublocation_test(char_id, station_id, ship_id);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            turret_id,
            InventoryItemRecord {
                item_id: turret_id,
                type_id: 484, // 125mm Gatling AutoCannon I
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
            ammo_id,
            InventoryItemRecord {
                item_id: ammo_id,
                type_id: 178, // Carbonized Lead S
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 40,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    let mut shadow =
        eve_testkit::shadow_client::ShadowClient::from_world(char_id, &ctx.db, Some(&ctx.sde));
    let mut client_dogma = V24ClientDogmaSublocationTracker::new(ship_id);
    let _ = ctx.drain_notifications_for_char(char_id);

    // 1. Fit turret into HiSlot1 (28) and online it.
    let mut fit_kw = HashMap::new();
    fit_kw.insert("flag".into(), PyRep::Integer(28));
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(turret_id), PyRep::Integer(station_id)],
        &fit_kw,
    )
    .await
    .expect("handled")
    .expect("fit turret into HiSlot1");
    let fit_notifs = ctx.drain_notifications_for_char(char_id);
    client_dogma.apply(&fit_notifs).expect("fit turret dogma");
    for n in &fit_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }

    handle(
        &ctx,
        &mut session,
        None,
        "dogmaIM",
        "SetModuleOnline",
        &[PyRep::Integer(ship_id), PyRep::Integer(turret_id)],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("online turret");
    let online_notifs = ctx.drain_notifications_for_char(char_id);
    client_dogma.apply(&online_notifs).expect("online dogma");
    for n in &online_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }

    // 2. Load 40x Carbonized Lead S (178) via inv_ship.Add(ammo_id, 60003760, flag=28).
    let load_rep = handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(ammo_id), PyRep::Integer(station_id)],
        &fit_kw,
    )
    .await
    .expect("handled")
    .expect("invbroker.Add loads Carbonized Lead S into slot 28");
    assert_eq!(load_rep.dict_get("typeID"), Some(&PyRep::Integer(178)));
    assert_eq!(load_rep.dict_get("flagID"), Some(&PyRep::Integer(28)));
    assert_eq!(load_rep.dict_get("quantity"), Some(&PyRep::Integer(40)));

    let load_notifs = ctx.drain_notifications_for_char(char_id);
    let prime_idx = has_sublocation_prime(&load_notifs, ship_id, 28, 178, 40.0)
        .expect("invbroker.Add charge load must emit OnGodmaPrimeItem for (ship, 28, 178)");
    let attr_idx = load_notifs
        .iter()
        .position(|n| {
            n.event == "OnModuleAttributeChanges"
                && find_module_attr_delta(
                    std::slice::from_ref(n),
                    ship_id,
                    Some(28),
                    178,
                    eve_sde::attr_ids::QUANTITY,
                ) == Some((0.0, 40.0))
        })
        .expect("invbroker.Add charge load must emit OnModuleAttributeChanges attr 805 (0 -> 40)");
    let loaded_idx = load_notifs
        .iter()
        .position(|n| n.event == "OnChargeLoadedToModule")
        .expect("OnChargeLoadedToModule emitted");
    assert!(
        prime_idx < loaded_idx && attr_idx < loaded_idx,
        "sublocation prime ({prime_idx}) and attr 805 ({attr_idx}) must precede OnChargeLoadedToModule ({loaded_idx})"
    );
    client_dogma
        .apply(&load_notifs)
        .expect("clientDogmaLocation registers (ship, 28, 178)");
    assert_eq!(
        client_dogma.dogma_items.get(&(ship_id, 28, 178)),
        Some(&40.0)
    );
    assert_eq!(
        client_dogma.godma_primed.get(&(ship_id, 28, 178)),
        Some(&40.0)
    );
    for n in &load_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }
    shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));

    // 3. Take turret offline, then unload ammo back to station hangar via inv_hangar.Add(ammo_id, ship_id, flag=4).
    handle(
        &ctx,
        &mut session,
        None,
        "dogmaIM",
        "TakeModuleOffline",
        &[PyRep::Integer(ship_id), PyRep::Integer(turret_id)],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("TakeModuleOffline");
    let off_notifs = ctx.drain_notifications_for_char(char_id);
    client_dogma.apply(&off_notifs).expect("offline dogma");
    for n in &off_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }

    let mut hangar_kw = HashMap::new();
    hangar_kw.insert("flag".into(), PyRep::Integer(InventoryFlag::Hangar as i64));
    handle(
        &ctx,
        &mut session,
        Some(&hangar_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(ammo_id), PyRep::Integer(ship_id)],
        &hangar_kw,
    )
    .await
    .expect("handled")
    .expect("inv_hangar.Add unloads ammo back to station hangar");

    let unload_notifs = ctx.drain_notifications_for_char(char_id);
    assert_eq!(
        find_module_attr_delta(
            &unload_notifs,
            ship_id,
            Some(28),
            178,
            eve_sde::attr_ids::QUANTITY,
        ),
        Some((40.0, 0.0)),
        "unloading charge from slot 28 must emit attr 805: 40 -> 0"
    );
    // Must NOT raise KeyError: (ship_id, 28, 178) in baseDogmaLocation.UnfitItemFromLocation!
    client_dogma
        .apply(&unload_notifs)
        .expect("expelling (ship_id, 28, 178) must succeed without KeyError (#1780)");
    assert!(client_dogma.dogma_items.is_empty());
    assert!(client_dogma.sublocations_by_flag.is_empty());
    for n in &unload_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }
    shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));
}

#[tokio::test]
async fn invbroker_add_probes_into_slot_undock_and_launch_expels_cleanly_1765() {
    // Reproduces #1765: docked Rifter fits Core Probe Launcher I (17938) in HiSlot1 (28), loads
    // 8x Core Scanner Probe I (30013) via inv_ship.Add(probe_id, station_id, flag=28), onlines
    // launcher, undocks (same active ship => _MakeShipActive early return), and activates launcher
    // in space to launch all 8 probes (emitting attr 805 -> 0.0).
    let (char_id, station_id, ship_id, sys_id) =
        (96_681_001_i64, 60_003_760_i64, 96_681_100_i64, 30_000_142_u32);
    let (launcher_id, probe_id) = (200_024_143_i64, 200_024_144_i64);
    let (ctx, mut session, ship_bound, _hangar_bound) =
        setup_rifter_docked_for_sublocation_test(char_id, station_id, ship_id);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            launcher_id,
            InventoryItemRecord {
                item_id: launcher_id,
                type_id: 17_938, // Core Probe Launcher I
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
            probe_id,
            InventoryItemRecord {
                item_id: probe_id,
                type_id: 30_013, // Core Scanner Probe I
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 8,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    let mut shadow =
        eve_testkit::shadow_client::ShadowClient::from_world(char_id, &ctx.db, Some(&ctx.sde));
    let mut client_dogma = V24ClientDogmaSublocationTracker::new(ship_id);
    let _ = ctx.drain_notifications_for_char(char_id);

    let mut fit_kw = HashMap::new();
    fit_kw.insert("flag".into(), PyRep::Integer(28));
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(launcher_id), PyRep::Integer(station_id)],
        &fit_kw,
    )
    .await
    .expect("handled")
    .expect("fit Core Probe Launcher I into HiSlot1");
    let fit_notifs = ctx.drain_notifications_for_char(char_id);
    client_dogma.apply(&fit_notifs).expect("fit launcher dogma");
    for n in &fit_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }

    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(probe_id), PyRep::Integer(station_id)],
        &fit_kw,
    )
    .await
    .expect("handled")
    .expect("load 8x Core Scanner Probe I into HiSlot1 via invbroker.Add");
    let load_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        has_sublocation_prime(&load_notifs, ship_id, 28, 30_013, 8.0).is_some(),
        "invbroker.Add probe load must emit OnGodmaPrimeItem for (ship, 28, 30013)"
    );
    assert_eq!(
        find_module_attr_delta(
            &load_notifs,
            ship_id,
            Some(28),
            30_013,
            eve_sde::attr_ids::QUANTITY,
        ),
        Some((0.0, 8.0)),
        "invbroker.Add probe load must emit OnModuleAttributeChanges attr 805 (0 -> 8)"
    );
    client_dogma
        .apply(&load_notifs)
        .expect("clientDogmaLocation registers (ship, 28, 30013)");
    assert_eq!(
        client_dogma.dogma_items.get(&(ship_id, 28, 30_013)),
        Some(&8.0)
    );
    for n in &load_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }

    handle(
        &ctx,
        &mut session,
        None,
        "dogmaIM",
        "SetModuleOnline",
        &[PyRep::Integer(ship_id), PyRep::Integer(launcher_id)],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("SetModuleOnline launcher");
    let online_notifs = ctx.drain_notifications_for_char(char_id);
    client_dogma.apply(&online_notifs).expect("online dogma");
    for n in &online_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }

    // Transition pilot & ship to space (Undock): same active ship triggers clientDogmaLocation
    // `_MakeShipActive` early return, preserving pre-undock `dogmaItems` without reloading shipState.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = sys_id;
        }
        if let Some(sh) = snap.items.get_mut(&ship_id) {
            sh.location_id = i64::from(sys_id);
            sh.flag = InventoryFlag::None;
        }
    });
    session.station_id = None;
    session.structure_id = None;
    session.solar_system_id = Some(sys_id);
    ctx.sync_session(&mut session);
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    sys_handle
        .spawn_ball(eve_destiny::Ball {
            id: ship_id,
            type_id: 587,
            position: glam::DVec3::new(-107_303_288_452.0, -18_744_976_261.0, 436_488_981_793.0),
            velocity: glam::DVec3::ZERO,
            max_velocity: 350.0,
            inertia: 3.0,
            mass: 1_000_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await
        .expect("spawn ship ball in Jita");
    let _ = ctx.drain_notifications_for_char(char_id);
    let _all_info = handle(
        &ctx,
        &mut session,
        None,
        "dogmaIM",
        "GetAllInfo",
        &[],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("GetAllInfo in space");
    client_dogma.on_same_ship_session_refresh(ship_id);
    let _ = ctx.drain_notifications_for_char(char_id);
    // Re-sync shadow from post-undock state before launching probes.
    shadow = eve_testkit::shadow_client::ShadowClient::from_world(char_id, &ctx.db, Some(&ctx.sde));

    // Activate Core Probe Launcher I to launch all 8 probes (remaining_in_launcher == 0).
    let launch_rep = handle(
        &ctx,
        &mut session,
        None,
        "dogmaIM",
        "Activate",
        &[PyRep::Integer(launcher_id), PyRep::String("default".into())],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("Activate Core Probe Launcher I launches 8 probes");
    assert_eq!(launch_rep.dict_get("launchedCount"), Some(&PyRep::Integer(8)));

    let launch_notifs = ctx.drain_notifications_for_char(char_id);
    assert_eq!(
        find_module_attr_delta(
            &launch_notifs,
            ship_id,
            Some(28),
            30_013,
            eve_sde::attr_ids::QUANTITY,
        ),
        Some((8.0, 0.0)),
        "launching last 8 probes must expel sublocation attr 805: 8 -> 0"
    );
    // Must NOT raise KeyError: (ship_id, 28, 30013) in baseDogmaLocation.UnfitItemFromLocation!
    client_dogma
        .apply(&launch_notifs)
        .expect("expelling (ship_id, 28, 30013) on probe launch must succeed without KeyError (#1765)");
    assert!(client_dogma.dogma_items.is_empty());
    assert!(client_dogma.sublocations_by_flag.is_empty());
    for n in &launch_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }
    shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));
}

#[tokio::test]
async fn invbroker_add_charge_topup_swap_noop_reslot_and_fit_fitting_sublocations() {
    let (char_id, station_id, ship_id) = (96_682_001_i64, 60_003_760_i64, 96_682_100_i64);
    let (turret_id, ammo_a1, ammo_a2, ammo_b) =
        (96_682_201_i64, 96_682_202_i64, 96_682_203_i64, 96_682_204_i64);
    let (ctx, mut session, ship_bound, hangar_bound) =
        setup_rifter_docked_for_sublocation_test(char_id, station_id, ship_id);
    ctx.db.with_mut_snapshot(|snap| {
        for (id, tid, qty) in [
            (turret_id, 484_u32, 1_i32),
            (ammo_a1, 178_u32, 20_i32), // Carbonized Lead S x20
            (ammo_a2, 178_u32, 20_i32), // Carbonized Lead S x20 (top-up)
            (ammo_b, 179_u32, 40_i32),  // Nuclear S x40 (swap)
        ] {
            snap.items.insert(
                id,
                InventoryItemRecord {
                    item_id: id,
                    type_id: tid,
                    owner_id: char_id,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: qty,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });
    let mut client_dogma = V24ClientDogmaSublocationTracker::new(ship_id);
    let _ = ctx.drain_notifications_for_char(char_id);

    let mut hi1_kw = HashMap::new();
    hi1_kw.insert("flag".into(), PyRep::Integer(28));
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(turret_id), PyRep::Integer(station_id)],
        &hi1_kw,
    )
    .await
    .expect("handled")
    .expect("fit turret");
    let _ = ctx.drain_notifications_for_char(char_id);

    // 1. Initial load: 20x Carbonized Lead S (178).
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(ammo_a1), PyRep::Integer(station_id)],
        &hi1_kw,
    )
    .await
    .expect("handled")
    .expect("load 20x 178");
    let n1 = ctx.drain_notifications_for_char(char_id);
    assert!(has_sublocation_prime(&n1, ship_id, 28, 178, 20.0).is_some());
    assert_eq!(
        find_module_attr_delta(&n1, ship_id, Some(28), 178, eve_sde::attr_ids::QUANTITY),
        Some((0.0, 20.0))
    );
    client_dogma.apply(&n1).expect("initial load 20x 178");

    // 2. Top-up same type: +20x Carbonized Lead S -> 40x without spurious expel or re-prime.
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(ammo_a2), PyRep::Integer(station_id)],
        &hi1_kw,
    )
    .await
    .expect("handled")
    .expect("top up +20x 178");
    let n2 = ctx.drain_notifications_for_char(char_id);
    assert!(
        has_sublocation_prime(&n2, ship_id, 28, 178, 40.0).is_none(),
        "same-item top-up must not re-prime existing sublocation"
    );
    assert_eq!(
        find_module_attr_delta(&n2, ship_id, Some(28), 178, eve_sde::attr_ids::QUANTITY),
        Some((20.0, 40.0))
    );
    client_dogma.apply(&n2).expect("top-up 20 -> 40");
    assert_eq!(client_dogma.dogma_items.get(&(ship_id, 28, 178)), Some(&40.0));

    // 3. Idempotent no-op: re-adding already-loaded charge to same slot emits no attr 805 change.
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(ammo_a1), PyRep::Integer(ship_id)],
        &hi1_kw,
    )
    .await
    .expect("handled")
    .expect("idempotent same-slot add");
    let n3 = ctx.drain_notifications_for_char(char_id);
    assert_eq!(
        find_module_attr_delta(&n3, ship_id, Some(28), 178, eve_sde::attr_ids::QUANTITY),
        None,
        "idempotent same-slot charge add must not emit redundant attr 805 delta"
    );
    client_dogma.apply(&n3).expect("idempotent no-op");

    // 4. Swap charge type 178 -> 179: must expel 178 (40 -> 0) BEFORE priming/loading 179 (0 -> 40).
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(ammo_b), PyRep::Integer(station_id)],
        &hi1_kw,
    )
    .await
    .expect("handled")
    .expect("swap 178 -> 179");
    let n4 = ctx.drain_notifications_for_char(char_id);
    let expel_idx = n4
        .iter()
        .position(|n| {
            find_module_attr_delta(
                std::slice::from_ref(n),
                ship_id,
                Some(28),
                178,
                eve_sde::attr_ids::QUANTITY,
            ) == Some((40.0, 0.0))
        })
        .expect("swap must expel old charge 178 (40 -> 0)");
    let new_prime_idx = has_sublocation_prime(&n4, ship_id, 28, 179, 40.0)
        .expect("swap must prime new charge 179");
    let new_attr_idx = n4
        .iter()
        .position(|n| {
            find_module_attr_delta(
                std::slice::from_ref(n),
                ship_id,
                Some(28),
                179,
                eve_sde::attr_ids::QUANTITY,
            ) == Some((0.0, 40.0))
        })
        .expect("swap must emit new charge 179 attr 805 (0 -> 40)");
    assert!(
        expel_idx < new_prime_idx && expel_idx < new_attr_idx,
        "expel ({expel_idx}) must precede new prime ({new_prime_idx}) and new attr 805 ({new_attr_idx})"
    );
    client_dogma
        .apply(&n4)
        .expect("swap 178 -> 179 must expel before SetSubLocation (no collision)");
    assert!(!client_dogma.dogma_items.contains_key(&(ship_id, 28, 178)));
    assert_eq!(client_dogma.dogma_items.get(&(ship_id, 28, 179)), Some(&40.0));

    // 5. Reslot charged turret HiSlot1 (28) -> HiSlot0 (27) and then unload charge from HiSlot0 (27).
    let mut hi0_kw = HashMap::new();
    hi0_kw.insert("flag".into(), PyRep::Integer(27));
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(turret_id), PyRep::Integer(ship_id)],
        &hi0_kw,
    )
    .await
    .expect("handled")
    .expect("reslot charged turret 28 -> 27");
    let n5 = ctx.drain_notifications_for_char(char_id);
    assert_eq!(
        find_module_attr_delta(&n5, ship_id, Some(28), 179, eve_sde::attr_ids::QUANTITY),
        Some((40.0, 0.0))
    );
    assert_eq!(
        find_module_attr_delta(&n5, ship_id, Some(27), 179, eve_sde::attr_ids::QUANTITY),
        Some((0.0, 40.0))
    );
    client_dogma
        .apply(&n5)
        .expect("reslot 28 -> 27 must register (ship, 27, 179)");
    assert_eq!(client_dogma.dogma_items.get(&(ship_id, 27, 179)), Some(&40.0));

    let mut hangar_kw = HashMap::new();
    hangar_kw.insert("flag".into(), PyRep::Integer(InventoryFlag::Hangar as i64));
    handle(
        &ctx,
        &mut session,
        Some(&hangar_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(ammo_b), PyRep::Integer(ship_id)],
        &hangar_kw,
    )
    .await
    .expect("handled")
    .expect("unload reslotted charge from HiSlot0 to hangar");
    let n6 = ctx.drain_notifications_for_char(char_id);
    client_dogma
        .apply(&n6)
        .expect("unloading reslotted charge from slot 27 must not raise KeyError");
    assert!(client_dogma.dogma_items.is_empty());

    // 6. FitFitting with a charge placed directly in HiSlot2 (29) also registers sublocation.
    let (fit_turret_id, fit_ammo_id) = (96_682_301_i64, 96_682_302_i64);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            fit_turret_id,
            InventoryItemRecord {
                item_id: fit_turret_id,
                type_id: 484,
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
            fit_ammo_id,
            InventoryItemRecord {
                item_id: fit_ammo_id,
                type_id: 178,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 30,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    let fit_data = PyRep::List(vec![
        PyRep::Tuple(vec![
            PyRep::Integer(484),
            PyRep::Integer(29),
            PyRep::Integer(1),
        ]),
        PyRep::Tuple(vec![
            PyRep::Integer(178),
            PyRep::Integer(29),
            PyRep::Integer(30),
        ]),
    ]);
    let mut fit_kv_kw = HashMap::new();
    fit_kv_kw.insert("fitData".into(), fit_data);
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "FitFitting",
        &[PyRep::Integer(ship_id)],
        &fit_kv_kw,
    )
    .await
    .expect("handled")
    .expect("FitFitting with slot charge succeeds");
    let n7 = ctx.drain_notifications_for_char(char_id);
    assert!(
        has_sublocation_prime(&n7, ship_id, 29, 178, 30.0).is_some(),
        "FitFitting slot charge must emit OnGodmaPrimeItem"
    );
    assert_eq!(
        find_module_attr_delta(&n7, ship_id, Some(29), 178, eve_sde::attr_ids::QUANTITY),
        Some((0.0, 30.0)),
        "FitFitting slot charge must emit attr 805 (0 -> 30)"
    );
    client_dogma
        .apply(&n7)
        .expect("FitFitting registers (ship, 29, 178)");

    let slot29_charge_id = ctx.db.with_snapshot(|snap| {
        snap.items
            .items_in_location_with_flag(ship_id, InventoryFlag::HiSlot2)
            .find(|i| i.type_id == 178)
            .map(|i| i.item_id)
            .expect("slot 29 charge")
    });
    handle(
        &ctx,
        &mut session,
        Some(&hangar_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(slot29_charge_id), PyRep::Integer(ship_id)],
        &hangar_kw,
    )
    .await
    .expect("handled")
    .expect("unload FitFitting slot 29 charge");
    let n8 = ctx.drain_notifications_for_char(char_id);
    client_dogma
        .apply(&n8)
        .expect("unloading FitFitting slot charge must succeed without KeyError");
    assert!(client_dogma.dogma_items.is_empty());
}

#[tokio::test]
async fn invbroker_add_charge_into_slot_negative_cases_emit_no_sublocation_notices() {
    let (char_id, other_char_id, station_id, ship_id) =
        (96_683_001_i64, 96_683_002_i64, 60_003_760_i64, 96_683_100_i64);
    let (turret_id, probe_id, locked_ammo_id, foreign_ammo_id, loaded_ammo_id) = (
        96_683_201_i64,
        96_683_202_i64,
        96_683_203_i64,
        96_683_204_i64,
        96_683_205_i64,
    );
    let (ctx, mut session, ship_bound, _hangar_bound) =
        setup_rifter_docked_for_sublocation_test(char_id, station_id, ship_id);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            turret_id,
            InventoryItemRecord {
                item_id: turret_id,
                type_id: 484, // 125mm Gatling AutoCannon I fitted in HiSlot1 (28)
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot1,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            probe_id,
            InventoryItemRecord {
                item_id: probe_id,
                type_id: 30_013, // Core Scanner Probe I (incompatible with autocannon)
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 8,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            locked_ammo_id,
            InventoryItemRecord {
                item_id: locked_ammo_id,
                type_id: 178,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Locked,
                quantity: 40,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            foreign_ammo_id,
            InventoryItemRecord {
                item_id: foreign_ammo_id,
                type_id: 178,
                owner_id: other_char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 40,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            loaded_ammo_id,
            InventoryItemRecord {
                item_id: loaded_ammo_id,
                type_id: 178,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot1,
                quantity: 20,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            96_683_206_i64,
            InventoryItemRecord {
                item_id: 96_683_206_i64,
                type_id: 484, // Second turret in HiSlot0 (27) for cross-slot negative check
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });
    let _ = ctx.drain_notifications_for_char(char_id);

    let assert_no_subloc_notifs = |ctx: &ServerContext, label: &str| {
        let notifs = ctx.drain_notifications_for_char(char_id);
        assert!(
            !notifs.iter().any(|n| matches!(
                n.event.as_str(),
                "OnGodmaPrimeItem" | "OnModuleAttributeChanges" | "OnChargeLoadedToModule"
            )),
            "{label} must emit zero sublocation/charge notifications: {notifs:?}"
        );
    };

    // 1. Incompatible charge type into turret slot -> IncompatibleAmmo, zero notifications.
    let mut hi1_kw = HashMap::new();
    hi1_kw.insert("flag".into(), PyRep::Integer(28));
    let err = handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(probe_id), PyRep::Integer(station_id)],
        &hi1_kw,
    )
    .await
    .expect("handled")
    .expect_err("probe into autocannon must fail");
    assert_eq!(err.code, "IncompatibleAmmo");
    assert_no_subloc_notifs(&ctx, "IncompatibleAmmo");

    // 2. Charge into empty slot (HiSlot2 = 29, no weapon fitted) -> NoWeaponFitted, zero notifications.
    let mut hi2_kw = HashMap::new();
    hi2_kw.insert("flag".into(), PyRep::Integer(29));
    let err = handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(probe_id), PyRep::Integer(station_id)],
        &hi2_kw,
    )
    .await
    .expect("handled")
    .expect_err("charge into empty slot must fail");
    assert_eq!(err.code, "NoWeaponFitted");
    assert_no_subloc_notifs(&ctx, "NoWeaponFitted");

    // 3. Locked charge -> ItemLocked, zero notifications.
    let err = handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(locked_ammo_id), PyRep::Integer(station_id)],
        &hi1_kw,
    )
    .await
    .expect("handled")
    .expect_err("locked charge must fail");
    assert_eq!(err.code, "ItemLocked");
    assert_no_subloc_notifs(&ctx, "locked charge");

    // 4. Foreign-owned charge -> AmmoNotReachable, zero notifications.
    let err = handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(foreign_ammo_id), PyRep::Integer(station_id)],
        &hi1_kw,
    )
    .await
    .expect("handled")
    .expect_err("foreign charge must fail");
    assert_eq!(err.code, "AmmoNotReachable");
    assert_no_subloc_notifs(&ctx, "foreign charge");

    // 5. Charge currently inside another fitting slot (HiSlot1 -> HiSlot0) -> AmmoNotReachable, zero notifications.
    let mut hi0_kw = HashMap::new();
    hi0_kw.insert("flag".into(), PyRep::Integer(27));
    let err = handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(loaded_ammo_id), PyRep::Integer(ship_id)],
        &hi0_kw,
    )
    .await
    .expect("handled")
    .expect_err("cross-slot direct charge move must fail");
    assert_eq!(err.code, "AmmoNotReachable");
    assert_no_subloc_notifs(&ctx, "cross-slot charge move");
}

fn collect_subloc_qty_events(
    notifs: &[crate::router::PendingMachoNotification],
    ship_id: i64,
    flag_u16: u16,
    type_id: u32,
) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    for n in notifs {
        if n.event != "OnModuleAttributeChanges" {
            continue;
        }
        let Some(PyRep::List(entries)) = n.args.first() else {
            continue;
        };
        for e in entries {
            let (PyRep::Tuple(t) | PyRep::List(t)) = e else {
                continue;
            };
            let slice = if t.first().and_then(|v| v.as_str()) == Some("OnModuleAttributeChange") {
                &t[1..]
            } else {
                t.as_slice()
            };
            if slice.len() < 6
                || slice[2].as_i64() != Some(i64::from(eve_sde::attr_ids::QUANTITY))
            {
                continue;
            }
            let PyRep::Tuple(sub) = &slice[1] else {
                continue;
            };
            if sub.len() == 3
                && sub[0].as_i64() == Some(ship_id)
                && sub[1].as_i64() == Some(i64::from(flag_u16))
                && sub[2].as_i64() == Some(i64::from(type_id))
            {
                if let (Some(new_val), Some(old_val)) = (slice[4].as_f64(), slice[5].as_f64()) {
                    out.push((old_val, new_val));
                }
            }
        }
    }
    out
}

#[tokio::test]
async fn fit_fitting_multi_hangar_stacks_merges_slot_and_survives_topup_noop_swap_reslot_unload_f01()
{
    let char_id = 90_000_001_i64;
    let station_id = 60_003_760_i64;
    let ship_id = 96_684_100_i64;
    let gun_id = 96_684_101_i64;
    let hangar_ammo_a = 96_684_102_i64;
    let hangar_ammo_b = 96_684_103_i64;
    let cargo_topup_id = 96_684_104_i64;
    let cargo_swap_id = 96_684_105_i64;

    let (ctx, mut session, ship_bound, hangar_bound) =
        setup_rifter_docked_for_sublocation_test(char_id, station_id, ship_id);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            gun_id,
            eve_db::InventoryItemRecord {
                item_id: gun_id,
                type_id: 484, // 125mm Gatling AutoCannon I
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        // Two separate unstacked hangar piles of Carbonized Lead S (178): 10 + 15 = 25.
        snap.items.insert(
            hangar_ammo_a,
            eve_db::InventoryItemRecord {
                item_id: hangar_ammo_a,
                type_id: 178,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 10,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            hangar_ammo_b,
            eve_db::InventoryItemRecord {
                item_id: hangar_ammo_b,
                type_id: 178,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 15,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            cargo_topup_id,
            eve_db::InventoryItemRecord {
                item_id: cargo_topup_id,
                type_id: 178,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 10,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            cargo_swap_id,
            eve_db::InventoryItemRecord {
                item_id: cargo_swap_id,
                type_id: 179, // Nuclear S
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 20,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    let mut shadow =
        eve_testkit::shadow_client::ShadowClient::from_world(char_id, &ctx.db, Some(&ctx.sde));
    let mut tracker = V24ClientDogmaSublocationTracker::new(ship_id);

    // 1. FitFitting pulls 25x Carbonized Lead S from two hangar stacks (10 + 15) into HiSlot1 (28).
    let fit_data = PyRep::List(vec![
        PyRep::Tuple(vec![
            PyRep::Integer(484),
            PyRep::Integer(28),
            PyRep::Integer(1),
        ]),
        PyRep::Tuple(vec![
            PyRep::Integer(178),
            PyRep::Integer(28),
            PyRep::Integer(25),
        ]),
    ]);
    let fit_res = handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "FitFitting",
        &[PyRep::Integer(ship_id), fit_data],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("multi-stack FitFitting must succeed");
    assert_eq!(fit_res, PyRep::List(vec![]));

    let slot_stacks_after_fit: Vec<eve_db::InventoryItemRecord> = ctx.db.with_snapshot(|snap| {
        snap.items
            .items_in_location_with_flag(ship_id, InventoryFlag::HiSlot1)
            .filter(|i| i.type_id == 178)
            .cloned()
            .collect()
    });
    assert_eq!(
        slot_stacks_after_fit.len(),
        1,
        "FitFitting must merge stackable slot charges into one stack: {slot_stacks_after_fit:?}"
    );
    assert_eq!(slot_stacks_after_fit[0].quantity, 25);
    assert!(
        !slot_stacks_after_fit[0].singleton,
        "stackable slot charge must remain non-singleton"
    );
    let merged_slot_charge_id = slot_stacks_after_fit[0].item_id;

    let fit_notifs = ctx.drain_notifications_for_char(char_id);
    for n in &fit_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }
    assert!(
        has_sublocation_prime(&fit_notifs, ship_id, 28, 178, 25.0).is_some(),
        "FitFitting must prime sublocation at aggregated qty 25: {fit_notifs:?}"
    );
    let fit_attr = collect_subloc_qty_events(&fit_notifs, ship_id, 28, 178);
    assert_eq!(fit_attr, vec![(0.0, 25.0)]);
    tracker
        .apply(&fit_notifs)
        .expect("FitFitting sublocation registration must succeed");
    assert_eq!(tracker.dogma_items.get(&(ship_id, 28, 178)), Some(&25.0));
    shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));

    // 2. Top-up +10 from Cargo -> 25 -> 35 (no spurious prime).
    let mut hi1_kw = HashMap::new();
    hi1_kw.insert("flag".into(), PyRep::Integer(28));
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(cargo_topup_id), PyRep::Integer(ship_id)],
        &hi1_kw,
    )
    .await
    .expect("handled")
    .expect("top-up must succeed");
    let topup_notifs = ctx.drain_notifications_for_char(char_id);
    for n in &topup_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }
    assert!(
        has_sublocation_prime(&topup_notifs, ship_id, 28, 178, 35.0).is_none(),
        "same-type top-up must not emit redundant OnGodmaPrimeItem: {topup_notifs:?}"
    );
    assert_eq!(
        collect_subloc_qty_events(&topup_notifs, ship_id, 28, 178),
        vec![(25.0, 35.0)]
    );
    tracker
        .apply(&topup_notifs)
        .expect("top-up must update tracker cleanly");
    assert_eq!(tracker.dogma_items.get(&(ship_id, 28, 178)), Some(&35.0));
    shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));

    // 3. Idempotent re-add of loaded charge -> zero prime and zero attr 805.
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[
            PyRep::Integer(merged_slot_charge_id),
            PyRep::Integer(ship_id),
        ],
        &hi1_kw,
    )
    .await
    .expect("handled")
    .expect("idempotent re-add must succeed");
    let noop_notifs = ctx.drain_notifications_for_char(char_id);
    for n in &noop_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }
    assert!(
        !noop_notifs.iter().any(|n| n.event == "OnGodmaPrimeItem"),
        "idempotent re-add must emit no prime: {noop_notifs:?}"
    );
    assert!(
        collect_subloc_qty_events(&noop_notifs, ship_id, 28, 178).is_empty(),
        "idempotent re-add must emit no attr 805 change: {noop_notifs:?}"
    );
    tracker.apply(&noop_notifs).expect("no-op clean");
    shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));

    // 4. Swap to Nuclear S (179) -> expel 178 (35 -> 0), then prime & register 179 (0 -> 20).
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(cargo_swap_id), PyRep::Integer(ship_id)],
        &hi1_kw,
    )
    .await
    .expect("handled")
    .expect("swap must succeed");
    let swap_notifs = ctx.drain_notifications_for_char(char_id);
    for n in &swap_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }
    assert_eq!(
        collect_subloc_qty_events(&swap_notifs, ship_id, 28, 178),
        vec![(35.0, 0.0)]
    );
    assert_eq!(
        collect_subloc_qty_events(&swap_notifs, ship_id, 28, 179),
        vec![(0.0, 20.0)]
    );
    tracker
        .apply(&swap_notifs)
        .expect("swap must expel 178 before registering 179");
    assert!(!tracker.dogma_items.contains_key(&(ship_id, 28, 178)));
    assert_eq!(tracker.dogma_items.get(&(ship_id, 28, 179)), Some(&20.0));
    shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));

    // 5. Reslot HiSlot1 -> HiSlot0, then unload to Hangar.
    let mut hi0_kw = HashMap::new();
    hi0_kw.insert("flag".into(), PyRep::Integer(27));
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(gun_id), PyRep::Integer(ship_id)],
        &hi0_kw,
    )
    .await
    .expect("handled")
    .expect("reslot must succeed");
    let reslot_notifs = ctx.drain_notifications_for_char(char_id);
    for n in &reslot_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }
    assert_eq!(
        collect_subloc_qty_events(&reslot_notifs, ship_id, 28, 179),
        vec![(20.0, 0.0)]
    );
    assert_eq!(
        collect_subloc_qty_events(&reslot_notifs, ship_id, 27, 179),
        vec![(0.0, 20.0)]
    );
    tracker.apply(&reslot_notifs).expect("reslot clean");
    shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));

    let mut hangar_kw = HashMap::new();
    hangar_kw.insert("flag".into(), PyRep::Integer(4));
    handle(
        &ctx,
        &mut session,
        Some(&hangar_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(cargo_swap_id), PyRep::Integer(ship_id)],
        &hangar_kw,
    )
    .await
    .expect("handled")
    .expect("unload to hangar must succeed");
    let unload_notifs = ctx.drain_notifications_for_char(char_id);
    for n in &unload_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }
    assert_eq!(
        collect_subloc_qty_events(&unload_notifs, ship_id, 27, 179),
        vec![(20.0, 0.0)]
    );
    tracker
        .apply(&unload_notifs)
        .expect("unload after FitFitting+swap+reslot must not KeyError");
    assert!(tracker.dogma_items.is_empty());
    shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));
}

#[tokio::test]
async fn preexisting_multi_stack_slot_charges_invbroker_add_reslot_and_unfit_aggregate_symmetrically_f01()
{
    let char_id = 90_000_001_i64;
    let station_id = 60_003_760_i64;
    let ship_id = 96_685_100_i64;
    let gun_id = 96_685_101_i64;
    let stack_a = 96_685_110_i64;
    let stack_b = 96_685_111_i64;
    let topup_id = 96_685_120_i64;
    let swap_id = 96_685_121_i64;

    let (ctx, mut session, ship_bound, hangar_bound) =
        setup_rifter_docked_for_sublocation_test(char_id, station_id, ship_id);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            gun_id,
            eve_db::InventoryItemRecord {
                item_id: gun_id,
                type_id: 484, // 125mm Gatling AutoCannon I
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot1,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(gun_id, true);
    });

    let seed_two_slot_stacks = |ctx: &ServerContext, flag: InventoryFlag, id_a: i64, id_b: i64| {
        ctx.db.with_mut_snapshot(|snap| {
            let stale: Vec<i64> = snap
                .items
                .items_in_location_with_flag(ship_id, flag)
                .filter(|i| i.item_id != gun_id)
                .map(|i| i.item_id)
                .collect();
            for sid in stale {
                snap.items.remove(&sid);
            }
            snap.items.insert(
                id_a,
                eve_db::InventoryItemRecord {
                    item_id: id_a,
                    type_id: 178,
                    owner_id: char_id,
                    location_id: ship_id,
                    flag,
                    quantity: 10,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
            snap.items.insert(
                id_b,
                eve_db::InventoryItemRecord {
                    item_id: id_b,
                    type_id: 178,
                    owner_id: char_id,
                    location_id: ship_id,
                    flag,
                    quantity: 15,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        });
        let _ = ctx.drain_notifications_for_char(char_id);
    };

    let make_primed_tracker = |flag_u16: u16, qty: f64| {
        let mut t = V24ClientDogmaSublocationTracker::new(ship_id);
        t.dogma_items.insert((ship_id, flag_u16, 178), qty);
        t.sublocations_by_flag
            .insert((ship_id, flag_u16), (ship_id, flag_u16, 178));
        t.godma_primed.insert((ship_id, flag_u16, 178), qty);
        t
    };

    let mut hi1_kw = HashMap::new();
    hi1_kw.insert("flag".into(), PyRep::Integer(28));
    let mut hi0_kw = HashMap::new();
    hi0_kw.insert("flag".into(), PyRep::Integer(27));
    let mut hangar_kw = HashMap::new();
    hangar_kw.insert("flag".into(), PyRep::Integer(4));

    // (A) Idempotent re-add of non-minimum stack ID (`stack_b`, qty 15) must emit ZERO prime / attr 805.
    seed_two_slot_stacks(&ctx, InventoryFlag::HiSlot1, stack_a, stack_b);
    let mut tracker = make_primed_tracker(28, 25.0);
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(stack_b), PyRep::Integer(ship_id)],
        &hi1_kw,
    )
    .await
    .expect("handled")
    .expect("idempotent re-add of second stack must succeed");
    let noop_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        !noop_notifs.iter().any(|n| n.event == "OnGodmaPrimeItem"),
        "idempotent re-add of non-min stack must not emit OnGodmaPrimeItem: {noop_notifs:?}"
    );
    assert!(
        collect_subloc_qty_events(&noop_notifs, ship_id, 28, 178).is_empty(),
        "idempotent re-add of non-min stack must not emit attr 805: {noop_notifs:?}"
    );
    tracker.apply(&noop_notifs).expect("idempotent re-add clean");
    assert_eq!(tracker.dogma_items.get(&(ship_id, 28, 178)), Some(&25.0));

    // (B) Direct single-stack unload of `stack_a` (10) leaves `stack_b` (15) -> 25 -> 15, then 15 -> 0.
    handle(
        &ctx,
        &mut session,
        Some(&hangar_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(stack_a), PyRep::Integer(ship_id)],
        &hangar_kw,
    )
    .await
    .expect("handled")
    .expect("first stack unload must succeed");
    let unload_a = ctx.drain_notifications_for_char(char_id);
    assert_eq!(
        collect_subloc_qty_events(&unload_a, ship_id, 28, 178),
        vec![(25.0, 15.0)]
    );
    tracker
        .apply(&unload_a)
        .expect("unloading first stack must keep sublocation registered at 15");
    assert_eq!(tracker.dogma_items.get(&(ship_id, 28, 178)), Some(&15.0));

    handle(
        &ctx,
        &mut session,
        Some(&hangar_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(stack_b), PyRep::Integer(ship_id)],
        &hangar_kw,
    )
    .await
    .expect("handled")
    .expect("second stack unload must succeed");
    let unload_b = ctx.drain_notifications_for_char(char_id);
    assert_eq!(
        collect_subloc_qty_events(&unload_b, ship_id, 28, 178),
        vec![(15.0, 0.0)]
    );
    tracker
        .apply(&unload_b)
        .expect("unloading second stack must expel cleanly without KeyError");
    assert!(tracker.dogma_items.is_empty());

    // (C) Top-up +10 onto multi-stack slot (10 + 15 = 25) -> consolidates to 35, emits 25 -> 35, no prime.
    seed_two_slot_stacks(&ctx, InventoryFlag::HiSlot1, stack_a, stack_b);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            topup_id,
            eve_db::InventoryItemRecord {
                item_id: topup_id,
                type_id: 178,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 10,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    let mut tracker = make_primed_tracker(28, 25.0);
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(topup_id), PyRep::Integer(ship_id)],
        &hi1_kw,
    )
    .await
    .expect("handled")
    .expect("multi-stack top-up must succeed");
    let topup_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        !topup_notifs.iter().any(|n| n.event == "OnGodmaPrimeItem"),
        "multi-stack top-up must not emit spurious OnGodmaPrimeItem: {topup_notifs:?}"
    );
    assert_eq!(
        collect_subloc_qty_events(&topup_notifs, ship_id, 28, 178),
        vec![(25.0, 35.0)]
    );
    tracker
        .apply(&topup_notifs)
        .expect("multi-stack top-up must update tracker cleanly");
    assert_eq!(tracker.dogma_items.get(&(ship_id, 28, 178)), Some(&35.0));

    // (D) Type swap on multi-stack slot (10 + 15 of 178 -> 20 of 179) unloads BOTH stacks of 178.
    seed_two_slot_stacks(&ctx, InventoryFlag::HiSlot1, stack_a, stack_b);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            swap_id,
            eve_db::InventoryItemRecord {
                item_id: swap_id,
                type_id: 179,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 20,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    let mut tracker = make_primed_tracker(28, 25.0);
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(swap_id), PyRep::Integer(ship_id)],
        &hi1_kw,
    )
    .await
    .expect("handled")
    .expect("multi-stack type swap must succeed");
    let swap_notifs = ctx.drain_notifications_for_char(char_id);
    let remaining_178_in_slot: i32 = ctx.db.with_snapshot(|snap| {
        snap.items
            .items_in_location_with_flag(ship_id, InventoryFlag::HiSlot1)
            .filter(|i| i.type_id == 178)
            .map(|i| i.quantity)
            .sum()
    });
    assert_eq!(
        remaining_178_in_slot, 0,
        "swap must unload ALL stacks of replaced charge type"
    );
    let cargo_178_total: i32 = ctx.db.with_snapshot(|snap| {
        snap.items
            .items_in_location_with_flag(ship_id, InventoryFlag::Cargo)
            .filter(|i| i.type_id == 178)
            .map(|i| i.quantity)
            .sum()
    });
    assert_eq!(
        cargo_178_total, 25,
        "both unloaded stacks (10 + 15) must be conserved in Cargo"
    );
    assert_eq!(
        collect_subloc_qty_events(&swap_notifs, ship_id, 28, 178),
        vec![(25.0, 0.0)]
    );
    assert_eq!(
        collect_subloc_qty_events(&swap_notifs, ship_id, 28, 179),
        vec![(0.0, 20.0)]
    );
    tracker
        .apply(&swap_notifs)
        .expect("multi-stack swap must expel 178 cleanly before registering 179");
    assert!(!tracker.dogma_items.contains_key(&(ship_id, 28, 178)));
    assert_eq!(tracker.dogma_items.get(&(ship_id, 28, 179)), Some(&20.0));

    // (E) Charged-module reslot with two slot stacks (10 + 15) emits ONE 25->0 and ONE 0->25 + prime(25).
    seed_two_slot_stacks(&ctx, InventoryFlag::HiSlot1, stack_a, stack_b);
    let mut tracker = make_primed_tracker(28, 25.0);
    handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(gun_id), PyRep::Integer(ship_id)],
        &hi0_kw,
    )
    .await
    .expect("handled")
    .expect("multi-stack reslot must succeed");
    let reslot_notifs = ctx.drain_notifications_for_char(char_id);
    assert_eq!(
        collect_subloc_qty_events(&reslot_notifs, ship_id, 28, 178),
        vec![(25.0, 0.0)],
        "reslot must emit one aggregated expel on old slot"
    );
    assert_eq!(
        collect_subloc_qty_events(&reslot_notifs, ship_id, 27, 178),
        vec![(0.0, 25.0)],
        "reslot must emit one aggregated registration on new slot"
    );
    assert!(
        has_sublocation_prime(&reslot_notifs, ship_id, 27, 178, 25.0).is_some(),
        "reslot must prime new slot at aggregated qty 25: {reslot_notifs:?}"
    );
    tracker
        .apply(&reslot_notifs)
        .expect("multi-stack reslot must apply cleanly without KeyError or duplicate expel");
    assert!(!tracker.dogma_items.contains_key(&(ship_id, 28, 178)));
    assert_eq!(tracker.dogma_items.get(&(ship_id, 27, 178)), Some(&25.0));

    // (F) Charged-module unfit from HiSlot0 (holding both reslotted stacks) emits ONE 25->0 expel.
    handle(
        &ctx,
        &mut session,
        Some(&hangar_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(gun_id), PyRep::Integer(ship_id)],
        &hangar_kw,
    )
    .await
    .expect("handled")
    .expect("multi-stack module unfit must succeed");
    let unfit_notifs = ctx.drain_notifications_for_char(char_id);
    assert_eq!(
        collect_subloc_qty_events(&unfit_notifs, ship_id, 27, 178),
        vec![(25.0, 0.0)],
        "module unfit must emit one aggregated expel for multi-stack slot"
    );
    tracker
        .apply(&unfit_notifs)
        .expect("multi-stack module unfit must not KeyError on second stack");
    assert!(tracker.dogma_items.is_empty());
}

#[tokio::test]
async fn multi_stack_slot_charges_direct_unload_merges_into_ship_cargo() {
    let char_id = 96_686_001_i64;
    let station_id = 60_003_760_i64;
    let ship_id = 96_686_100_i64;
    let gun_id = 96_686_101_i64;
    let stack_a = 96_686_110_i64;
    let stack_b = 96_686_111_i64;
    let cargo_id = 96_686_120_i64;
    let stack_a2 = 96_686_130_i64;
    let stack_b2 = 96_686_131_i64;

    let (ctx, mut session, ship_bound, _) =
        setup_rifter_docked_for_sublocation_test(char_id, station_id, ship_id);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            gun_id,
            eve_db::InventoryItemRecord {
                item_id: gun_id,
                type_id: 484, // 125mm Gatling AutoCannon I
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot1,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(gun_id, true);
        snap.items.insert(
            cargo_id,
            eve_db::InventoryItemRecord {
                item_id: cargo_id,
                type_id: 178, // Carbonized Lead S
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 50,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        for (id, qty) in [(stack_a, 10_i32), (stack_b, 15_i32)] {
            snap.items.insert(
                id,
                eve_db::InventoryItemRecord {
                    item_id: id,
                    type_id: 178, // Carbonized Lead S
                    owner_id: char_id,
                    location_id: ship_id,
                    flag: InventoryFlag::HiSlot1,
                    quantity: qty,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    let mut shadow =
        eve_testkit::shadow_client::ShadowClient::from_world(char_id, &ctx.db, Some(&ctx.sde));
    let make_primed_tracker = || {
        let mut t = V24ClientDogmaSublocationTracker::new(ship_id);
        t.dogma_items.insert((ship_id, 28, 178), 25.0);
        t.sublocations_by_flag
            .insert((ship_id, 28), (ship_id, 28, 178));
        t.godma_primed.insert((ship_id, 28, 178), 25.0);
        t
    };
    let mut tracker = make_primed_tracker();

    let mut cargo_kw = HashMap::new();
    cargo_kw.insert("flag".into(), PyRep::Integer(InventoryFlag::Cargo as i64));

    // 1. Unload first slot stack (10) onto pre-existing Cargo stack (50 -> 60) via AddTxOutcome::Merged.
    let rep_a = handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(stack_a), PyRep::Integer(ship_id)],
        &cargo_kw,
    )
    .await
    .expect("handled")
    .expect("first slot stack merge into ship Cargo must succeed");
    assert_eq!(rep_a.dict_get("itemID"), Some(&PyRep::Integer(cargo_id)));
    assert_eq!(rep_a.dict_get("locationID"), Some(&PyRep::Integer(ship_id)));
    assert_eq!(
        rep_a.dict_get("flagID"),
        Some(&PyRep::Integer(InventoryFlag::Cargo as i64))
    );
    assert_eq!(rep_a.dict_get("quantity"), Some(&PyRep::Integer(60)));
    ctx.db.with_snapshot(|snap| {
        assert!(
            !snap.items.contains_key(&stack_a),
            "merged first slot stack must be deleted"
        );
        assert_eq!(snap.items[&stack_b].quantity, 15);
        assert_eq!(snap.items[&cargo_id].quantity, 60);
    });
    let merge_a_notifs = ctx.drain_notifications_for_char(char_id);
    for n in &merge_a_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }
    assert_eq!(
        collect_subloc_qty_events(&merge_a_notifs, ship_id, 28, 178),
        vec![(25.0, 15.0)]
    );
    tracker
        .apply(&merge_a_notifs)
        .expect("first merged stack unload must preserve sublocation at 15 without KeyError");
    assert_eq!(tracker.dogma_items.get(&(ship_id, 28, 178)), Some(&15.0));
    shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));

    // 2. Unload second slot stack (15) onto Cargo stack (60 -> 75) via AddTxOutcome::Merged -> 15 -> 0.
    let rep_b = handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(stack_b), PyRep::Integer(ship_id)],
        &cargo_kw,
    )
    .await
    .expect("handled")
    .expect("second slot stack merge into ship Cargo must succeed");
    assert_eq!(rep_b.dict_get("itemID"), Some(&PyRep::Integer(cargo_id)));
    assert_eq!(rep_b.dict_get("locationID"), Some(&PyRep::Integer(ship_id)));
    assert_eq!(
        rep_b.dict_get("flagID"),
        Some(&PyRep::Integer(InventoryFlag::Cargo as i64))
    );
    assert_eq!(rep_b.dict_get("quantity"), Some(&PyRep::Integer(75)));
    ctx.db.with_snapshot(|snap| {
        assert!(
            !snap.items.contains_key(&stack_b),
            "merged second slot stack must be deleted"
        );
        assert_eq!(snap.items[&cargo_id].quantity, 75);
    });
    let merge_b_notifs = ctx.drain_notifications_for_char(char_id);
    for n in &merge_b_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }
    assert_eq!(
        collect_subloc_qty_events(&merge_b_notifs, ship_id, 28, 178),
        vec![(15.0, 0.0)]
    );
    tracker
        .apply(&merge_b_notifs)
        .expect("second merged stack unload must expel sublocation cleanly without KeyError");
    assert!(tracker.dogma_items.is_empty());
    shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));

    // 3. Partial-split merge (qty=4 from stack_a2=10 while stack_b2=15 remains) -> 25 -> 21, then 21 -> 15 -> 0.
    ctx.db.with_mut_snapshot(|snap| {
        for (id, qty) in [(stack_a2, 10_i32), (stack_b2, 15_i32)] {
            snap.items.insert(
                id,
                eve_db::InventoryItemRecord {
                    item_id: id,
                    type_id: 178,
                    owner_id: char_id,
                    location_id: ship_id,
                    flag: InventoryFlag::HiSlot1,
                    quantity: qty,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    shadow.sync_from_world(&ctx.db, Some(&ctx.sde));
    let mut tracker = make_primed_tracker();

    let mut split_kw = HashMap::new();
    split_kw.insert("flag".into(), PyRep::Integer(InventoryFlag::Cargo as i64));
    split_kw.insert("qty".into(), PyRep::Integer(4));
    let split_rep = handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(stack_a2), PyRep::Integer(ship_id)],
        &split_kw,
    )
    .await
    .expect("handled")
    .expect("partial-split merge from multi-stack slot into Cargo must succeed");
    assert_eq!(split_rep.dict_get("itemID"), Some(&PyRep::Integer(cargo_id)));
    assert_eq!(split_rep.dict_get("quantity"), Some(&PyRep::Integer(79)));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&stack_a2].quantity, 6);
        assert_eq!(snap.items[&stack_b2].quantity, 15);
        assert_eq!(snap.items[&cargo_id].quantity, 79);
    });
    let split_notifs = ctx.drain_notifications_for_char(char_id);
    for n in &split_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }
    assert_eq!(
        collect_subloc_qty_events(&split_notifs, ship_id, 28, 178),
        vec![(25.0, 21.0)]
    );
    tracker
        .apply(&split_notifs)
        .expect("partial-split merge must keep sublocation at 21");
    assert_eq!(tracker.dogma_items.get(&(ship_id, 28, 178)), Some(&21.0));

    let rem_a_rep = handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(stack_a2), PyRep::Integer(ship_id)],
        &cargo_kw,
    )
    .await
    .expect("handled")
    .expect("remaining split stack merge into Cargo must succeed");
    assert_eq!(rem_a_rep.dict_get("itemID"), Some(&PyRep::Integer(cargo_id)));
    assert_eq!(rem_a_rep.dict_get("quantity"), Some(&PyRep::Integer(85)));
    let rem_a_notifs = ctx.drain_notifications_for_char(char_id);
    for n in &rem_a_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }
    assert_eq!(
        collect_subloc_qty_events(&rem_a_notifs, ship_id, 28, 178),
        vec![(21.0, 15.0)]
    );
    tracker
        .apply(&rem_a_notifs)
        .expect("remaining stack_a2 merge must keep sublocation at 15");
    assert_eq!(tracker.dogma_items.get(&(ship_id, 28, 178)), Some(&15.0));
    shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));

    let rem_b_rep = handle(
        &ctx,
        &mut session,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[PyRep::Integer(stack_b2), PyRep::Integer(ship_id)],
        &cargo_kw,
    )
    .await
    .expect("handled")
    .expect("final stack_b2 merge into Cargo must succeed");
    assert_eq!(rem_b_rep.dict_get("itemID"), Some(&PyRep::Integer(cargo_id)));
    assert_eq!(rem_b_rep.dict_get("quantity"), Some(&PyRep::Integer(100)));
    let rem_b_notifs = ctx.drain_notifications_for_char(char_id);
    for n in &rem_b_notifs {
        shadow.apply_notification(&n.event, &n.args);
    }
    assert_eq!(
        collect_subloc_qty_events(&rem_b_notifs, ship_id, 28, 178),
        vec![(15.0, 0.0)]
    );
    tracker
        .apply(&rem_b_notifs)
        .expect("final stack_b2 merge must expel cleanly without KeyError");
    assert!(tracker.dogma_items.is_empty());
    shadow.assert_converged_with_world(&ctx.db, Some(&ctx.sde));
}
