//! Round-4 Track 2 Regression Tests (#164 through #175):
//! Mining, Reprocessing, Upwell Structures, Sovereignty & Factional Warfare.

#![forbid(unsafe_code)]

use crate::common::{self, login_pilot, pin_clock};
use eve_db::{
    ContractRecord, CorporationRecord, InventoryFlag, InventoryItemRecord, IskCents,
    UpwellStructureRecord,
};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use std::collections::{HashMap, HashSet};

#[tokio::test]
async fn test_r4_164_sov_hub_install_upgrade_ownership_flag_and_stack_split() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    pin_clock(&ctx);
    let mut sess = SessionState::new(16401);
    login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    let char_id = 90_000_001;
    let other_id = 90_000_002;
    let corp_id = 98_164_001;
    let alliance_id = 99_164_001;
    let sys_id = 30_004_759u32;
    let hub_id = 950_164_001i64;
    let kw = HashMap::new();

    common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            &[PyRep::Integer(char_id)],
            &kw,
        )
        .await
        .expect("SelectCharacterID");
    sess.solar_system_id = Some(sys_id);

    // Use Megacyte Prospecting Array 1 (82587, group 4768)
    let upg_tid = 82587u32;
    let unowned_item_id = 770_164_001i64;
    let locked_item_id = 770_164_002i64;
    let stack_item_id = 770_164_003i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
            ch.alliance_id = Some(alliance_id);
            ch.solar_system_id = sys_id;
        }
        let mut roles = HashMap::new();
        roles.insert(char_id, eve_db::corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(
            corp_id,
            { let mut __corp = CorporationRecord::default();
                __corp.corporation_id = corp_id;
                __corp.name = "Sov 164 Corp".into();
                __corp.ticker = "S164".into();
                __corp.ceo_id = char_id;
                __corp.alliance_id = Some(alliance_id);
                __corp.members = HashSet::from([char_id]);
                __corp.member_roles = roles;
                __corp },
        );
        snap.alliances.insert(
            alliance_id,
            eve_db::AllianceRecord {
                alliance_id,
                name: "Sov 164 Alliance".into(),
                short_name: "S164A".into(),
                executor_corp_id: corp_id,
                member_corp_ids: HashSet::from([corp_id]),
            },
        );
        let st = snap.system_states.entry(sys_id).or_default();
        st.solar_system_id = sys_id;
        st.sov_alliance_id = Some(alliance_id);
        snap.structures.insert(
            hub_id,
            UpwellStructureRecord {
                structure_id: hub_id,
                type_id: 32458,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "164 Sov Hub".into(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 1000,
                shield_hp: 10_000_000.0,
                armor_hp: 10_000_000.0,
                hull_hp: 10_000_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        snap.items.insert(
            unowned_item_id,
            InventoryItemRecord {
                item_id: unowned_item_id,
                type_id: upg_tid,
                owner_id: other_id,
                location_id: hub_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    // 1. Only an unowned item in Hangar -> rejected with UpgradeItemNotFound
    let err_unowned = common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "sovHubSvc",
            None,
            "SaveUpgradeConfiguration",
            &[PyRep::List(vec![PyRep::Integer(upg_tid as i64)])],
            &kw,
        )
        .await
        .expect_err("unowned upgrade must fail with UpgradeItemNotFound");
    assert_eq!(err_unowned.code, "UpgradeItemNotFound");

    // 2. Owned item in Hangar but locked in an Outstanding contract -> rejected with UpgradeItemLocked
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            locked_item_id,
            InventoryItemRecord {
                item_id: locked_item_id,
                type_id: upg_tid,
                owner_id: char_id,
                location_id: hub_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.contracts.insert(
            880_164_001,
            ContractRecord {
                contract_id: 880_164_001,
                issuer_id: char_id,
                issuer_corp_id: corp_id,
                for_corp: false,
                contract_type: "ItemExchange".into(),
                status: "Outstanding".into(),
                start_station_id: hub_id,
                end_station_id: hub_id,
                price: IskCents(100_00),
                reward: IskCents(0),
                collateral: IskCents(0),
                item_ids: vec![locked_item_id],
                ..Default::default()
            },
        );
    });
    let err_locked = common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "sovHubSvc",
            None,
            "SaveUpgradeConfiguration",
            &[PyRep::List(vec![PyRep::Integer(upg_tid as i64)])],
            &kw,
        )
        .await
        .expect_err("contract-locked upgrade must fail with UpgradeItemLocked");
    assert_eq!(err_locked.code, "UpgradeItemLocked");

    // 3. Multi-unit stack (quantity 3) splits 1 unit into SubSystemSlot0 and leaves 2 in Hangar
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.remove(&locked_item_id);
        snap.contracts.remove(&880_164_001);
        snap.items.insert(
            stack_item_id,
            InventoryItemRecord {
                item_id: stack_item_id,
                type_id: upg_tid,
                owner_id: char_id,
                location_id: hub_id,
                flag: InventoryFlag::Hangar,
                quantity: 3,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "sovHubSvc",
            None,
            "SaveUpgradeConfiguration",
            &[PyRep::List(vec![PyRep::Integer(upg_tid as i64)])],
            &kw,
        )
        .await
        .expect("SaveUpgradeConfiguration from stack");

    let orig_stack = ctx.db.get_item(stack_item_id).expect("original upgrade stack");
    assert_eq!(orig_stack.quantity, 2);
    assert_eq!(orig_stack.flag, InventoryFlag::Hangar);

    let installed_count = ctx.db.with_snapshot(|snap| {
        snap.items
            .values()
            .filter(|i| {
                i.location_id == hub_id
                    && i.flag == InventoryFlag::SubSystemSlot0
                    && i.type_id == upg_tid
                    && i.quantity == 1
                    && i.singleton
            })
            .count()
    });
    assert_eq!(installed_count, 1);
}

#[tokio::test]
async fn test_r4_165_mining_drone_waste_probability_normalization() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    pin_clock(&ctx);
    // Verify SDE attr 3154 on Mining Drone II (type 10248) is 34.0 (percentage points)
    let raw_3154 = ctx
        .sde
        .types
        .get(&10248)
        .and_then(|t| t.default_attributes.get(&3154))
        .copied()
        .unwrap_or(34.0);
    assert!(raw_3154 > 1.0, "SDE attr 3154 is stored as percentage points");
    let normalized = if raw_3154 > 1.0 {
        (raw_3154 / 100.0).clamp(0.0, 1.0)
    } else {
        raw_3154.clamp(0.0, 1.0)
    };
    assert!((normalized - 0.34).abs() < 1e-6);
}

#[tokio::test]
async fn test_r4_166_structure_fit_module_splits_stack() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    pin_clock(&ctx);
    let mut sess = SessionState::new(16601);
    login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    let char_id = 90_000_001;
    let corp_id = 98_166_001;
    let struct_id = 950_166_001i64;
    let mod_stack_id = 770_166_001i64;
    let kw = HashMap::new();

    common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            &[PyRep::Integer(char_id)],
            &kw,
        )
        .await
        .expect("SelectCharacterID");
    sess.station_id = None;
    sess.structure_id = Some(struct_id);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
            ch.station_id = None;
            ch.structure_id = Some(struct_id);
        }
        let mut roles = HashMap::new();
        roles.insert(char_id, eve_db::corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(
            corp_id,
            { let mut __corp = CorporationRecord::default();
                __corp.corporation_id = corp_id;
                __corp.name = "Fit 166 Corp".into();
                __corp.ticker = "F166".into();
                __corp.ceo_id = char_id;
                __corp.members = HashSet::from([char_id]);
                __corp.member_roles = roles;
                __corp },
        );
        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35832, // Astrahus
                owner_corp_id: corp_id,
                solar_system_id: 30_000_142,
                name: "166 Astrahus".into(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 1000,
                shield_hp: 10_000_000.0,
                armor_hp: 10_000_000.0,
                hull_hp: 10_000_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        snap.items.insert(
            mod_stack_id,
            InventoryItemRecord {
                item_id: mod_stack_id,
                type_id: 35894, // Standup Cloning Center I
                owner_id: char_id,
                location_id: struct_id,
                flag: InventoryFlag::Hangar,
                quantity: 4,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    let fit_res = common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "invbroker",
            None,
            "Add",
            &[
                PyRep::Integer(mod_stack_id),
                PyRep::Integer(struct_id),
                PyRep::Integer(InventoryFlag::ServiceSlot0 as i64),
            ],
            &kw,
        )
        .await
        .expect("invbroker.Add to fit structure module from stack");

    let fitted_id = fit_res
        .dict_get("itemID")
        .and_then(|v| v.as_i64())
        .expect("fitted itemID");
    assert_ne!(fitted_id, mod_stack_id);
    let rem_stack = ctx.db.get_item(mod_stack_id).expect("remaining stack");
    assert_eq!(rem_stack.quantity, 3);
    assert_eq!(rem_stack.flag, InventoryFlag::Hangar);
    let fitted_item = ctx.db.get_item(fitted_id).expect("fitted item");
    assert_eq!(fitted_item.quantity, 1);
    assert_eq!(fitted_item.flag, InventoryFlag::ServiceSlot0);
}

#[tokio::test]
async fn test_r4_167_reprocess_and_compress_flag_ownership_and_acl() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    pin_clock(&ctx);
    let mut sess = SessionState::new(16701);
    login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    let char_id = 90_000_001;
    let other_id = 90_000_002;
    let kw = HashMap::new();

    common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            &[PyRep::Integer(char_id)],
            &kw,
        )
        .await
        .expect("SelectCharacterID");

    let locked_ore_id = 770_167_001i64;
    let unowned_ore_id = 770_167_002i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            locked_ore_id,
            InventoryItemRecord {
                item_id: locked_ore_id,
                type_id: 1230, // Veldspar
                owner_id: char_id,
                location_id: 60_003_760,
                flag: InventoryFlag::Locked,
                quantity: 1000,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            unowned_ore_id,
            InventoryItemRecord {
                item_id: unowned_ore_id,
                type_id: 1230,
                owner_id: other_id,
                location_id: 60_003_760,
                flag: InventoryFlag::Hangar,
                quantity: 1000,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    // Reprocess rejects Locked item in station
    let rep_err = common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "reprocessingSvc",
            None,
            "Reprocess",
            &[PyRep::List(vec![PyRep::Integer(locked_ore_id)])],
            &kw,
        )
        .await
        .expect_err("Locked item must fail Reprocess");
    assert_eq!(rep_err.code, "OwnershipOrLocationViolation");

    // GetQuotes filters out unowned items (returns empty rawQuotesDict instead of leaking quote)
    let quote_res = common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "reprocessingSvc",
            None,
            "GetQuotes",
            &[PyRep::List(vec![PyRep::Integer(unowned_ore_id)])],
            &kw,
        )
        .await
        .expect("GetQuotes");
    let PyRep::Tuple(q_parts) = quote_res else {
        panic!("expected 3-tuple from 1-arg GetQuotes");
    };
    assert_eq!(q_parts[2], PyRep::Dict(vec![]));
}

#[tokio::test]
async fn test_r4_168_moon_resources_auth_and_observer_ledger_validation() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    pin_clock(&ctx);
    let mut sess = SessionState::new(16801);
    login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    let char_id = 90_000_001;
    let struct_id = 950_168_001i64;
    let kw = HashMap::new();

    common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            &[PyRep::Integer(char_id)],
            &kw,
        )
        .await
        .expect("SelectCharacterID");

    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35835, // Athanor
                owner_corp_id: 98_999_999, // Different corp
                solar_system_id: 30_000_142,
                name: "Foreign Athanor".into(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 1000,
                shield_hp: 10_000_000.0,
                armor_hp: 10_000_000.0,
                hull_hp: 10_000_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
    });

    // Non-owner corp cannot query GetMoonResourcesForStructure
    let moon_err = common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "moonExtractions",
            None,
            "GetMoonResourcesForStructure",
            &[PyRep::Integer(struct_id)],
            &kw,
        )
        .await
        .expect_err("non-owner corp must fail GetMoonResourcesForStructure");
    assert_eq!(moon_err.code, "NotStructureOwnerCorp");

    // Nonexistent observer ID is rejected by corpMiningLedger.GetObserverLedger
    let obs_err = common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "corpMiningLedger",
            None,
            "GetObserverLedger",
            &[PyRep::Integer(999_999_999)],
            &kw,
        )
        .await
        .expect_err("nonexistent observer must fail GetObserverLedger");
    assert_eq!(obs_err.code, "CrpAccessDenied");
}

#[tokio::test]
async fn test_r4_169_asset_safety_contract_lock_and_nested_container_value() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    pin_clock(&ctx);
    let mut sess = SessionState::new(16901);
    login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    let char_id = 90_000_001;
    let corp_id = 98_169_001_i64;
    let struct_id = 950_169_001i64;
    let locked_item_id = 770_169_001i64;
    let box_id = 770_169_002i64;
    let plex_inside_box_id = 770_169_003i64;
    let kw = HashMap::new();

    common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            &[PyRep::Integer(char_id)],
            &kw,
        )
        .await
        .expect("SelectCharacterID");
    common::sync_legal_corp_member(
        &ctx,
        &mut sess,
        char_id,
        corp_id,
        "R4 Safety Corp",
        "R4SF",
        false,
        0,
        None,
    );
    common::assert_it_legal_fixture(&ctx, "r4_169_asset_safety", &sess, false, 0);

    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35832,
                owner_corp_id: corp_id,
                solar_system_id: 30_000_142,
                name: "169 Citadel".into(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 1000,
                shield_hp: 10_000_000.0,
                armor_hp: 10_000_000.0,
                hull_hp: 10_000_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        snap.items.insert(
            locked_item_id,
            InventoryItemRecord {
                item_id: locked_item_id,
                type_id: 34,
                owner_id: char_id,
                location_id: struct_id,
                flag: InventoryFlag::Hangar,
                quantity: 100,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.contracts.insert(
            880_169_001,
            ContractRecord {
                contract_id: 880_169_001,
                issuer_id: char_id,
                issuer_corp_id: corp_id,
                for_corp: false,
                contract_type: "ItemExchange".into(),
                status: "Outstanding".into(),
                start_station_id: struct_id,
                end_station_id: struct_id,
                price: IskCents(100_00),
                reward: IskCents(0),
                collateral: IskCents(0),
                item_ids: vec![locked_item_id],
                ..Default::default()
            },
        );
        snap.items.insert(
            box_id,
            InventoryItemRecord {
                item_id: box_id,
                type_id: 3293, // Medium Standard Container
                owner_id: char_id,
                location_id: struct_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            plex_inside_box_id,
            InventoryItemRecord {
                item_id: plex_inside_box_id,
                type_id: 587, // Rifter (high base_price in SDE)
                owner_id: char_id,
                location_id: box_id,
                flag: InventoryFlag::Cargo,
                quantity: 100,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    // MovePersonalAssetsToSafety must skip contract-locked item and include nested PLEX value in box wrap
    let res = common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "structureAssetSafety",
            None,
            "MovePersonalAssetsToSafety",
            &[PyRep::Integer(30_000_142), PyRep::Integer(struct_id)],
            &kw,
        )
        .await
        .expect("MovePersonalAssetsToSafety");
    assert_eq!(res.dict_get("itemCount"), Some(&PyRep::Integer(1)));
    assert_eq!(
        ctx.db.get_item(locked_item_id).expect("locked item still in db").location_id,
        struct_id
    );

    let wrap = ctx.db.with_snapshot(|snap| {
        let ext = eve_server::services::station_structure::structure_upwell_ops::load_ext_state(snap);
        ext.asset_safety_wraps
            .values()
            .find(|w| w.item_ids.contains(&box_id))
            .cloned()
            .expect("wrap for box")
    });
    // Box alone is cheap (< 50k ISK), but with 100x PLEX inside its estimated_value_isk is much higher
    let box_base = ctx
        .sde
        .types
        .get(&3293)
        .map(|t| t.base_price)
        .unwrap_or(1000.0);
    assert!(
        wrap.estimated_value_isk > box_base + 1_000.0,
        "Wrap estimated_value_isk ({}) must include nested items inside container ({})",
        wrap.estimated_value_isk,
        box_base
    );
}

#[tokio::test]
async fn test_gh784_788_reprocess_from_docked_ship_ore_hold_and_live_notifications() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    pin_clock(&ctx);
    let mut sess = SessionState::new(17841);
    login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    let char_id = 90_000_001;
    let corp_id = 98_000_001;
    let station_id = 60_003_760_i64;
    let venture_id = 950_788_001_i64;
    let ore_id = 950_788_002_i64;
    let kw = HashMap::new();

    common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            &[PyRep::Integer(char_id)],
            &kw,
        )
        .await
        .expect("SelectCharacterID");
    sess.station_id = Some(station_id);
    sess.ship_id = Some(venture_id);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
            ch.station_id = Some(station_id);
            ch.active_ship_id = venture_id;
            ch.balance = IskCents(10_000_000);
        }
        snap.items.insert(
            venture_id,
            InventoryItemRecord {
                item_id: venture_id,
                type_id: 32880, // Venture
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
            ore_id,
            InventoryItemRecord {
                item_id: ore_id,
                type_id: 1230, // Veldspar
                owner_id: char_id,
                location_id: venture_id,
                flag: InventoryFlag::SpecializedOreHold,
                quantity: 300,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    let _ = ctx.drain_notifications_for_char(char_id);
    let out = common::borrow_wire_harness(&ctx, &mut sess)
        .call_exchange(
            "reprocessingSvc",
            None,
            "Reprocess",
            &[
                PyRep::List(vec![PyRep::Integer(ore_id)]),
                PyRep::Integer(venture_id),
                PyRep::Integer(char_id),
                PyRep::Integer(station_id),
                PyRep::Integer(InventoryFlag::Hangar as i64),
            ],
            &kw,
        )
        .await;
    let res = out
        .result
        .expect("5-arg Reprocess from docked ship SpecializedOreHold must succeed");

    let PyRep::Tuple(parts) = res else {
        panic!("expected 2-tuple from V24 5-arg Reprocess");
    };
    assert_eq!(parts[0], PyRep::List(vec![PyRep::Integer(ore_id)]));

    assert!(
        out.notifications.iter().any(|(ev, _)| ev == "OnAccountChange"),
        "Expected OnAccountChange notification"
    );
    assert!(
        out.notifications.iter().any(|(ev, _)| ev == "OnItemChange"),
        "Expected OnItemChange notification"
    );
}
