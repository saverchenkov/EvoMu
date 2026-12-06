#![allow(unused_imports)]
//! Additional unit and mutation-killing tests for `market_orders_escrow`.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::market_contracts::{JITA_STATION_ID, PLEX_TYPE_ID, THE_FORGE_REGION_ID};
use crate::services::market_trading::{
    handle_orders_escrow, save_market_order_meta, MarketOrderMeta,
};
use eve_db::{
    corp_roles, InventoryFlag, InventoryItemRecord, IskCents, MarketOrderRecord,
    UpwellStructureRecord,
};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, ClientError, PyRep, UserErrorArg, UserErrorKey, V24ClientErrorCatalogue};
use eve_sde::SdeRegistry;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

#[cfg(test)]
#[path = "market_corp_orders_and_plex_buy_unit_tests.rs"]
mod market_corp_orders_and_plex_buy_unit_tests;

pub(super) static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

pub(super) fn test_ctx() -> ServerContext {
    if let Some(sde) = SHARED_SDE.get() {
        ServerContext::with_sde_and_repository(
            Arc::clone(sde),
            Arc::new(eve_db::WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED)
    } else {
        let ctx = ServerContext::new();
        let _ = SHARED_SDE.set(Arc::clone(&ctx.sde));
        ctx
    }
}

pub(super) fn jita_session(char_id: i64, corp_id: i64) -> SessionState {
    let mut s = SessionState::new(9401);
    s.user_id = Some(1);
    s.character_id = Some(char_id);
    s.corporation_id = Some(corp_id);
    s.station_id = Some(JITA_STATION_ID);
    s.solar_system_id = Some(30_000_142);
    s.region_id = Some(THE_FORGE_REGION_ID);
    s
}

pub(super) fn call_escrow(
    ctx: &ServerContext,
    sess: &mut SessionState,
    method: &str,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let kw = HashMap::new();
    handle_orders_escrow(ctx, sess, "marketProxy", method, args, &kw).unwrap()
}

pub(super) fn insert_item(
    snap: &mut eve_db::WorldStateSnapshot,
    type_id: u32,
    owner_id: i64,
    location_id: i64,
    flag: InventoryFlag,
    quantity: i32,
    singleton: bool,
) -> i64 {
    snap.next_entity_id += 1;
    let id = snap.next_entity_id;
    snap.items.insert(
        id,
        InventoryItemRecord {
            item_id: id,
            type_id,
            owner_id,
            location_id,
            flag,
            quantity,
            singleton,
            version: 1,
            ..Default::default()
        },
    );
    id
}

#[test]
fn place_multi_sell_order_validation_broker_fee_and_inventory_error_branches() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let corp_id = ctx.db.with_snapshot(|s| s.characters[&char_id].corporation_id);
    let mut sess = jita_session(char_id, corp_id);

    // NoRegion check
    sess.region_id = None;
    let err = call_escrow(&ctx, &mut sess, "PlaceMultiSellOrder", &[PyRep::List(vec![])]).unwrap_err();
    assert_eq!(err.code, "InvalidState");
    sess.region_id = Some(THE_FORGE_REGION_ID);

    let stack_id = ctx.db.with_mut_snapshot(|s| {
        s.market_orders.clear();
        if let Some(ch) = s.characters.get_mut(&char_id) {
            ch.balance = IskCents::from_isk(50_000_000);
        }
        insert_item(s, 34, char_id, JITA_STATION_ID, InventoryFlag::Hangar, 1000, false)
    });

    // Dict entry format
    let dict_entry = PyRep::Dict(vec![
        (PyRep::String("itemID".into()), PyRep::Integer(stack_id)),
        (PyRep::String("typeID".into()), PyRep::Integer(34)),
        (PyRep::String("price".into()), PyRep::Real(10.0)),
        (PyRep::String("quantity".into()), PyRep::Integer(100)),
        (PyRep::String("stationID".into()), PyRep::Integer(JITA_STATION_ID)),
    ]);

    // Invalid duration (5 days is not in [0,1,3,7,14,30,90]) -> InvalidArgument
    let err = call_escrow(
        &ctx,
        &mut sess,
        "PlaceMultiSellOrder",
        &[PyRep::List(vec![dict_entry.clone()]), PyRep::Bool(false), PyRep::Integer(5)],
    )
    .unwrap_err();
    assert_eq!(err.code, "InvalidArgument");

    // Negative expectedBrokersFee -> InvalidArgument
    let err = call_escrow(
        &ctx,
        &mut sess,
        "PlaceMultiSellOrder",
        &[
            PyRep::List(vec![dict_entry.clone()]),
            PyRep::Bool(false),
            PyRep::Integer(14),
            PyRep::Real(-0.01),
        ],
    )
    .unwrap_err();
    assert_eq!(err.code, "InvalidArgument");

    // Rate expectedBrokersFee <= 1.0 (0.0001 < actual ~0.03) -> InvalidState
    let err = call_escrow(
        &ctx,
        &mut sess,
        "PlaceMultiSellOrder",
        &[
            PyRep::List(vec![dict_entry.clone()]),
            PyRep::Bool(false),
            PyRep::Integer(14),
            PyRep::Real(0.0001),
        ],
    )
    .unwrap_err();
    assert_eq!(err.code, "InvalidState");

    // Absolute expectedBrokersFee > 1.0 (2.0 ISK < min 100 ISK broker fee) -> InvalidState
    let err = call_escrow(
        &ctx,
        &mut sess,
        "PlaceMultiSellOrder",
        &[
            PyRep::List(vec![dict_entry.clone()]),
            PyRep::Bool(false),
            PyRep::Integer(14),
            PyRep::Real(2.0),
        ],
    )
    .unwrap_err();
    assert_eq!(err.code, "InvalidState");

    // expectedBrokersFee == 0.0 is ignored and succeeds
    let ok = call_escrow(
        &ctx,
        &mut sess,
        "PlaceMultiSellOrder",
        &[PyRep::List(vec![dict_entry]), PyRep::Bool(false), PyRep::Integer(14), PyRep::Real(0.0)],
    )
    .unwrap();
    assert_eq!(ok.dict_get("placedCount").and_then(PyRep::as_i64), Some(1));

    // StationMismatch, InvalidPriceTickSize (>4 sig digits), and ItemNotMarketEligible (type 3468)
    let bad_station = PyRep::keyval([
        ("itemID", PyRep::Integer(stack_id)),
        ("typeID", PyRep::Integer(34)),
        ("price", PyRep::Real(10.0)),
        ("quantity", PyRep::Integer(10)),
        ("stationID", PyRep::Integer(JITA_STATION_ID + 1)),
    ]);
    assert_eq!(
        call_escrow(&ctx, &mut sess, "PlaceMultiSellOrder", &[PyRep::List(vec![bad_station])])
            .unwrap_err()
            .code,
        "InvalidState"
    );

    let bad_tick = PyRep::keyval([
        ("itemID", PyRep::Integer(stack_id)),
        ("typeID", PyRep::Integer(34)),
        ("price", PyRep::Real(123.456)),
        ("quantity", PyRep::Integer(10)),
    ]);
    assert_eq!(
        call_escrow(&ctx, &mut sess, "PlaceMultiSellOrder", &[PyRep::List(vec![bad_tick])])
            .unwrap_err()
            .code,
        "InvalidArgument"
    );

    let wrap_entry = PyRep::keyval([
        ("itemID", PyRep::Integer(0)),
        ("typeID", PyRep::Integer(3468)),
        ("price", PyRep::Real(10.0)),
        ("quantity", PyRep::Integer(1)),
    ]);
    assert_eq!(
        call_escrow(&ctx, &mut sess, "PlaceMultiSellOrder", &[PyRep::List(vec![wrap_entry])])
            .unwrap_err()
            .code,
        "MktInvalidMarketType"
    );
}

#[test]
fn place_multi_sell_order_damaged_ship_and_container_auto_discovery_errors() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let corp_id = ctx.db.with_snapshot(|s| s.characters[&char_id].corporation_id);
    let mut sess = jita_session(char_id, corp_id);

    let (ship_id, box_id, wrapped_id, in_box_id) = ctx.db.with_mut_snapshot(|s| {
        s.items.retain(|_, it| it.location_id != JITA_STATION_ID);
        let ship_id = insert_item(s, 587, char_id, JITA_STATION_ID, InventoryFlag::Hangar, 1, true);
        s.items
            .get_mut(&ship_id)
            .unwrap()
            .dynamic_attributes
            .insert(eve_sde::attr_ids::DAMAGE, 5.0);

        let wrapped_id = insert_item(s, 35, char_id, JITA_STATION_ID, InventoryFlag::Hangar, 50, false);
        s.item_custom_names
            .insert(wrapped_id, "courier_cargo:777".into());

        let box_id = insert_item(s, 3293, char_id, JITA_STATION_ID, InventoryFlag::Hangar, 1, false);
        let in_box_id = insert_item(s, 37, char_id, box_id, InventoryFlag::Cargo, 10, false);
        (ship_id, box_id, wrapped_id, in_box_id)
    });

    // 1. Damaged ship hull -> CantRepackageDamagedItem; then clear hull damage and set rack heat -> CantRepackageDamagedItem
    let ship_entry = PyRep::keyval([
        ("itemID", PyRep::Integer(ship_id)),
        ("typeID", PyRep::Integer(587)),
        ("price", PyRep::Real(100_000.0)),
        ("quantity", PyRep::Integer(1)),
    ]);
    assert_eq!(
        call_escrow(&ctx, &mut sess, "PlaceMultiSellOrder", &[PyRep::List(vec![ship_entry.clone()])])
            .unwrap_err()
            .code,
        "CantRepackageDamagedItem"
    );
    ctx.db.with_mut_snapshot(|s| {
        s.items.get_mut(&ship_id).unwrap().dynamic_attributes.clear();
    });
    let mut fit = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).unwrap();
    fit.rack_heat = [10.0, 0.0, 0.0];
    ctx.store_ship_fitting(ship_id, fit);
    assert_eq!(
        call_escrow(&ctx, &mut sess, "PlaceMultiSellOrder", &[PyRep::List(vec![ship_entry])])
            .unwrap_err()
            .code,
        "CantRepackageDamagedItem"
    );

    // 2. Courier cargo item (35), container with contents (3293), and item inside container (37)
    for (item_id, tid, qty, expected) in [
        (wrapped_id, 35, 10, "ItemLocked"),
        (0, 35, 10, "ItemLocked"),
        (box_id, 3293, 1, "InvalidState"),
        (0, 3293, 1, "InvalidState"),
        (in_box_id, 37, 5, "InvalidState"),
        (0, 37, 5, "InvalidState"),
    ] {
        let entry = PyRep::keyval([
            ("itemID", PyRep::Integer(item_id)),
            ("typeID", PyRep::Integer(tid)),
            ("price", PyRep::Real(10.0)),
            ("quantity", PyRep::Integer(qty)),
        ]);
        assert_eq!(
            call_escrow(&ctx, &mut sess, "PlaceMultiSellOrder", &[PyRep::List(vec![entry])])
                .unwrap_err()
                .code,
            expected
        );
    }
}

#[test]
fn issue_789_buy_multiple_items_multi_fill_emits_final_deduped_account_change() {
    let ctx = test_ctx();
    let buyer_id = 90_000_001_i64;
    let seller_id = 90_000_002_i64;
    let corp_id = ctx.db.with_snapshot(|s| s.characters[&buyer_id].corporation_id);
    let mut sess = jita_session(buyer_id, corp_id);

    ctx.db.with_mut_snapshot(|s| {
        s.market_orders.clear();
        s.characters.get_mut(&buyer_id).unwrap().balance = IskCents::from_isk(1_000_000);
        if let Some(ch2) = s.characters.get_mut(&seller_id) {
            ch2.balance = IskCents::from_isk(50_000);
        } else {
            let mut ch2 = s.characters[&buyer_id].clone();
            ch2.character_id = seller_id;
            ch2.user_id = 2;
            ch2.name = "ThirdParty Seller".to_string();
            ch2.balance = IskCents::from_isk(50_000);
            s.characters.insert(seller_id, ch2);
        }
        s.next_entity_id += 1;
        let oid_self = s.next_entity_id;
        s.market_orders.insert(
            oid_self,
            MarketOrderRecord {
                order_id: oid_self,
                owner_id: buyer_id,
                station_id: JITA_STATION_ID,
                region_id: THE_FORGE_REGION_ID,
                type_id: 34,
                is_bid: false,
                price: IskCents::from_isk(100),
                vol_entered: 10,
                vol_remaining: 10,
                min_volume: 1,
                is_npc: false,
                escrow: IskCents(0),
            },
        );
        s.next_entity_id += 1;
        let oid_third_a = s.next_entity_id;
        s.market_orders.insert(
            oid_third_a,
            MarketOrderRecord {
                order_id: oid_third_a,
                owner_id: seller_id,
                station_id: JITA_STATION_ID,
                region_id: THE_FORGE_REGION_ID,
                type_id: 35,
                is_bid: false,
                price: IskCents::from_isk(200),
                vol_entered: 10,
                vol_remaining: 10,
                min_volume: 1,
                is_npc: false,
                escrow: IskCents(0),
            },
        );
        s.next_entity_id += 1;
        let oid_third_b = s.next_entity_id;
        s.market_orders.insert(
            oid_third_b,
            MarketOrderRecord {
                order_id: oid_third_b,
                owner_id: seller_id,
                station_id: JITA_STATION_ID,
                region_id: THE_FORGE_REGION_ID,
                type_id: 36,
                is_bid: false,
                price: IskCents::from_isk(300),
                vol_entered: 5,
                vol_remaining: 5,
                min_volume: 1,
                is_npc: false,
                escrow: IskCents(0),
            },
        );
    });
    ctx.db
        .acquire_online_lock(1, 9401, Some(buyer_id), true, ctx.now_unix())
        .unwrap();
    ctx.db
        .acquire_online_lock(2, 9402, Some(seller_id), true, ctx.now_unix())
        .unwrap();
    let _ = ctx.drain_notifications_for_char(buyer_id);
    let _ = ctx.drain_notifications_for_char(seller_id);

    // Self-fill on type 34, followed by two fills from seller_id on types 35 and 36.
    let reqs = PyRep::List(vec![
        PyRep::Tuple(vec![PyRep::Integer(34), PyRep::Integer(10), PyRep::Real(100.0)]),
        PyRep::Tuple(vec![PyRep::Integer(35), PyRep::Integer(10), PyRep::Real(200.0)]),
        PyRep::Tuple(vec![PyRep::Integer(36), PyRep::Integer(5), PyRep::Real(300.0)]),
    ]);
    call_escrow(&ctx, &mut sess, "BuyMultipleItems", &[reqs]).unwrap();

    let buyer_final = ctx.db.get_character(buyer_id).unwrap().balance.to_wire_f64();
    let seller_final = ctx.db.get_character(seller_id).unwrap().balance.to_wire_f64();

    let buyer_bals: Vec<f64> = ctx
        .drain_notifications_for_char(buyer_id)
        .into_iter()
        .filter(|n| n.event == "OnAccountChange")
        .filter_map(|n| n.args.get(2).and_then(PyRep::as_f64))
        .collect();
    assert_eq!(
        buyer_bals.len(),
        1,
        "Mixed self-fill + third-party BuyMultipleItems must emit only the true final buyer balance: {buyer_bals:?}"
    );
    assert!(
        (buyer_bals[0] - buyer_final).abs() < 1e-2,
        "Buyer OnAccountChange ({:?}) must match final balance ({buyer_final})",
        buyer_bals[0]
    );

    let seller_bals: Vec<f64> = ctx
        .drain_notifications_for_char(seller_id)
        .into_iter()
        .filter(|n| n.event == "OnAccountChange")
        .filter_map(|n| n.args.get(2).and_then(PyRep::as_f64))
        .collect();
    assert_eq!(
        seller_bals.len(),
        1,
        "Third-party seller appearing across multiple BuyMultipleItems lines must get one deduplicated final OnAccountChange: {seller_bals:?}"
    );
    assert!(
        (seller_bals[0] - seller_final).abs() < 1e-2,
        "Seller OnAccountChange ({:?}) must match final balance ({seller_final})",
        seller_bals[0]
    );
}

#[test]
fn issue_1630_resolve_multi_sell_entry_source_and_place_multi_sell_prefer_hangar_plex_before_vault() {
    use eve_proto::quasar::{decode_zigzag64, WireMessage};

    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let corp_id = ctx.db.with_snapshot(|s| s.characters[&char_id].corporation_id);
    let mut sess = jita_session(char_id, corp_id);
    let now = ctx.now_unix();

    let (uid, hangar_plex_id) = ctx.db.with_mut_snapshot(|s| {
        s.market_orders.clear();
        s.items.retain(|_, i| i.type_id != PLEX_TYPE_ID);
        s.quasar_commerce.plex_tx_logs.clear();
        let cur = s.plex_vault_balance(char_id);
        let _ = s.adjust_plex_vault(char_id, 500 - cur);
        if let Some(ch) = s.characters.get_mut(&char_id) {
            ch.balance = IskCents::from_isk(500_000_000);
        }
        let hid = insert_item(s, PLEX_TYPE_ID, char_id, JITA_STATION_ID, InventoryFlag::Hangar, 100, false);
        (s.characters[&char_id].user_id, hid)
    });
    ctx.db
        .acquire_online_lock(uid, sess.session_id, Some(char_id), true, now)
        .expect("online lock");
    let mut notice_rx = ctx.quasar_gateway.subscribe_session(&sess, vec![], now);

    // 1. Direct `resolve_multi_sell_entry_source` unit check:
    //    First 60 PLEX resolves to hangar item `hangar_plex_id` without touching `sim_vault_plex`;
    //    second 60 PLEX (only 40 left in simulated hangar stack) falls back to `sim_vault_plex`.
    ctx.db.with_snapshot(|s| {
        let ext = crate::services::station_structure::structure_upwell_ops::load_ext_state(s);
        let mut sim_vault = 500_i64;
        let mut sim_qty = HashMap::new();

        let first = crate::services::market_trading::market_orders_escrow::resolve_multi_sell_entry_source(
            &ctx,
            s,
            &ext,
            char_id,
            corp_id,
            false,
            sess.ship_id,
            now,
            JITA_STATION_ID,
            PLEX_TYPE_ID,
            0,
            60,
            &mut sim_vault,
            &mut sim_qty,
            None,
        )
        .expect("resolve first 60 PLEX from hangar")
        .expect("must select hangar PLEX item");
        assert_eq!(first.item_id, hangar_plex_id);
        assert_eq!(sim_vault, 500, "sim_vault_plex must remain untouched");
        assert_eq!(sim_qty.get(&hangar_plex_id).copied(), Some(40));

        let second = crate::services::market_trading::market_orders_escrow::resolve_multi_sell_entry_source(
            &ctx,
            s,
            &ext,
            char_id,
            corp_id,
            false,
            sess.ship_id,
            now,
            JITA_STATION_ID,
            PLEX_TYPE_ID,
            0,
            60,
            &mut sim_vault,
            &mut sim_qty,
            None,
        )
        .expect("resolve second 60 PLEX from Vault fallback");
        assert!(second.is_none(), "Vault fallback returns None");
        assert_eq!(sim_vault, 440);
    });

    // 2. End-to-end `PlaceMultiSellOrder` with itemID=0 consumes hangar stack (60, then 40) before Vault,
    //    emitting OnItemChange and keeping Vault at 500.
    let _ = ctx.drain_notifications_for_char(char_id);
    let entry_60 = PyRep::keyval([
        ("stationID", PyRep::Integer(JITA_STATION_ID)),
        ("typeID", PyRep::Integer(PLEX_TYPE_ID as i64)),
        ("itemID", PyRep::Integer(0)),
        ("price", PyRep::Real(5_000_000.0)),
        ("quantity", PyRep::Integer(60)),
    ]);
    call_escrow(
        &ctx,
        &mut sess,
        "PlaceMultiSellOrder",
        &[PyRep::List(vec![entry_60]), PyRep::Bool(false), PyRep::Integer(90)],
    )
    .expect("PlaceMultiSellOrder partial hangar PLEX");
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.items[&hangar_plex_id].quantity, 40);
        assert_eq!(s.plex_vault_balance(char_id), 500);
        assert!(s.quasar_commerce.plex_tx_logs.is_empty());
    });
    assert!(notice_rx.try_recv().is_err());
    assert!(ctx
        .drain_notifications_for_char(char_id)
        .iter()
        .any(|n| n.event == "OnItemChange"));

    let entry_40 = PyRep::keyval([
        ("stationID", PyRep::Integer(JITA_STATION_ID)),
        ("typeID", PyRep::Integer(PLEX_TYPE_ID as i64)),
        ("itemID", PyRep::Integer(0)),
        ("price", PyRep::Real(5_100_000.0)),
        ("quantity", PyRep::Integer(40)),
    ]);
    call_escrow(
        &ctx,
        &mut sess,
        "PlaceMultiSellOrder",
        &[PyRep::List(vec![entry_40]), PyRep::Bool(false), PyRep::Integer(90)],
    )
    .expect("PlaceMultiSellOrder remaining hangar PLEX");
    ctx.db.with_snapshot(|s| {
        assert!(!s.items.contains_key(&hangar_plex_id));
        assert_eq!(s.plex_vault_balance(char_id), 500);
        assert!(s.quasar_commerce.plex_tx_logs.is_empty());
    });
    assert!(notice_rx.try_recv().is_err());
    assert!(ctx
        .drain_notifications_for_char(char_id)
        .iter()
        .any(|n| n.event == "OnItemChange"));

    // 3. Now with 0 hangar PLEX, PlaceMultiSellOrder(itemID=0, qty=50) falls back to Vault (500 -> 450),
    //    records plex_tx_logs, and publishes BalanceChangedNotice.
    let entry_vault = PyRep::keyval([
        ("stationID", PyRep::Integer(JITA_STATION_ID)),
        ("typeID", PyRep::Integer(PLEX_TYPE_ID as i64)),
        ("itemID", PyRep::Integer(0)),
        ("price", PyRep::Real(5_200_000.0)),
        ("quantity", PyRep::Integer(50)),
    ]);
    call_escrow(
        &ctx,
        &mut sess,
        "PlaceMultiSellOrder",
        &[PyRep::List(vec![entry_vault]), PyRep::Bool(false), PyRep::Integer(90)],
    )
    .expect("PlaceMultiSellOrder Vault fallback");
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.plex_vault_balance(char_id), 450);
        assert_eq!(s.quasar_commerce.plex_tx_logs.len(), 1);
        assert_eq!(s.quasar_commerce.plex_tx_logs[0].amount, -50);
        assert_eq!(s.quasar_commerce.plex_tx_logs[0].balance_after, 450);
    });
    let notice = notice_rx
        .try_recv()
        .expect("BalanceChangedNotice emitted on PlaceMultiSellOrder Vault fallback");
    let payload = notice.payload.as_ref().expect("notice payload");
    assert!(payload.type_url.ends_with("BalanceChangedNotice"));
    let notice_wm = WireMessage::decode(&payload.value).unwrap();
    let attr_wm = WireMessage::decode(
        notice_wm
            .fields
            .iter()
            .find(|f| f.field_number == 2)
            .and_then(|f| f.value.as_bytes())
            .unwrap(),
    )
    .unwrap();
    let amt_wm = WireMessage::decode(
        attr_wm
            .fields
            .iter()
            .find(|f| f.field_number == 2)
            .and_then(|f| f.value.as_bytes())
            .unwrap(),
    )
    .unwrap();
    let bal_wm = WireMessage::decode(
        attr_wm
            .fields
            .iter()
            .find(|f| f.field_number == 3)
            .and_then(|f| f.value.as_bytes())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(decode_zigzag64(amt_wm.fields[0].value.as_varint().unwrap()), -5_000);
    assert_eq!(decode_zigzag64(bal_wm.fields[0].value.as_varint().unwrap()), 45_000);

    // 4. Negative check: selling more PLEX than Vault holds rejects cleanly with zero mutations.
    let over_entry = PyRep::keyval([
        ("stationID", PyRep::Integer(JITA_STATION_ID)),
        ("typeID", PyRep::Integer(PLEX_TYPE_ID as i64)),
        ("itemID", PyRep::Integer(0)),
        ("price", PyRep::Real(5_200_000.0)),
        ("quantity", PyRep::Integer(500)),
    ]);
    let over_err = call_escrow(
        &ctx,
        &mut sess,
        "PlaceMultiSellOrder",
        &[PyRep::List(vec![over_entry]), PyRep::Bool(false), PyRep::Integer(90)],
    )
    .unwrap_err();
    assert_eq!(over_err.code, "InvalidState");
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.plex_vault_balance(char_id), 450);
        assert_eq!(s.quasar_commerce.plex_tx_logs.len(), 1);
    });
    assert!(notice_rx.try_recv().is_err());
}

#[test]
fn retired_market_multisell_custom_info_fallbacks_emit_typed_user_errors() {
    let ctx = test_ctx();
    let catalogue = V24ClientErrorCatalogue::load_embedded().expect("embedded V24 catalogue");
    let char_id = 90_000_001_i64;
    let corp_id = ctx.db.with_snapshot(|s| s.characters[&char_id].corporation_id);
    let mut sess = jita_session(char_id, corp_id);

    let (assembled_ship_id, courier_item_id) = ctx.db.with_mut_snapshot(|s| {
        s.items.retain(|_, it| it.location_id != JITA_STATION_ID);
        let assembled_ship_id =
            insert_item(s, 587, char_id, JITA_STATION_ID, InventoryFlag::Hangar, 1, true);
        let courier_item_id =
            insert_item(s, 35, char_id, JITA_STATION_ID, InventoryFlag::Hangar, 10, false);
        s.item_custom_names
            .insert(courier_item_id, "courier_cargo:888".into());
        (assembled_ship_id, courier_item_id)
    });

    for (entry, expected_key, expected_client) in [
        (
            PyRep::keyval([
                ("itemID", PyRep::Integer(assembled_ship_id)),
                ("typeID", PyRep::Integer(587)),
                ("price", PyRep::Real(100_000.0)),
                ("quantity", PyRep::Integer(1)),
            ]),
            UserErrorKey::RepackageBeforeSelling,
            ClientError::user_with_args(
                UserErrorKey::RepackageBeforeSelling,
                [("item", UserErrorArg::Int(587))],
            ),
        ),
        (
            PyRep::keyval([
                ("itemID", PyRep::Integer(0)),
                ("typeID", PyRep::Integer(587)),
                ("price", PyRep::Real(100_000.0)),
                ("quantity", PyRep::Integer(1)),
            ]),
            UserErrorKey::RepackageBeforeSelling,
            ClientError::user_with_args(
                UserErrorKey::RepackageBeforeSelling,
                [("item", UserErrorArg::Int(587))],
            ),
        ),
        (
            PyRep::keyval([
                ("itemID", PyRep::Integer(courier_item_id)),
                ("typeID", PyRep::Integer(35)),
                ("price", PyRep::Real(10.0)),
                ("quantity", PyRep::Integer(5)),
            ]),
            UserErrorKey::ItemLocked,
            ClientError::user_with_args(
                UserErrorKey::ItemLocked,
                [("item", UserErrorArg::Str(format!("Courier package {courier_item_id}")))],
            ),
        ),
        (
            PyRep::keyval([
                ("itemID", PyRep::Integer(0)),
                ("typeID", PyRep::Integer(35)),
                ("price", PyRep::Real(10.0)),
                ("quantity", PyRep::Integer(5)),
            ]),
            UserErrorKey::ItemLocked,
            ClientError::user_with_args(
                UserErrorKey::ItemLocked,
                [("item", UserErrorArg::Str(format!("Courier package {courier_item_id}")))],
            ),
        ),
    ] {
        let err = call_escrow(&ctx, &mut sess, "PlaceMultiSellOrder", &[PyRep::List(vec![entry])])
            .unwrap_err();
        assert_eq!(err.code, expected_key.as_str());
        assert_eq!(err.client_error.as_deref(), Some(&expected_client));
        catalogue
            .validate_client_error(&expected_client)
            .expect("retired fallback error must satisfy V24 catalogue");
        let mapped = err.to_client_error_mapped("marketProxy", "PlaceMultiSellOrder");
        assert!(!mapped.used_unmapped_custom_info_fallback);
        assert_eq!(mapped.client_error, expected_client);
    }
}
