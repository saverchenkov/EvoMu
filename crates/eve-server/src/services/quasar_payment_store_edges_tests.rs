//! Edge-case, error-guard, boundary, and state-transition unit tests for `quasar_payment_store`.

#![forbid(unsafe_code)]

use super::*;
use crate::quasar_gateway::{
    PublicGatewayRouter, STATUS_BAD_REQUEST, STATUS_FORBIDDEN, STATUS_NOT_FOUND,
    STATUS_NOT_IMPLEMENTED, STATUS_UNAUTHORIZED,
};
use eve_db::WorldRepository;
use eve_machonet::service_roles;
use eve_proto::quasar::{
    AuthoritativeContext, DynamicQuasarMessage, DynamicValue, GoogleAny,
    QuasarDescriptorRegistry, WireField, WireMessage, WireValue, TYPE_GOOGLEAPIS_PREFIX,
};
use eve_sde::SdeRegistry;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn setup() -> (PublicGatewayRouter, Arc<WorldRepository>) {
    let db = Arc::new(WorldRepository::with_demo_seed());
    let router = PublicGatewayRouter::new(
        QuasarDescriptorRegistry::open_default_or_empty(),
        Arc::clone(&db),
        shared_sde(),
    );
    (router, db)
}

fn auth(uid: Option<i32>, cid: Option<u32>, admin: bool, now: u64) -> AuthoritativeContext {
    let mut ctx = AuthoritativeContext::for_session_at(
        uid,
        cid,
        Some(1_000_009),
        0,
        "tranquility",
        vec![1],
        now,
    );
    if admin {
        ctx.service_role_mask = service_roles::ROLE_GMH;
    }
    ctx
}

fn msg_with(field: u32, val: DynamicValue) -> DynamicQuasarMessage {
    let mut m = DynamicQuasarMessage::new("Req");
    m.fields.insert(field, val);
    m
}

fn sub_val(val: DynamicValue) -> DynamicValue {
    let mut m = DynamicQuasarMessage::new("Sub");
    m.fields.insert(1, val);
    DynamicValue::Message(Box::new(m))
}

#[test]
fn unauthenticated_and_admin_guards_across_payment_store_endpoints() {
    let (router, _db) = setup();
    let handlers = router.handlers.read().unwrap();
    let any = GoogleAny::default();
    let empty = DynamicQuasarMessage::new("Empty");
    let anon = auth(None, None, false, 1_700_000_000);
    let zero_uid = auth(Some(0), None, true, 1_700_000_000);
    let player = auth(Some(1), Some(90_000_001), false, 1_700_000_000);

    // User-auth required -> 401
    for ep in [
        "eve_public.plex.vault.api.BalanceRequest",
        "eve_public.store.targetaudience.offer.api.ListRequest",
        "eve_public.payment.schedule.api.GetRequest",
        "eve_public.payment.schedule.api.GetActiveByTypeRequest",
        "eve_public.payment.token.api.GetQuickPayRequest",
        "eve_public.payment.token.api.GetRequest",
        "eve_public.payment.token.api.DisableAllRequest",
        "eve_public.payment.purchase.api.TokenRequest",
        "eve_public.plex.vault.transaction.api.GetAllLoggedForUserRequest",
        "eve_public.plex.vault.transaction.api.GetLogRequest",
        "eve_public.plex.vault.transaction.api.GetStatisticsRequest",
    ] {
        assert_eq!(handlers[ep](&anon, &any, &empty).unwrap_err().0, STATUS_UNAUTHORIZED, "{ep} anon");
        assert_eq!(handlers[ep](&zero_uid, &any, &empty).unwrap_err().0, STATUS_UNAUTHORIZED, "{ep} uid=0");
    }

    // Admin required -> 403 for player, 401 for admin with uid=0
    for ep in [
        "eve.plex.vault.assetholding.operation.api.DepositRequest",
        "eve.plex.vault.assetholding.operation.api.WithdrawRequest",
        "eve.fulfillment.api.DeliverItemRequest",
    ] {
        assert_eq!(handlers[ep](&player, &any, &empty).unwrap_err().0, STATUS_FORBIDDEN, "{ep} player");
        assert_eq!(handlers[ep](&zero_uid, &any, &empty).unwrap_err().0, STATUS_UNAUTHORIZED, "{ep} uid=0");
    }

    // Code redeem always returns 501 NOT_IMPLEMENTED
    assert_eq!(
        handlers["eve_public.payment.code.api.RedeemRequest"](&player, &any, &empty)
            .unwrap_err()
            .0,
        STATUS_NOT_IMPLEMENTED
    );
}

#[test]
fn vault_sint64_insufficient_balance_and_transaction_stats_edges() {
    let (router, db) = setup();
    let handlers = router.handlers.read().unwrap();
    let any = GoogleAny::default();
    let now = 1_700_000_000u64;
    let gm = auth(Some(1), Some(90_000_001), true, now);
    let user2 = auth(Some(2), Some(90_000_002), false, now);

    // Empty tx stats for user 1 -> count = 0, earliest = 0
    let stats_empty = handlers["eve_public.plex.vault.transaction.api.GetStatisticsRequest"](
        &gm,
        &any,
        &DynamicQuasarMessage::new("E"),
    )
    .unwrap();
    let wm_empty = WireMessage::decode(&stats_empty.value).unwrap();
    let entry_b = wm_empty.fields.iter().find(|f| f.field_number == 1).unwrap().value.as_bytes().unwrap();
    let entry_wm = WireMessage::decode(entry_b).unwrap();
    assert_eq!(entry_wm.fields.iter().find(|f| f.field_number == 5).and_then(|f| f.value.as_varint()), Some(0));

    // Deposit via Sint64 in field 3 (+200 PLEX = 20_000 cents) and field 2 (+100 PLEX = 10_000 cents)
    db.with_mut_snapshot(|s| {
        s.account_plex_vault.insert(1, 0);
    });
    assert!(handlers["eve.plex.vault.assetholding.operation.api.DepositRequest"](
        &gm,
        &any,
        &msg_with(3, sub_val(DynamicValue::Sint64(20_000))),
    )
    .is_ok());
    assert!(handlers["eve.plex.vault.assetholding.operation.api.DepositRequest"](
        &gm,
        &any,
        &msg_with(2, sub_val(DynamicValue::Sint64(10_000))),
    )
    .is_ok());

    // Withdraw via Sint64 in field 3 (-150 PLEX) and field 2 (-50 PLEX)
    assert!(handlers["eve.plex.vault.assetholding.operation.api.WithdrawRequest"](
        &gm,
        &any,
        &msg_with(3, sub_val(DynamicValue::Sint64(15_000))),
    )
    .is_ok());
    assert!(handlers["eve.plex.vault.assetholding.operation.api.WithdrawRequest"](
        &gm,
        &any,
        &msg_with(2, sub_val(DynamicValue::Sint64(5_000))),
    )
    .is_ok());

    // Negative Sint64 withdraw -> 400
    assert_eq!(
        handlers["eve.plex.vault.assetholding.operation.api.WithdrawRequest"](
            &gm,
            &any,
            &msg_with(2, sub_val(DynamicValue::Sint64(-1_000))),
        )
        .unwrap_err()
        .0,
        STATUS_BAD_REQUEST
    );

    // Withdraw exceeding remaining balance (100 PLEX left, try 500 PLEX) -> 400 Insufficient PLEX balance
    let insuf = handlers["eve.plex.vault.assetholding.operation.api.WithdrawRequest"](
        &gm,
        &any,
        &msg_with(3, sub_val(DynamicValue::Int64(50_000))),
    )
    .unwrap_err();
    assert_eq!(insuf.0, STATUS_BAD_REQUEST);
    assert!(insuf.1.contains("Insufficient PLEX balance"));

    // Transaction log ownership & missing id guards
    assert_eq!(
        handlers["eve_public.plex.vault.transaction.api.GetLogRequest"](
            &gm,
            &any,
            &DynamicQuasarMessage::new("E"),
        )
        .unwrap_err()
        .0,
        STATUS_BAD_REQUEST
    );
    let tx_list = handlers["eve_public.plex.vault.transaction.api.GetAllLoggedForUserRequest"](
        &gm,
        &any,
        &DynamicQuasarMessage::new("E"),
    )
    .unwrap();
    let tx_wm = WireMessage::decode(&tx_list.value).unwrap();
    assert_eq!(tx_wm.fields.len(), 4);
    let first_tx_id = WireMessage::decode(tx_wm.fields[0].value.as_bytes().unwrap())
        .unwrap()
        .fields[0]
        .value
        .as_varint()
        .unwrap();
    // User 2 cannot read User 1's transaction log
    assert_eq!(
        handlers["eve_public.plex.vault.transaction.api.GetLogRequest"](
            &user2,
            &any,
            &msg_with(1, DynamicValue::Uint64(first_tx_id)),
        )
        .unwrap_err()
        .0,
        STATUS_NOT_FOUND
    );
    // GetStatisticsRequest with both positive incomes (300) and negative expenses (200)
    let stats_pop = handlers["eve_public.plex.vault.transaction.api.GetStatisticsRequest"](
        &gm,
        &any,
        &DynamicQuasarMessage::new("E"),
    )
    .unwrap();
    let wm_pop = WireMessage::decode(&stats_pop.value).unwrap();
    let entry_pop = WireMessage::decode(wm_pop.fields[0].value.as_bytes().unwrap()).unwrap();
    assert_eq!(
        entry_pop.fields.iter().find(|f| f.field_number == 5).and_then(|f| f.value.as_varint()),
        Some(4)
    );
}

#[test]
fn store_getters_schedules_tokens_and_disable_all_scoping() {
    let (router, db) = setup();
    let handlers = router.handlers.read().unwrap();
    let any = GoogleAny::default();
    let now = 1_700_000_000u64;
    let u1 = auth(Some(1), Some(90_000_001), false, now);
    let u2 = auth(Some(2), Some(90_000_002), false, now);

    db.with_mut_snapshot(|snap| {
        save_store_catalog(
            snap,
            &StoreCatalog {
                categories: vec![StoreCategory {
                    id: 1,
                    name: "Cat1".into(),
                    description: "D".into(),
                }],
                products: vec![StoreProduct {
                    id: 10,
                    name: "Prod10".into(),
                    description: "D".into(),
                    type_id: 34,
                    quantity: 1,
                    ..Default::default()
                }],
                offers: vec![
                    StoreOffer {
                        id: 501,
                        name: "TaggedOffer".into(),
                        description: "Desc".into(),
                        category_id: 1,
                        price_plex: 100,
                        product_ids: vec![10],
                        targeted: false,
                        price_cents: Some(1_000),
                        currency: Some("EUR".into()),
                        product_quantities: Default::default(),
                    },
                    StoreOffer {
                        id: 502,
                        name: "PlexOnlyOffer".into(),
                        description: "Desc".into(),
                        category_id: 1,
                        price_plex: 50,
                        product_ids: vec![10],
                        targeted: false,
                        price_cents: None,
                        currency: None,
                        product_quantities: Default::default(),
                    },
                ],
            },
        );
        let mut tags = HashMap::new();
        tags.insert(501, vec!["featured".to_string(), "sale".to_string()]);
        save_store_offer_tags(snap, &tags);

        snap.quasar_commerce.payment_schedules = serde_json::from_str(&String::from(serde_json::to_string(&vec![PaymentScheduleRecord {
                id: 90,
                user_id: 1,
                schedule_type: 1,
                next_payment_unix: now + 86_400,
                offer_id: "VEVC-501".into(),
                interval_days: 30,
                created_unix: now,
            }])
            .unwrap())).unwrap();
        snap.quasar_commerce.payment_tokens = serde_json::from_str(&String::from(serde_json::to_string(&vec![
                PaymentTokenRecord {
                    id: 11,
                    user_id: 1,
                    token_str: "U1-QP1".into(),
                    is_quick_pay: true,
                    consumed: false,
                },
                PaymentTokenRecord {
                    id: 12,
                    user_id: 1,
                    token_str: "U1-QP2".into(),
                    is_quick_pay: true,
                    consumed: false,
                },
                PaymentTokenRecord {
                    id: 13,
                    user_id: 2,
                    token_str: "U2-QP".into(),
                    is_quick_pay: true,
                    consumed: false,
                },
            ])
            .unwrap())).unwrap();
    });

    // Category / Product / Offer / TargetAudience missing / not found guards
    for ep in [
        "eve_public.store.category.api.GetRequest",
        "eve_public.store.product.api.GetRequest",
        "eve_public.store.offer.api.GetRequest",
    ] {
        assert_eq!(handlers[ep](&u1, &any, &msg_with(1, DynamicValue::Uint32(0))).unwrap_err().0, STATUS_BAD_REQUEST);
        assert_eq!(handlers[ep](&u1, &any, &msg_with(1, DynamicValue::Uint32(999_999))).unwrap_err().0, STATUS_NOT_FOUND);
    }
    let make_ta_id = |entry_name: &str| {
        let mut ta_id = DynamicQuasarMessage::new("TargetAudienceOfferId");
        ta_id.fields.insert(1, sub_val(DynamicValue::Sint32(1)));
        let mut entry = DynamicQuasarMessage::new("CatalogEntry");
        entry.fields.insert(1, DynamicValue::String(entry_name.into()));
        ta_id.fields.insert(2, DynamicValue::Message(Box::new(entry)));
        msg_with(1, DynamicValue::Message(Box::new(ta_id)))
    };
    assert_eq!(
        handlers["eve_public.store.targetaudience.offer.api.GetRequest"](
            &u1,
            &any,
            &msg_with(1, DynamicValue::Uint32(0)),
        )
        .unwrap_err()
        .0,
        STATUS_BAD_REQUEST
    );
    assert_eq!(
        handlers["eve_public.store.targetaudience.offer.api.GetRequest"](
            &u1,
            &any,
            &make_ta_id("999999"),
        )
        .unwrap_err()
        .0,
        STATUS_NOT_FOUND
    );

    // Store offer tags appear in GetResponse attributes
    let off_rsp = handlers["eve_public.store.offer.api.GetRequest"](&u1, &any, &msg_with(1, DynamicValue::Uint32(501))).unwrap();
    let off_wm = WireMessage::decode(&off_rsp.value).unwrap();
    let attr_wm = WireMessage::decode(off_wm.fields[0].value.as_bytes().unwrap()).unwrap();
    let tag_count = attr_wm.fields.iter().filter(|f| f.field_number == 2).count();
    assert_eq!(tag_count, 2);

    // CostRequest error guards: missing -> 400, not found -> 404, price_cents None -> 501
    assert_eq!(handlers["eve_public.payment.purchase.api.CostRequest"](&u1, &any, &DynamicQuasarMessage::new("E")).unwrap_err().0, STATUS_BAD_REQUEST);
    assert_eq!(handlers["eve_public.payment.purchase.api.CostRequest"](&u1, &any, &msg_with(1, DynamicValue::Uint32(999_999))).unwrap_err().0, STATUS_NOT_FOUND);
    assert_eq!(handlers["eve_public.payment.purchase.api.CostRequest"](&u1, &any, &msg_with(1, DynamicValue::Uint32(502))).unwrap_err().0, STATUS_NOT_IMPLEMENTED);

    // Schedule GetRequest & Token GetRequest cross-user isolation + missing ID
    assert_eq!(handlers["eve_public.payment.schedule.api.GetRequest"](&u1, &any, &DynamicQuasarMessage::new("E")).unwrap_err().0, STATUS_BAD_REQUEST);
    assert_eq!(handlers["eve_public.payment.schedule.api.GetRequest"](&u2, &any, &msg_with(1, DynamicValue::Uint64(90))).unwrap_err().0, STATUS_NOT_FOUND);
    assert_eq!(handlers["eve_public.payment.token.api.GetRequest"](&u1, &any, &DynamicQuasarMessage::new("E")).unwrap_err().0, STATUS_BAD_REQUEST);
    assert_eq!(handlers["eve_public.payment.token.api.GetRequest"](&u2, &any, &msg_with(1, DynamicValue::Uint32(11))).unwrap_err().0, STATUS_NOT_FOUND);

    // DisableAllRequest for u1 disables tokens 11 & 12, emits 2 notices, leaves u2's token 13 untouched!
    router.pending_notices.write().unwrap().clear();
    assert!(handlers["eve_public.payment.token.api.DisableAllRequest"](&u1, &any, &DynamicQuasarMessage::new("E")).is_ok());
    assert_eq!(router.pending_notices.read().unwrap().len(), 2);
    // Second call for u1 emits 0 notices
    router.pending_notices.write().unwrap().clear();
    assert!(handlers["eve_public.payment.token.api.DisableAllRequest"](&u1, &any, &DynamicQuasarMessage::new("E")).is_ok());
    assert_eq!(router.pending_notices.read().unwrap().len(), 0);
    // u2 still has token 13 in quick-pay
    let u2_qp = handlers["eve_public.payment.token.api.GetQuickPayRequest"](&u2, &any, &DynamicQuasarMessage::new("E")).unwrap();
    assert_eq!(WireMessage::decode(&u2_qp.value).unwrap().fields.len(), 1);
}

#[test]
fn fulfillment_and_purchase_nested_order_omega_and_raw_fallback_edges() {
    let (router, db) = setup();
    let handlers = router.handlers.read().unwrap();
    let any = GoogleAny::default();
    let now = 1_700_000_000u64;
    let cid_no_loc = 90_777_001i64;
    let cid_ok = 90_000_001i64;

    db.with_mut_snapshot(|snap| {
        let mut ch_bad = snap.characters[&cid_ok].clone();
        ch_bad.character_id = cid_no_loc;
        ch_bad.user_id = 55;
        ch_bad.station_id = None;
        ch_bad.structure_id = None;
        ch_bad.home_station_id = 0;
        snap.characters.insert(cid_no_loc, ch_bad);

        save_store_catalog(
            snap,
            &StoreCatalog {
                categories: vec![
                    StoreCategory { id: 1, name: "Omega".into(), description: "O".into() },
                    StoreCategory { id: 2, name: "Services".into(), description: "S".into() },
                ],
                products: vec![
                    StoreProduct {
                        id: 101,
                        name: "30 Days Omega".into(),
                        description: "Omega".into(),
                        type_id: 0,
                        quantity: 1,
                        entitlement: StoreProductEntitlement::OmegaLicense {
                            duration_secs: 30 * 86_400,
                        },
                    },
                    StoreProduct {
                        id: 102,
                        name: "Trit".into(),
                        description: "T".into(),
                        type_id: 34,
                        quantity: 2,
                        ..Default::default()
                    },
                ],
                offers: vec![
                    StoreOffer {
                        id: 1001,
                        name: "30 Days Omega".into(),
                        description: "Omega".into(),
                        category_id: 1,
                        price_plex: 500,
                        product_ids: vec![101],
                        targeted: false,
                        price_cents: Some(1999),
                        currency: Some("USD".into()),
                        product_quantities: Default::default(),
                    },
                    StoreOffer {
                        id: 2001,
                        name: "Trit Offer".into(),
                        description: "Trit".into(),
                        category_id: 2,
                        price_plex: 50,
                        product_ids: vec![102],
                        targeted: false,
                        price_cents: Some(499),
                        currency: Some("USD".into()),
                        product_quantities: Default::default(),
                    },
                ],
            },
        );
        snap.quasar_commerce.payment_tokens = serde_json::from_str(&String::from(serde_json::to_string(&vec![
                PaymentTokenRecord { id: 1, user_id: 1, token_str: "T1".into(), is_quick_pay: true, consumed: false },
                PaymentTokenRecord { id: 2, user_id: 1, token_str: "T2".into(), is_quick_pay: false, consumed: false },
                PaymentTokenRecord { id: 3, user_id: 1, token_str: "T3".into(), is_quick_pay: true, consumed: false },
                PaymentTokenRecord { id: 4, user_id: 55, token_str: "T4".into(), is_quick_pay: true, consumed: false },
            ])
            .unwrap())).unwrap();
    });

    // DeliverItemRequest: character with no valid station -> 400; default type_id/qty with explicit field 1 cid -> 200
    let gm = auth(Some(1), Some(cid_ok as u32), true, now);
    let deliv_no_sta = msg_with(1, sub_val(DynamicValue::Int64(cid_no_loc)));
    assert_eq!(
        handlers["eve.fulfillment.api.DeliverItemRequest"](&gm, &any, &deliv_no_sta)
            .unwrap_err()
            .0,
        STATUS_BAD_REQUEST
    );
    let deliv_default = msg_with(1, DynamicValue::Uint64(cid_ok as u64));
    assert!(handlers["eve.fulfillment.api.DeliverItemRequest"](&gm, &any, &deliv_default).is_ok());

    // TokenRequest error guards: missing token id -> 400, non-quick-pay token -> 400, missing offer -> 404, missing token -> 404, no valid station -> 400
    let u1 = auth(Some(1), Some(cid_ok as u32), false, now);
    let u55 = auth(Some(55), Some(cid_no_loc as u32), false, now);
    assert_eq!(
        handlers["eve_public.payment.purchase.api.TokenRequest"](&u1, &any, &msg_with(1, DynamicValue::Uint32(1001)))
            .unwrap_err()
            .0,
        STATUS_BAD_REQUEST
    );
    let mut non_qp = msg_with(1, DynamicValue::Uint32(2001));
    non_qp.fields.insert(2, DynamicValue::Uint32(2));
    assert_eq!(
        handlers["eve_public.payment.purchase.api.TokenRequest"](&u1, &any, &non_qp)
            .unwrap_err()
            .0,
        STATUS_BAD_REQUEST
    );
    let mut missing_off = msg_with(1, DynamicValue::Uint32(999_999));
    missing_off.fields.insert(2, DynamicValue::Uint32(1));
    assert_eq!(
        handlers["eve_public.payment.purchase.api.TokenRequest"](&u1, &any, &missing_off)
            .unwrap_err()
            .0,
        STATUS_NOT_FOUND
    );
    let mut missing_tok = msg_with(1, DynamicValue::Uint32(1001));
    missing_tok.fields.insert(2, DynamicValue::Uint32(999_999));
    assert_eq!(
        handlers["eve_public.payment.purchase.api.TokenRequest"](&u1, &any, &missing_tok)
            .unwrap_err()
            .0,
        STATUS_NOT_FOUND
    );
    let mut no_sta_buy = msg_with(1, DynamicValue::Uint32(2001));
    no_sta_buy.fields.insert(2, DynamicValue::Uint32(4));
    assert_eq!(
        handlers["eve_public.payment.purchase.api.TokenRequest"](&u55, &any, &no_sta_buy)
            .unwrap_err()
            .0,
        STATUS_BAD_REQUEST
    );

    // Nested order { offer { id: "VEVC-1001" }, qty: 2 } for Omega offer creates schedule + Omega notice + skips item delivery
    let mut offer_inner = DynamicQuasarMessage::new("OfferId");
    offer_inner.fields.insert(1, DynamicValue::String("VEVC-1001".into()));
    let mut order_msg = DynamicQuasarMessage::new("Order");
    order_msg.fields.insert(1, DynamicValue::Message(Box::new(offer_inner)));
    order_msg.fields.insert(2, DynamicValue::Uint32(2));
    let mut omega_req = DynamicQuasarMessage::new("TokenReq");
    omega_req.fields.insert(1, DynamicValue::Message(Box::new(order_msg)));
    omega_req.fields.insert(2, sub_val(DynamicValue::Uint32(1)));

    router.pending_notices.write().unwrap().clear();
    let omega_rsp = handlers["eve_public.payment.purchase.api.TokenRequest"](&u1, &any, &omega_req).unwrap();
    assert!(!omega_rsp.value.is_empty());
    // Omega ActivatedNotice + Schedule SetNotice pushed
    assert!(router.pending_notices.read().unwrap().len() >= 2);
    let sched_exists = db.with_snapshot(|s| !s.quasar_commerce.payment_schedules.is_empty());
    assert!(sched_exists);

    // Raw protobuf bytes fallback when dyn_msg is empty (field 1 = offer 2001, field 2 = token 3, field 3 = qty 2)
    let raw_bytes = WireMessage {
        fields: vec![
            WireField {
                field_number: 1,
                value: WireValue::Varint(2001),
            },
            WireField {
                field_number: 2,
                value: WireValue::Varint(3),
            },
            WireField {
                field_number: 3,
                value: WireValue::Varint(2),
            },
        ],
    }
    .encode();
    let raw_any = GoogleAny {
        type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.payment.purchase.api.TokenRequest"),
        value: raw_bytes,
    };
    let raw_rsp = handlers["eve_public.payment.purchase.api.TokenRequest"](
        &u1,
        &raw_any,
        &DynamicQuasarMessage::new("Empty"),
    )
    .unwrap();
    assert!(!raw_rsp.value.is_empty());
    let receipts_count = db.with_snapshot(|s| {
        s.quasar_commerce.payment_receipts.len()
    });
    assert_eq!(receipts_count, 2);
}

#[test]
fn auto_store_seed_suppression_and_item_notifier_are_isolated_per_repository() {
    let db_a = Arc::new(WorldRepository::with_demo_seed());
    let db_b = Arc::new(WorldRepository::with_demo_seed());
    let _router_unseeded = PublicGatewayRouter::new_with_store_seed(
        QuasarDescriptorRegistry::open_default_or_empty(),
        Arc::clone(&db_a),
        shared_sde(),
        false,
    );
    assert!(db_a.with_snapshot(|s| s.quasar_commerce.nes_store_catalog.is_none()));
    let _router_seeded = PublicGatewayRouter::new_with_store_seed(
        QuasarDescriptorRegistry::open_default_or_empty(),
        Arc::clone(&db_b),
        shared_sde(),
        true,
    );
    assert!(db_b.with_snapshot(|s| s.quasar_commerce.nes_store_catalog.is_some()));

    let ctx_a = Arc::new(crate::router::ServerContext::new());
    let ctx_b = Arc::new(crate::router::ServerContext::new());
    let char_id = 90_000_001i64;
    ctx_a
        .db
        .acquire_online_lock(1, 71_001, Some(char_id), false, ctx_a.now_unix())
        .unwrap();
    ctx_b
        .db
        .acquire_online_lock(1, 71_002, Some(char_id), false, ctx_b.now_unix())
        .unwrap();
    let _ = ctx_a.drain_notifications_for_char(char_id);
    let _ = ctx_b.drain_notifications_for_char(char_id);

    let item = eve_db::InventoryItemRecord {
        item_id: 910_001,
        type_id: 34,
        owner_id: char_id,
        location_id: 60_003_760,
        flag: eve_db::InventoryFlag::Hangar,
        quantity: 5,
        singleton: false,
        version: 1,
        ..Default::default()
    };
    ctx_a.db.with_mut_snapshot(|s| {
        s.items.insert(910_001, item);
    });

    assert!(ctx_a
        .drain_notifications_for_char(char_id)
        .iter()
        .any(|n| n.event == "OnItemChange"));
    assert!(ctx_b.drain_notifications_for_char(char_id).is_empty());
}

#[test]
fn store_purchase_regression_guards_eco14_through_eco26() {
    let (router, db) = setup();
    let now = 1_750_000_000_u64;
    let uid1 = 1_u64;
    let uid2 = 2_u64;
    let uid3 = 3_u64;
    let cid1 = 90_000_001_i64;
    let cid2 = 90_000_002_i64;
    let biomassed_cid = 90_000_099_i64;
    let station_id = 60_003_760_i64;

    db.with_mut_snapshot(|snap| {
        snap.account_plex_vault.insert(uid1, 10_000);
        snap.account_plex_vault.insert(uid2, 10_000);
        if let Some(ch) = snap.characters.get_mut(&cid1) {
            ch.station_id = Some(station_id);
            ch.clone_grade = 1;
        }
        let mut ch2 = snap.characters[&cid1].clone();
        ch2.character_id = cid2;
        ch2.user_id = uid2;
        snap.characters.insert(cid2, ch2);
        let mut bio = snap.characters[&cid1].clone();
        bio.character_id = biomassed_cid;
        bio.user_id = 0; // biomassed character retained in snapshot with user_id == 0
        snap.characters.insert(biomassed_cid, bio);

        // Near-i32::MAX hangar stack (clear any demo-seeded type 35 first) to verify second-stack creation on overflow
        snap.items.retain(|_, it| !(it.owner_id == cid1 && it.location_id == station_id && it.type_id == 35));
        let item_id = snap.alloc_entity_id();
        snap.items.insert(
            item_id,
            eve_db::InventoryItemRecord {
                item_id,
                type_id: 35,
                owner_id: cid1,
                location_id: station_id,
                flag: eve_db::InventoryFlag::Hangar,
                quantity: i32::MAX - 5,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );

        let mut cat = read_store_catalog(snap);
        cat.products.extend([
            StoreProduct {
                id: 9101,
                name: "Omega SKIN Bundle".into(),
                description: "Physical SKIN named Omega".into(),
                type_id: 34_599,
                quantity: 1,
                entitlement: StoreProductEntitlement::None,
            },
            StoreProduct {
                id: 9102,
                name: "Virtual No Entitlement".into(),
                description: "No entitlement set".into(),
                type_id: 0,
                quantity: 5,
                entitlement: StoreProductEntitlement::None,
            },
            StoreProduct {
                id: 9103,
                name: "Pyerite 10".into(),
                description: "Ten Pyerite".into(),
                type_id: 35,
                quantity: 10,
                entitlement: StoreProductEntitlement::None,
            },
            StoreProduct {
                id: 9104,
                name: "Weekly SP 20k".into(),
                description: "Explicit weekly SP".into(),
                type_id: 0,
                quantity: 20_000,
                entitlement: StoreProductEntitlement::WeeklyFreeSkillPoints { sp_amount: 20_000 },
            },
        ]);
        cat.offers.extend([
            StoreOffer {
                id: 9101,
                name: "Omega Lookalike Offer".into(),
                description: "Category 1 SKIN".into(),
                category_id: 1,
                price_plex: 100,
                product_ids: vec![9101],
                targeted: false,
                price_cents: None,
                currency: None,
                product_quantities: Default::default(),
            },
            StoreOffer {
                id: 9102,
                name: "Weekly SP Lookalike".into(),
                description: "Unattributed 0-price offer".into(),
                category_id: 3,
                price_plex: 0,
                product_ids: vec![9102],
                targeted: false,
                price_cents: None,
                currency: None,
                product_quantities: Default::default(),
            },
            StoreOffer {
                id: 9103,
                name: "Trit Overflow Offer".into(),
                description: "Delivers 10 Tritanium".into(),
                category_id: 2,
                price_plex: 10,
                product_ids: vec![9103],
                targeted: false,
                price_cents: None,
                currency: None,
                product_quantities: Default::default(),
            },
            StoreOffer {
                id: 9104,
                name: "Display Name Collision".into(),
                description: "Targeted".into(),
                category_id: 2,
                price_plex: 10,
                product_ids: vec![9103],
                targeted: true,
                price_cents: Some(u64::from(u32::MAX) + 50),
                currency: Some("USD".into()),
                product_quantities: Default::default(),
            },
            StoreOffer {
                id: 9105,
                name: "Explicit Weekly 20k".into(),
                description: "Explicit weekly SP".into(),
                category_id: 3,
                price_plex: 0,
                product_ids: vec![9104],
                targeted: false,
                price_cents: None,
                currency: None,
                product_quantities: Default::default(),
            },
        ]);
        save_store_catalog(snap, &cat);
        let mut tags = read_store_offer_tags(snap);
        tags.insert(9101, vec!["omega".into()]);
        tags.insert(9102, vec!["omega-weekly-free-sp".into()]);
        save_store_offer_tags(snap, &tags);

        // Two different users each own a quick-pay token with numeric id == 77
        snap.quasar_commerce.payment_tokens.extend([
            PaymentTokenRecord {
                id: 77,
                user_id: uid1,
                token_str: "u1-t77".into(),
                is_quick_pay: true,
                consumed: false,
            },
            PaymentTokenRecord {
                id: 77,
                user_id: uid2,
                token_str: "u2-t77".into(),
                is_quick_pay: true,
                consumed: false,
            },
        ]);
        // Schedule for > u32::MAX offer 9104 to verify u64 receipt persistence
        snap.quasar_commerce.payment_schedules.push(PaymentScheduleRecord {
            id: 500,
            user_id: uid2,
            schedule_type: 2,
            next_payment_unix: now - 10,
            offer_id: "9104".into(),
            interval_days: 30,
            created_unix: now - 100,
        });
    });

    // ECO-14: Heuristic-only Omega offer 9101 grants item without Omega time; offer 9102 does NOT resolve weekly SP
    let cat = db.with_snapshot(read_store_catalog);
    let off_9101 = cat.offers.iter().find(|o| o.id == 9101).unwrap();
    let off_9102 = cat.offers.iter().find(|o| o.id == 9102).unwrap();
    let off_9105 = cat.offers.iter().find(|o| o.id == 9105).unwrap();
    assert!(!is_omega_store_offer(off_9101, &cat, &["omega".into()]));
    assert!(compute_omega_license_duration_secs(off_9101, &cat, &["omega".into()], 1).is_none());
    assert!(!is_omega_weekly_sp_offer(off_9102, &cat, &["omega-weekly-free-sp".into()]));
    assert_eq!(db.with_snapshot(|s| resolve_omega_weekly_free_sp_grant(s, 9102)), None);
    assert!(is_omega_weekly_sp_offer(off_9105, &cat, &[]));
    assert_eq!(db.with_snapshot(|s| resolve_omega_weekly_free_sp_grant(s, 9105)), Some(20_000));

    // ECO-14 admin CreateProductRequest parses attributes.license into StoreProductEntitlement::OmegaLicense
    let gm = auth(Some(1), Some(cid1 as u32), true, now);
    let handlers = router.handlers.read().unwrap();
    let any = GoogleAny::default();
    let mut dur_msg = DynamicQuasarMessage::new("Duration");
    dur_msg.fields.insert(1, DynamicValue::Int64(60 * 86_400));
    let mut lic_msg = DynamicQuasarMessage::new("License");
    lic_msg.fields.insert(1, DynamicValue::Message(Box::new(dur_msg)));
    lic_msg.fields.insert(2, DynamicValue::String("eve_clonestate_omega".into()));
    let mut attr_msg = DynamicQuasarMessage::new("ProductAttributes");
    attr_msg.fields.insert(1, DynamicValue::String("60d Omega License".into()));
    attr_msg.fields.insert(6, DynamicValue::Message(Box::new(lic_msg)));
    let mut cp_req = DynamicQuasarMessage::new("CreateProduct");
    cp_req.fields.insert(1, DynamicValue::Int32(1));
    cp_req.fields.insert(2, DynamicValue::Message(Box::new(attr_msg)));
    assert!(handlers["eve.store.admin.api.CreateProductRequest"](&gm, &any, &cp_req).is_ok());
    db.with_snapshot(|s| {
        let cat = read_store_catalog(s);
        let created = cat.products.iter().find(|p| p.name == "60d Omega License").unwrap();
        assert_eq!(
            created.entitlement,
            StoreProductEntitlement::OmegaLicense {
                duration_secs: 60 * 86_400
            }
        );
    });

    // ECO-15 & ECO-16: PurchaseRequest near i32::MAX stack creates a second stack; DeliverItemRequest uses ship singleton rule
    let p1 = auth(Some(1), Some(cid1 as u32), false, now);
    let mut purch_9103 = DynamicQuasarMessage::new("PurchaseReq");
    let mut off_ref = DynamicQuasarMessage::new("Offer");
    off_ref.fields.insert(1, DynamicValue::Uint32(9103));
    purch_9103.fields.insert(1, DynamicValue::Message(Box::new(off_ref)));
    assert!(handlers["eve_public.plex.vault.api.PurchaseRequest"](&p1, &any, &purch_9103).is_ok());
    db.with_snapshot(|s| {
        let mut qtys: Vec<i32> = s
            .items
            .values()
            .filter(|i| i.owner_id == cid1 && i.location_id == station_id && i.type_id == 35)
            .map(|i| i.quantity)
            .collect();
        qtys.sort_unstable();
        assert_eq!(qtys, vec![10, i32::MAX - 5]);
    });
    let mut deliv_ship = DynamicQuasarMessage::new("DeliverItem");
    deliv_ship.fields.insert(1, DynamicValue::Int64(cid1));
    deliv_ship.fields.insert(2, sub_val(DynamicValue::Uint32(587)));
    deliv_ship.fields.insert(3, DynamicValue::Int32(1));
    assert!(handlers["eve.fulfillment.api.DeliverItemRequest"](&gm, &any, &deliv_ship).is_ok());
    db.with_snapshot(|s| {
        assert!(s.items.values().any(|i| i.owner_id == cid1 && i.type_id == 587 && i.singleton));
    });
    let mut deliv_bio = DynamicQuasarMessage::new("DeliverItemBio");
    deliv_bio.fields.insert(1, DynamicValue::Int64(biomassed_cid));
    assert_eq!(
        handlers["eve.fulfillment.api.DeliverItemRequest"](&gm, &any, &deliv_bio)
            .unwrap_err()
            .0,
        STATUS_NOT_FOUND
    );

    // ECO-19: User 2 buying with token_id 77 succeeds using uid2's token while User 3 gets 403 Forbidden
    let p2 = auth(Some(uid2 as i32), Some(cid2 as u32), false, now);
    let p3 = auth(Some(uid3 as i32), None, false, now);
    let mut cat_usd = db.with_snapshot(read_store_catalog);
    cat_usd.offers.push(StoreOffer {
        id: 9106,
        name: "Token Trit".into(),
        description: "USD".into(),
        category_id: 2,
        price_plex: 0,
        product_ids: vec![9103],
        targeted: false,
        price_cents: Some(250),
        currency: Some("USD".into()),
        product_quantities: Default::default(),
    });
    db.with_mut_snapshot(|s| save_store_catalog(s, &cat_usd));
    let mut tok_req = DynamicQuasarMessage::new("TokenReq");
    tok_req.fields.insert(1, DynamicValue::Uint32(9106));
    tok_req.fields.insert(2, DynamicValue::Uint32(77));
    assert!(handlers["eve_public.payment.purchase.api.TokenRequest"](&p2, &any, &tok_req).is_ok());
    assert_eq!(
        handlers["eve_public.payment.purchase.api.TokenRequest"](&p3, &any, &tok_req)
            .unwrap_err()
            .0,
        STATUS_FORBIDDEN
    );
    db.with_snapshot(|s| {
        assert!(!s.quasar_commerce.payment_tokens.iter().find(|t| t.id == 77 && t.user_id == uid1).unwrap().consumed);
        assert!(s.quasar_commerce.payment_tokens.iter().find(|t| t.id == 77 && t.user_id == uid2).unwrap().consumed);
    });

    // ECO-21: Due payment schedule preserves > u32::MAX cents receipt; CostRequest rejects > u32::MAX with 400
    // Provide an active quick-pay token for uid2 (since token 77 was just consumed by TokenRequest above).
    db.with_mut_snapshot(|s| {
        s.quasar_commerce.payment_tokens.push(PaymentTokenRecord {
            id: 78,
            user_id: uid2,
            token_str: "u2-t78".into(),
            is_quick_pay: true,
            consumed: false,
        });
    });
    process_due_payment_schedules(&db, &router.pending_notices, now);
    db.with_snapshot(|s| {
        assert!(s
            .quasar_commerce
            .payment_receipts
            .iter()
            .any(|r| r.user_id == uid2 && r.amount_in_cents == u64::from(u32::MAX) + 50));
    });
    assert_eq!(
        handlers["eve_public.payment.purchase.api.CostRequest"](
            &p1,
            &any,
            &msg_with(1, DynamicValue::Uint32(9104)),
        )
        .unwrap_err()
        .0,
        STATUS_BAD_REQUEST
    );

    // ECO-22: targetaudience.offer.api.GetRequest rejects offer display-name match when key mismatches offer id/admin entry
    db.with_mut_snapshot(|s| {
        s.quasar_commerce.targeted_offers.insert(
            "1:9104".into(),
            eve_db::TargetedOfferAdminRecord {
                user_id: 1,
                catalogue_entry_name: "9104".into(),
                promoted: true,
                retracted: false,
                earliest_reissue_unix: 0,
                partner_code: String::new(),
            },
        );
    });
    let mut name_collision_id = DynamicQuasarMessage::new("TargetAudienceId");
    name_collision_id.fields.insert(1, sub_val(DynamicValue::Sint32(1)));
    let mut entry_name = DynamicQuasarMessage::new("CatalogEntry");
    entry_name.fields.insert(1, DynamicValue::String("Display Name Collision".into()));
    name_collision_id.fields.insert(2, DynamicValue::Message(Box::new(entry_name)));
    assert_eq!(
        handlers["eve_public.store.targetaudience.offer.api.GetRequest"](
            &p1,
            &any,
            &msg_with(1, DynamicValue::Message(Box::new(name_collision_id))),
        )
        .unwrap_err()
        .0,
        STATUS_NOT_FOUND
    );

    // ECO-23: notice_user_scope & encode_targeted_offer_list_response guard against u64 -> i32 truncation
    assert!(notice_user_scope(u64::from(u32::MAX), "test").is_none());
    assert!(encode_targeted_offer_list_response(&cat_usd.offers, u64::from(u32::MAX), &DynamicQuasarMessage::new("L")).is_err());

    // ECO-26: Gifting to a biomassed character (user_id == 0) fails 404 before charging buyer PLEX
    let plex_before = db.with_snapshot(|s| s.unified_plex_balance_for_user(uid1));
    let mut gift_bio = DynamicQuasarMessage::new("GiftReq");
    gift_bio.fields.insert(1, DynamicValue::Uint32(9103));
    let mut gm_msg = DynamicQuasarMessage::new("GiftMeta");
    gm_msg.fields.insert(3, sub_val(DynamicValue::Int64(biomassed_cid)));
    gift_bio.fields.insert(3, DynamicValue::Message(Box::new(gm_msg)));
    assert_eq!(
        handlers["eve_public.plex.vault.api.PurchaseRequest"](&p1, &any, &gift_bio)
            .unwrap_err()
            .0,
        STATUS_NOT_FOUND
    );
    assert_eq!(db.with_snapshot(|s| s.unified_plex_balance_for_user(uid1)), plex_before);
}

#[test]
fn shared_product_offer_link_quantities_and_u64_token_purchase_receipts() {
    let (router, db) = setup();
    let handlers = router.handlers.read().unwrap();
    let now = 1_760_000_000_u64;
    let uid = 1_u64;
    let cid = 90_000_001_i64;
    let station_id = 60_003_760_i64;

    db.with_mut_snapshot(|s| {
        s.items.retain(|_, item| {
            !(item.owner_id == cid && item.location_id == station_id && item.type_id == 34)
        });
        s.account_plex_vault.insert(uid, 50_000);
        s.quasar_commerce.payment_tokens.push(PaymentTokenRecord {
            id: 91,
            user_id: uid,
            token_str: "tok-91".into(),
            is_quick_pay: true,
            consumed: false,
        });
    });

    let gm = auth(Some(uid as i32), Some(cid as u32), true, now);
    let player = auth(Some(uid as i32), Some(cid as u32), false, now);
    let any = GoogleAny::default();

    // 1. Shared physical StoreProduct (1x Tritanium) linked into 1x Offer A and 10x Offer B without mutating product.
    let mut tid_msg = DynamicQuasarMessage::new("Tid");
    tid_msg.fields.insert(1, DynamicValue::Uint32(34));
    let mut item_msg = DynamicQuasarMessage::new("EveItem");
    item_msg.fields.insert(1, DynamicValue::Message(Box::new(tid_msg)));
    let mut prod_attrs = DynamicQuasarMessage::new("ProdAttrs");
    prod_attrs.fields.insert(1, DynamicValue::String("Tritanium Unit".into()));
    prod_attrs.fields.insert(2, DynamicValue::Message(Box::new(item_msg)));
    let mut prod_req = DynamicQuasarMessage::new("CreateProductRequest");
    prod_req.fields.insert(1, DynamicValue::Int32(1));
    prod_req.fields.insert(2, DynamicValue::Message(Box::new(prod_attrs)));
    let prod_resp = handlers["eve.store.admin.api.CreateProductRequest"](&gm, &any, &prod_req).unwrap();
    let prod_dyn = router
        .descriptors
        .decode_dynamic("eve.store.admin.api.CreateProductResponse", &prod_resp.value)
        .unwrap();
    let Some(DynamicValue::Message(p_id_msg)) = prod_dyn.get(1) else { panic!("prod id"); };
    let Some(&DynamicValue::Uint32(trit_prod_id)) = p_id_msg.get(1) else { panic!("prod seq"); };

    let mk_offer_req = |name: &str, pid: u32, link_qty: u32, price_plex: i64, cents: Option<u64>, tag: Option<&str>| {
        let mut off_attrs = DynamicQuasarMessage::new("OfferAttrs");
        off_attrs.fields.insert(1, DynamicValue::String(name.into()));
        let mut plex_price = DynamicQuasarMessage::new("PlexPrice");
        plex_price.fields.insert(1, DynamicValue::Int64(price_plex * 100));
        off_attrs.fields.insert(5, DynamicValue::Message(Box::new(plex_price)));
        if let Some(c) = cents {
            let mut cp = DynamicQuasarMessage::new("CurrencyPrice");
            cp.fields.insert(1, DynamicValue::String("USD".into()));
            cp.fields.insert(2, DynamicValue::Int64(c as i64));
            off_attrs.fields.insert(3, DynamicValue::Repeated(vec![DynamicValue::Message(Box::new(cp))]));
        }
        if let Some(t) = tag {
            off_attrs.fields.insert(16, DynamicValue::Repeated(vec![DynamicValue::String(t.into())]));
        }
        let mut pid_ident = DynamicQuasarMessage::new("ProdIdent");
        pid_ident.fields.insert(1, DynamicValue::Uint32(pid));
        let mut link_msg = DynamicQuasarMessage::new("ProdLink");
        link_msg.fields.insert(1, DynamicValue::Message(Box::new(pid_ident)));
        link_msg.fields.insert(2, DynamicValue::Int32(link_qty as i32));
        off_attrs.fields.insert(18, DynamicValue::Repeated(vec![DynamicValue::Message(Box::new(link_msg))]));
        let mut req = DynamicQuasarMessage::new("CreateOfferRequest");
        req.fields.insert(1, DynamicValue::Message(Box::new(off_attrs)));
        req
    };

    let parse_offer_id = |any_resp: GoogleAny| -> u32 {
        let d = router
            .descriptors
            .decode_dynamic("eve.store.admin.api.CreateOfferResponse", &any_resp.value)
            .unwrap();
        let Some(DynamicValue::Message(m)) = d.get(1) else { panic!("offer ident"); };
        let Some(DynamicValue::String(s)) = m.get(1) else { panic!("offer id str"); };
        s.parse::<u32>().unwrap()
    };

    let off_1x = parse_offer_id(handlers["eve.store.admin.api.CreateOfferRequest"](
        &gm,
        &any,
        &mk_offer_req("Trit 1x", trit_prod_id, 1, 10, None, None),
    ).unwrap());
    let off_10x = parse_offer_id(handlers["eve.store.admin.api.CreateOfferRequest"](
        &gm,
        &any,
        &mk_offer_req("Trit 10x", trit_prod_id, 10, 80, Some(u64::from(u32::MAX) + 50), None),
    ).unwrap());

    // Product record itself must stay unmutated (quantity == 1).
    db.with_snapshot(|s| {
        let cat = read_store_catalog(s);
        let p = cat.products.iter().find(|p| p.id == trit_prod_id).unwrap();
        assert_eq!(p.quantity, 1);
    });

    // Purchase 1x and 10x separately and assert hangar stacks reflect each offer's own link quantity.
    let mut buy_1x = DynamicQuasarMessage::new("PurchaseReq");
    buy_1x.fields.insert(1, DynamicValue::Uint32(off_1x));
    assert!(handlers["eve_public.plex.vault.api.PurchaseRequest"](&player, &any, &buy_1x).is_ok());
    let qty_after_1x: i32 = db.with_snapshot(|s| {
        s.items.values().filter(|i| i.owner_id == cid && i.type_id == 34).map(|i| i.quantity).sum()
    });
    assert_eq!(qty_after_1x, 1);

    let mut buy_10x = DynamicQuasarMessage::new("PurchaseReq");
    buy_10x.fields.insert(1, DynamicValue::Uint32(off_10x));
    assert!(handlers["eve_public.plex.vault.api.PurchaseRequest"](&player, &any, &buy_10x).is_ok());
    let qty_after_10x: i32 = db.with_snapshot(|s| {
        s.items.values().filter(|i| i.owner_id == cid && i.type_id == 34).map(|i| i.quantity).sum()
    });
    assert_eq!(qty_after_10x, 11);

    // 2. Shared Omega product (30d) linked into 1x (30d) and 3x (90d) offers computes per-offer durations.
    let mut dur_msg = DynamicQuasarMessage::new("Duration");
    dur_msg.fields.insert(1, DynamicValue::Int64(30 * 86_400));
    let mut lic_msg = DynamicQuasarMessage::new("License");
    lic_msg.fields.insert(1, DynamicValue::Message(Box::new(dur_msg)));
    lic_msg.fields.insert(2, DynamicValue::String("eve_clonestate_omega".into()));
    let mut op_attrs = DynamicQuasarMessage::new("ProdAttrs");
    op_attrs.fields.insert(1, DynamicValue::String("Omega Unit".into()));
    op_attrs.fields.insert(6, DynamicValue::Message(Box::new(lic_msg)));
    let mut op_req = DynamicQuasarMessage::new("CreateProductRequest");
    op_req.fields.insert(1, DynamicValue::Int32(1));
    op_req.fields.insert(2, DynamicValue::Message(Box::new(op_attrs)));
    let op_dyn = router
        .descriptors
        .decode_dynamic(
            "eve.store.admin.api.CreateProductResponse",
            &handlers["eve.store.admin.api.CreateProductRequest"](&gm, &any, &op_req).unwrap().value,
        )
        .unwrap();
    let Some(DynamicValue::Message(op_id_msg)) = op_dyn.get(1) else { panic!("omega prod"); };
    let Some(&DynamicValue::Uint32(omega_prod_id)) = op_id_msg.get(1) else { panic!("omega seq"); };

    let off_omega_1x = parse_offer_id(handlers["eve.store.admin.api.CreateOfferRequest"](
        &gm,
        &any,
        &mk_offer_req("Omega 1x", omega_prod_id, 1, 500, None, None),
    ).unwrap());
    let off_omega_3x = parse_offer_id(handlers["eve.store.admin.api.CreateOfferRequest"](
        &gm,
        &any,
        &mk_offer_req("Omega 3x", omega_prod_id, 3, 1_400, None, None),
    ).unwrap());
    db.with_snapshot(|s| {
        let cat = read_store_catalog(s);
        let o1 = cat.offers.iter().find(|o| o.id == off_omega_1x).unwrap();
        let o3 = cat.offers.iter().find(|o| o.id == off_omega_3x).unwrap();
        assert_eq!(compute_omega_license_duration_secs(o1, &cat, &[], 1), Some(30 * 86_400));
        assert_eq!(compute_omega_license_duration_secs(o3, &cat, &[], 1), Some(90 * 86_400));
    });

    // Reject CreateOfferRequest attempting to convert an already-shared None product into WeeklyFreeSkillPoints.
    let mut virt_attrs = DynamicQuasarMessage::new("ProdAttrs");
    virt_attrs.fields.insert(1, DynamicValue::String("Shared Virtual".into()));
    let mut virt_req = DynamicQuasarMessage::new("CreateProductRequest");
    virt_req.fields.insert(1, DynamicValue::Int32(1));
    virt_req.fields.insert(2, DynamicValue::Message(Box::new(virt_attrs)));
    let virt_dyn = router
        .descriptors
        .decode_dynamic(
            "eve.store.admin.api.CreateProductResponse",
            &handlers["eve.store.admin.api.CreateProductRequest"](&gm, &any, &virt_req).unwrap().value,
        )
        .unwrap();
    let Some(DynamicValue::Message(v_id_msg)) = virt_dyn.get(1) else { panic!("virt id"); };
    let Some(&DynamicValue::Uint32(virt_pid)) = v_id_msg.get(1) else { panic!("virt seq"); };
    assert!(handlers["eve.store.admin.api.CreateOfferRequest"](
        &gm,
        &any,
        &mk_offer_req("Existing Offer", virt_pid, 1, 10, None, None),
    ).is_ok());
    assert_eq!(
        handlers["eve.store.admin.api.CreateOfferRequest"](
            &gm,
            &any,
            &mk_offer_req("Hijack Weekly SP", virt_pid, 5_000, 0, None, Some("omega-weekly-free-sp")),
        )
        .unwrap_err()
        .0,
        STATUS_BAD_REQUEST
    );

    // 3. Duplicate product_id links in CreateOfferRequest deduplicate and checked-sum quantities.
    let mk_multi_link_offer_req = |name: &str, links: &[(u32, Option<i32>)]| -> DynamicQuasarMessage {
        let mut off_attrs = DynamicQuasarMessage::new("OfferAttrs");
        off_attrs.fields.insert(1, DynamicValue::String(name.into()));
        let mut plex_price = DynamicQuasarMessage::new("PlexPrice");
        plex_price.fields.insert(1, DynamicValue::Int64(100 * 100));
        off_attrs.fields.insert(5, DynamicValue::Message(Box::new(plex_price)));
        let link_msgs: Vec<DynamicValue> = links
            .iter()
            .map(|&(pid, qty_opt)| {
                let mut pid_ident = DynamicQuasarMessage::new("ProdIdent");
                pid_ident.fields.insert(1, DynamicValue::Uint32(pid));
                let mut link_msg = DynamicQuasarMessage::new("ProdLink");
                link_msg.fields.insert(1, DynamicValue::Message(Box::new(pid_ident)));
                if let Some(q) = qty_opt {
                    link_msg.fields.insert(2, DynamicValue::Int32(q));
                }
                DynamicValue::Message(Box::new(link_msg))
            })
            .collect();
        off_attrs.fields.insert(18, DynamicValue::Repeated(link_msgs));
        let mut req = DynamicQuasarMessage::new("CreateOfferRequest");
        req.fields.insert(1, DynamicValue::Message(Box::new(off_attrs)));
        req
    };

    let dup_explicit_id = parse_offer_id(
        handlers["eve.store.admin.api.CreateOfferRequest"](
            &gm,
            &any,
            &mk_multi_link_offer_req("Dup 1+5", &[(trit_prod_id, Some(1)), (trit_prod_id, Some(5))]),
        )
        .unwrap(),
    );
    let dup_omitted_id = parse_offer_id(
        handlers["eve.store.admin.api.CreateOfferRequest"](
            &gm,
            &any,
            &mk_multi_link_offer_req("Dup 5+None", &[(trit_prod_id, Some(5)), (trit_prod_id, None)]),
        )
        .unwrap(),
    );
    db.with_snapshot(|s| {
        let cat = read_store_catalog(s);
        let o1 = cat.offers.iter().find(|o| o.id == dup_explicit_id).unwrap();
        let o2 = cat.offers.iter().find(|o| o.id == dup_omitted_id).unwrap();
        assert_eq!(o1.product_ids, vec![trit_prod_id]);
        assert_eq!(o1.product_quantities.get(&trit_prod_id).copied(), Some(6));
        assert_eq!(o2.product_ids, vec![trit_prod_id]);
        assert_eq!(o2.product_quantities.get(&trit_prod_id).copied(), Some(6));
    });
    assert_eq!(
        handlers["eve.store.admin.api.CreateOfferRequest"](
            &gm,
            &any,
            &mk_multi_link_offer_req(
                "Dup overflow",
                &[(trit_prod_id, Some(i32::MAX)), (trit_prod_id, Some(i32::MAX)), (trit_prod_id, Some(2))],
            ),
        )
        .unwrap_err()
        .0,
        STATUS_BAD_REQUEST
    );
    let mut buy_dup1 = DynamicQuasarMessage::new("PurchaseReq");
    buy_dup1.fields.insert(1, DynamicValue::Uint32(dup_explicit_id));
    assert!(handlers["eve_public.plex.vault.api.PurchaseRequest"](&player, &any, &buy_dup1).is_ok());
    let mut buy_dup2 = DynamicQuasarMessage::new("PurchaseReq");
    buy_dup2.fields.insert(1, DynamicValue::Uint32(dup_omitted_id));
    assert!(handlers["eve_public.plex.vault.api.PurchaseRequest"](&player, &any, &buy_dup2).is_ok());
    let qty_after_dups: i32 = db.with_snapshot(|s| {
        s.items.values().filter(|i| i.owner_id == cid && i.type_id == 34).map(|i| i.quantity).sum()
    });
    assert_eq!(qty_after_dups, 11 + 6 + 6);

    // 4. TokenRequest with > u32::MAX price_cents and quantity=2 preserves exact u64 receipt amount.
    let mut ord = DynamicQuasarMessage::new("Order");
    ord.fields.insert(1, DynamicValue::Uint32(off_10x));
    ord.fields.insert(2, DynamicValue::Int32(2));
    let mut tok_req = DynamicQuasarMessage::new("TokenPurchase");
    tok_req.fields.insert(1, DynamicValue::Message(Box::new(ord)));
    tok_req.fields.insert(2, DynamicValue::Uint32(91));
    assert!(handlers["eve_public.payment.purchase.api.TokenRequest"](&player, &any, &tok_req).is_ok());
    let expected_cents = (u64::from(u32::MAX) + 50) * 2;
    db.with_snapshot(|s| {
        assert!(
            s.quasar_commerce
                .payment_receipts
                .iter()
                .any(|r| r.user_id == uid && r.amount_in_cents == expected_cents),
            "expected u64 receipt {expected_cents} in {:?}",
            s.quasar_commerce.payment_receipts
        );
    });
}
