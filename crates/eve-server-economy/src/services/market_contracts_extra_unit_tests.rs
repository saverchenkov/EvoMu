//! Additional unit and mutation-killing tests for `market_contracts`.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::market_contracts::*;
use crate::services::market_trading::{load_market_order_meta, save_market_order_meta, MarketOrderMeta};
use eve_db::{
    corp_roles, ContractRecord, CorporationRecord, InventoryFlag, InventoryItemRecord, IskCents,
    MarketOrderRecord, TrainedSkillRecord, WalletJournalEntry,
};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

fn test_ctx() -> ServerContext {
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

fn jita_session(char_id: i64, corp_id: i64) -> SessionState {
    let mut s = SessionState::new(9201);
    s.user_id = Some(1);
    s.character_id = Some(char_id);
    s.corporation_id = Some(corp_id);
    s.station_id = Some(JITA_STATION_ID);
    s.solar_system_id = Some(30_000_142);
    s.region_id = Some(THE_FORGE_REGION_ID);
    s
}

#[test]
fn fee_math_boundary_levels_and_sig_figs_kill_mutants() {
    for valid in [0.01, 99.99, 100.0, 9999.0] {
        assert!(is_valid_4_sig_fig_price(valid));
    }
    for invalid in [100.01, 0.004, 1.005, f64::NEG_INFINITY] {
        assert!(!is_valid_4_sig_fig_price(invalid));
    }

    let gross = IskCents(100_000_00);
    for (lvl, expected) in [
        (0, 7_500_00), (1, 6_675_00), (2, 5_850_00),
        (3, 5_025_00), (4, 4_200_00), (5, 3_375_00), (6, 3_375_00),
    ] {
        assert_eq!(compute_sales_tax_cents(gross, lvl), IskCents(expected));
    }

    assert_eq!(
        compute_relist_fee_cents(IskCents::from_isk(5_000), IskCents::from_isk(10_000), -5, 0.03, 0),
        IskCents(10_000)
    );
    let p = IskCents::from_isk(10_000);
    assert_eq!(compute_relist_fee_cents(p, p, 100, 0.02, 0), IskCents::from_isk(10_000));
    assert_eq!(compute_relist_fee_cents(p, p, 100, 0.02, 3), IskCents::from_isk(6_400));
    assert_eq!(compute_relist_fee_cents(p, p, 100, 0.02, 5), IskCents::from_isk(4_000));
    assert_eq!(compute_relist_fee_cents(p, p, 100, 0.02, 6), IskCents::from_isk(4_000));
}

#[test]
fn sweep_expired_orders_filtered_owner_filter_stack_merge_and_exact_boundary() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let other_char = 90_000_002_i64;
    let corp_id = 98_700_001_i64;
    let now = ctx.now_unix();
    let one_day = 86_400_u64;

    ctx.db.with_mut_snapshot(|s| {
        s.market_orders.clear();
        let mut corp = { let mut __corp = CorporationRecord::default();
            __corp.corporation_id = corp_id;
            __corp.ceo_id = char_id;
            __corp.name = "Test Market Corp".into();
            __corp.ticker = "TMKC".into();
            __corp.set_division_balance(1, IskCents::from_isk(1_000_000));
            __corp };
        corp.set_division_balance(3, IskCents::from_isk(200_000));
        s.corporations.insert(corp_id, corp);

        s.items.retain(|_, i| !(i.owner_id == char_id && i.type_id == 34));
        s.items.insert(770_001, InventoryItemRecord {
            item_id: 770_001, type_id: 34, owner_id: char_id, location_id: JITA_STATION_ID,
            flag: InventoryFlag::Hangar, quantity: 500, singleton: false, version: 1, ..Default::default()
        });

        for (oid, owner, is_bid, price, vol_in, vol_rem, esc, issue_ts, ak) in [
            (880_001, char_id, false, 5, 300, 250, 0, now - one_day, None),
            (880_002, char_id, false, 5, 100, 100, 0, now - one_day + 1, None),
            (880_003, other_char, false, 5, 100, 100, 0, now - 2 * one_day, None),
            (880_004, corp_id, true, 10, 1_000, 1_000, 10_000, now - 2 * one_day, Some(1002)),
        ] {
            s.market_orders.insert(oid, MarketOrderRecord {
                order_id: oid, owner_id: owner, station_id: JITA_STATION_ID, region_id: THE_FORGE_REGION_ID,
                type_id: 34, is_bid, price: IskCents::from_isk(price), vol_entered: vol_in,
                vol_remaining: vol_rem, min_volume: 1, is_npc: false, escrow: IskCents::from_isk(esc),
            });
            save_market_order_meta(s, oid, MarketOrderMeta {
                range: 32_767, duration: 1, issue_unix: issue_ts, order_state: None,
                account_key: ak, final_vol_remaining: None, closed_unix: None,
            });
        }
    });

    let swept = ctx.db.with_mut_snapshot(|s| {
        sweep_expired_orders_filtered(s, now, Some((char_id, Some(corp_id))))
    });
    assert_eq!(swept.len(), 2);

    ctx.db.with_snapshot(|s| {
        let stack = &s.items[&770_001];
        assert_eq!((stack.quantity, stack.version), (750, 2));
        assert_eq!(s.market_orders[&880_002].vol_remaining, 100);
        assert_eq!(s.market_orders[&880_003].vol_remaining, 100);
        assert_eq!(s.corporations[&corp_id].division_balance(3), IskCents::from_isk(210_000));
    });

    sweep_and_notify_expired_for_char(&ctx, other_char);
    ctx.db.with_snapshot(|s| assert_eq!(s.market_orders[&880_003].vol_remaining, 0));
}

#[test]
fn market_proxy_corp_orders_history_and_remote_modify_validation() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let corp_id = 98_700_002_i64;
    let mut sess = jita_session(char_id, corp_id);
    let kw = HashMap::new();
    let now = ctx.now_unix();

    ctx.db.with_mut_snapshot(|s| {
        s.market_orders.clear();
        s.characters.get_mut(&char_id).unwrap().corporation_id = corp_id;
        s.characters.get_mut(&char_id).unwrap().balance = IskCents::from_isk(50_000_000);
        let mut corp = { let mut __corp = CorporationRecord::default();
            __corp.corporation_id = corp_id;
            __corp.ceo_id = char_id;
            __corp.name = "Modify Corp".into();
            __corp.ticker = "MODC".into();
            __corp.set_division_balance(1, IskCents::from_isk(10_000_000));
            __corp };
        corp.set_division_balance(2, IskCents::from_isk(5_000_000));
        corp.member_roles.insert(char_id, corp_roles::ROLE_TRADER);
        s.corporations.insert(corp_id, corp);

        for (oid, price_isk) in [(890_001, 20), (890_002, 12), (890_003, 18)] {
            s.market_orders.insert(oid, MarketOrderRecord {
                order_id: oid, owner_id: char_id, station_id: JITA_STATION_ID, region_id: THE_FORGE_REGION_ID,
                type_id: 34, is_bid: false, price: IskCents::from_isk(price_isk), vol_entered: 100,
                vol_remaining: 100, min_volume: 1, is_npc: false, escrow: IskCents(0),
            });
            save_market_order_meta(s, oid, MarketOrderMeta {
                range: 32_767, duration: 90, issue_unix: now.saturating_sub(600),
                order_state: None, account_key: None, final_vol_remaining: None, closed_unix: None,
            });
        }

        s.market_orders.insert(890_010, MarketOrderRecord {
            order_id: 890_010, owner_id: corp_id, station_id: JITA_STATION_ID, region_id: THE_FORGE_REGION_ID,
            type_id: 35, is_bid: true, price: IskCents::from_isk(100), vol_entered: 100,
            vol_remaining: 100, min_volume: 1, is_npc: false, escrow: IskCents::from_isk(5_000),
        });
        save_market_order_meta(s, 890_010, MarketOrderMeta {
            range: 5, duration: 90, issue_unix: now.saturating_sub(600),
            order_state: None, account_key: Some(1001), final_vol_remaining: None, closed_unix: None,
        });

        for (oid, closed_ago) in [
            (890_020, 100 * 86_400), (890_021, 10 * 86_400),
            (890_022, 5 * 86_400), (890_023, 2 * 86_400),
        ] {
            s.market_orders.insert(oid, MarketOrderRecord {
                order_id: oid, owner_id: char_id, station_id: JITA_STATION_ID, region_id: THE_FORGE_REGION_ID,
                type_id: 34, is_bid: true, price: IskCents::from_isk(10), vol_entered: 50,
                vol_remaining: 0, min_volume: 1, is_npc: false, escrow: IskCents(0),
            });
            save_market_order_meta(s, oid, MarketOrderMeta {
                range: -1, duration: 30, issue_unix: now.saturating_sub(closed_ago + 86_400),
                order_state: None, account_key: None, final_vol_remaining: Some(10),
                closed_unix: Some(now.saturating_sub(closed_ago)),
            });
        }
        for (eid, etype, reason) in [
            (901, "MarketOrderCancelRefund", "Refund for order 890021"),
            (902, "MarketOrderExpireRefund", "Refund for order 890022"),
        ] {
            s.wallet_journal.push(WalletJournalEntry {
                entry_id: eid, character_id: char_id, entry_type: etype.into(),
                amount: IskCents::from_isk(100), balance_after: IskCents::from_isk(1_000), reason: reason.into(),
            });
        }
    });

    assert!(handle(&ctx, &mut sess, "marketProxy", "GetSystemAsks", &[], &kw).unwrap().unwrap().is_cindexed_rowset());
    assert_eq!(handle(&ctx, &mut sess, "marketProxy", "GetCorporationOrders", &[], &kw).unwrap().unwrap().row_count(), Some(1));
    assert_eq!(handle(&ctx, &mut sess, "marketProxy", "GetMarketOrderHistory", &[], &kw).unwrap().unwrap().row_count(), Some(3));

    let mod_res = handle(&ctx, &mut sess, "marketProxy", "ModifyCharOrder", &[PyRep::Integer(890_010), PyRep::Real(80.0)], &kw).unwrap().unwrap();
    assert_eq!(mod_res.dict_get("newPrice").and_then(PyRep::as_f64), Some(80.0));
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.market_orders[&890_010].price, IskCents::from_isk(80));
        assert_eq!(s.market_orders[&890_010].escrow, IskCents::from_isk(4_000));
    });

    ctx.db.with_mut_snapshot(|s| {
        let mut m = load_market_order_meta(s, &s.market_orders[&890_010], now);
        m.issue_unix = now.saturating_sub(600);
        save_market_order_meta(s, 890_010, m);
    });
    sess.station_id = Some(60_000_001);
    sess.solar_system_id = Some(30_000_144);

    assert_eq!(
        handle(&ctx, &mut sess, "marketProxy", "ModifyCharOrder", &[PyRep::Integer(890_010), PyRep::Real(85.0)], &kw)
            .unwrap().unwrap_err().code,
        "DaytradingSkillRequired"
    );

    ctx.db.with_mut_snapshot(|s| {
        s.skills.entry(char_id).or_default().insert(16595, TrainedSkillRecord { type_id: 16595, level: 2, skill_points: 1_415.0 });
    });
    let kw_range = HashMap::from([("newRange".to_string(), PyRep::Integer(5))]);
    assert_eq!(
        handle(&ctx, &mut sess, "marketProxy", "ModifyCharOrder", &[PyRep::Integer(890_010), PyRep::Real(85.0)], &kw_range)
            .unwrap().unwrap_err().code,
        "VisibilitySkillRequired"
    );

    ctx.db.with_mut_snapshot(|s| {
        s.skills.entry(char_id).or_default().insert(3447, TrainedSkillRecord { type_id: 3447, level: 3, skill_points: 8_000.0 });
    });
    let rem_ok = handle(&ctx, &mut sess, "marketProxy", "ModifyCharOrder", &[PyRep::Integer(890_010), PyRep::Real(85.0)], &kw_range).unwrap().unwrap();
    assert_eq!(rem_ok.dict_get("range").and_then(PyRep::as_i64), Some(5));
}

#[test]
fn plex_sell_order_and_contract_proxy_escrow_and_lookup_branches() {
    let ctx = test_ctx();
    let seller_id = 90_000_001_i64;
    let rich_buyer = 90_000_002_i64;
    let broke_buyer = 90_000_003_i64;
    let buyer_corp = 98_700_010_i64;
    let mut sess = jita_session(seller_id, buyer_corp);
    let kw = HashMap::new();
    let now = ctx.now_unix();

    ctx.db.with_mut_snapshot(|s| {
        s.market_orders.retain(|_, o| o.type_id != PLEX_TYPE_ID);
        let cur_plex = s.plex_vault_balance(seller_id);
        let _ = s.adjust_plex_vault(seller_id, -cur_plex);
        s.characters.get_mut(&seller_id).unwrap().balance = IskCents::from_isk(100_000_000);

        let base_char = s.characters[&seller_id].clone();
        for (cid, uid, bal) in [(rich_buyer, 102, 50_000_000), (broke_buyer, 103, 0)] {
            let mut ch = base_char.clone();
            ch.character_id = cid;
            ch.user_id = uid;
            ch.balance = IskCents::from_isk(bal);
            s.characters.insert(cid, ch);
        }

        let mut corp = { let mut __corp = CorporationRecord::default();
            __corp.corporation_id = buyer_corp;
            __corp.ceo_id = rich_buyer;
            __corp.name = "PLEX Buyer Corp".into();
            __corp.ticker = "PLBC".into();
            __corp.set_division_balance(1, IskCents::from_isk(30_000_000));
            __corp };
        corp.set_division_balance(2, IskCents::from_isk(30_000_000));
        s.corporations.insert(buyer_corp, corp);

        for (iid, tid, owner, loc, flag, qty, sing) in [
            (795_001, PLEX_TYPE_ID, seller_id, JITA_STATION_ID, InventoryFlag::Hangar, 10, false),
            (910_001, 3293, seller_id, JITA_STATION_ID, InventoryFlag::Locked, 1, true),
            (910_002, 34, seller_id, 910_001, InventoryFlag::Cargo, 42, false),
            (910_003, 34, buyer_corp, JITA_STATION_ID, InventoryFlag::Locked, 500, false),
        ] {
            s.items.insert(iid, InventoryItemRecord {
                item_id: iid, type_id: tid, owner_id: owner, location_id: loc,
                flag, quantity: qty, singleton: sing, version: 1, ..Default::default()
            });
        }

        for (oid, owner, price, esc, ak) in [
            (895_001, broke_buyer, 5_200_000, 1_000_000, None),
            (895_002, buyer_corp, 5_100_000, 2_200_000, Some(1001)),
            (895_003, rich_buyer, 5_000_000, 2_000_000, None),
        ] {
            s.market_orders.insert(oid, MarketOrderRecord {
                order_id: oid, owner_id: owner, station_id: JITA_STATION_ID, region_id: THE_FORGE_REGION_ID,
                type_id: PLEX_TYPE_ID, is_bid: true, price: IskCents::from_isk(price), vol_entered: 2,
                vol_remaining: 2, min_volume: 1, is_npc: false, escrow: IskCents::from_isk(esc),
            });
            if ak.is_some() {
                save_market_order_meta(s, oid, MarketOrderMeta {
                    range: 32_767, duration: 90, issue_unix: now - 60, order_state: None,
                    account_key: ak, final_vol_remaining: None, closed_unix: None,
                });
            }
        }

        s.contracts.clear();
        s.contracts.insert(920_001, ContractRecord {
            contract_id: 920_001, issuer_id: seller_id, issuer_corp_id: buyer_corp,
            start_station_id: JITA_STATION_ID, end_station_id: JITA_STATION_ID,
            contract_type: "Auction".into(), status: "Outstanding".into(), for_corp: true,
            expiration_unix: now.saturating_sub(3_600), price: IskCents::from_isk(1_000_000),
            item_ids: vec![910_003], ..Default::default()
        });
        s.contracts.insert(920_002, ContractRecord {
            contract_id: 920_002, issuer_id: seller_id, issuer_corp_id: buyer_corp,
            acceptor_id: Some(seller_id), start_station_id: JITA_STATION_ID, end_station_id: JITA_STATION_ID,
            contract_type: "Courier".into(), status: "InProgress".into(), expiration_unix: now + 86_400,
            reward: IskCents::from_isk(250_000), collateral: IskCents::from_isk(800_000),
            item_ids: vec![910_002], ..Default::default()
        });
    });

    let kv = HashMap::from([
        ("price".to_string(), PyRep::Real(5_000_000.0)),
        ("quantity".to_string(), PyRep::Integer(5)),
        ("duration".to_string(), PyRep::Integer(14)),
    ]);
    let res = handle(&ctx, &mut sess, "marketProxy", "PlacePlexSellOrder", &[PyRep::KeyVal(kv)], &kw).unwrap().unwrap();
    let rest_oid = res.dict_get("orderID").and_then(PyRep::as_i64).unwrap();

    ctx.db.with_snapshot(|s| {
        assert_eq!(s.items[&795_001].quantity, 5);
        assert_eq!(s.market_orders[&895_001].vol_remaining, 0);
        assert_eq!(s.characters[&broke_buyer].balance, IskCents::from_isk(1_000_000));
        assert_eq!(s.corporations[&buyer_corp].division_balance(2), IskCents::from_isk(22_000_000));
        assert_eq!(s.characters[&rich_buyer].balance, IskCents::from_isk(42_000_000));
        assert_eq!(s.market_orders[&rest_oid].vol_remaining, 1);
    });

    for m in ["GetPlexNewPriceHistory", "GetPlexOldPriceHistory"] {
        assert!(handle(&ctx, &mut sess, "marketProxy", m, &[], &kw).unwrap().is_ok());
    }

    assert_eq!(handle(&ctx, &mut sess, "contractProxy", "FinishAuction", &[PyRep::Integer(920_001)], &kw).unwrap().unwrap(), PyRep::Bool(true));
    for lookup_id in [920_002_i64, 910_002, 910_001] {
        let found = handle(&ctx, &mut sess, "contractProxy", "GetCourierContractFromItemID", &[PyRep::Integer(lookup_id)], &kw).unwrap().unwrap();
        assert_eq!(found.dict_get("contractID").and_then(PyRep::as_i64), Some(920_002));
    }
    let escrow = handle(&ctx, &mut sess, "contractProxy", "GetMyContractEscrow", &[], &kw).unwrap().unwrap();
    assert_eq!(escrow.dict_get("iskEscrow").and_then(PyRep::as_f64), Some(1_050_000.0));
}

#[test]
fn sweep_expired_order_notifications_and_handle_edge_mutants() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let other_char = 90_000_002_i64;
    let corp_id = 98_700_020_i64;
    let mut sess = jita_session(char_id, corp_id);
    let kw = HashMap::new();
    let now = ctx.now_unix();

    ctx.db.provision_gm_account("mkt_edge_p", "pw", char_id, "MktEdge");
    let uid = ctx.db.with_snapshot(|s| s.characters.get(&char_id).map(|c| c.user_id).unwrap_or(1));
    let _ = ctx.db.acquire_online_lock(uid, sess.session_id, Some(char_id), true, now);

    // 1. sweep_expired_orders_and_notify returns 0 when nothing expired
    ctx.db.with_mut_snapshot(|s| s.market_orders.clear());
    assert_eq!(sweep_expired_orders_and_notify(&ctx, now), 0);

    // 2. Seed rich mix of expired orders to verify exact return count and every OnAccountChange / OnItemChange / OnMarketItemReceived branch
    ctx.db.with_mut_snapshot(|s| {
        s.characters.get_mut(&char_id).unwrap().corporation_id = corp_id;
        s.characters.get_mut(&char_id).unwrap().balance = IskCents::from_isk(100_000);
        let mut corp = CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.ceo_id = char_id;
        corp.name = "Notify Corp".into();
        corp.ticker = "NCRP".into();
        corp.set_division_balance(1, IskCents::from_isk(500_000));
        corp.set_division_balance(3, IskCents::from_isk(700_000));
        corp.member_roles.insert(char_id, corp_roles::ROLE_TRADER);
        s.corporations.insert(corp_id, corp);

        // Clear demo items for char_id/corp_id so returned stacks match exact fixture expectations
        s.items.retain(|_, it| it.owner_id != char_id && it.owner_id != corp_id);
        // Decoys that must NOT match returned item stack lookup in emit_expired_order_notifications
        s.items.insert(930_001, InventoryItemRecord {
            item_id: 930_001, type_id: 34, owner_id: char_id, location_id: JITA_STATION_ID,
            flag: InventoryFlag::Cargo, quantity: 999, singleton: false, version: 1, ..Default::default()
        });
        s.items.insert(930_002, InventoryItemRecord {
            item_id: 930_002, type_id: 34, owner_id: char_id, location_id: JITA_STATION_ID,
            flag: InventoryFlag::Hangar, quantity: 998, singleton: true, version: 1, ..Default::default()
        });
        // Existing stack of 20 Tritanium for char_id in Hangar -> after +5 return becomes 25 (> ret_qty branch -> col 9 = 20)
        s.items.insert(930_003, InventoryItemRecord {
            item_id: 930_003, type_id: 34, owner_id: char_id, location_id: JITA_STATION_ID,
            flag: InventoryFlag::Hangar, quantity: 20, singleton: false, version: 1, ..Default::default()
        });

        let expired_specs: &[(i64, i64, bool, u32, i64, i32, i64, Option<u16>)] = &[
            // (oid, owner, is_bid, tid, price_cents, vol_rem, esc_cents, acct_key)
            // Personal bid with price > 0 & vol_rem > 0 -> OnAccountChange cash
            (940_001, char_id, true, 34, 10_00, 10, 100_00, None),
            // Corp bid with account_key=1002 (div 3) -> OnAccountChange cash3 for corp_id
            (940_002, corp_id, true, 34, 20_00, 5, 100_00, Some(1002)),
            // Zero-price bid -> NO OnAccountChange (`o.price.0 > 0`)
            (940_003, char_id, true, 35, 0, 5, 0, None),
            // Personal sell order on type 34 (merges into 930_003: 20 + 5 = 25 > 5 -> change col 9 = 20)
            (940_004, char_id, false, 34, 5_00, 5, 0, None),
            // Personal sell order on type 36 (NO existing stack -> creates 8 -> rec.quantity == ret_qty -> change col 3 = 0)
            (940_005, char_id, false, 36, 5_00, 8, 0, None),
            // Corp sell order on type 37 -> target_flag = Deliveries -> change col 3 = 0
            (940_006, corp_id, false, 37, 5_00, 4, 0, Some(1000)),
            // Personal PLEX sell order -> skips OnItemChange for `!is_corp && type_id == PLEX_TYPE_ID`, still sends OnMarketItemReceived
            (940_007, char_id, false, PLEX_TYPE_ID, 5_000_000_00, 2, 0, None),
        ];
        for &(oid, owner, is_bid, tid, price_cents, vol_rem, esc_cents, ak) in expired_specs {
            s.market_orders.insert(oid, MarketOrderRecord {
                order_id: oid, owner_id: owner, station_id: JITA_STATION_ID, region_id: THE_FORGE_REGION_ID,
                type_id: tid, is_bid, price: IskCents(price_cents), vol_entered: vol_rem,
                vol_remaining: vol_rem, min_volume: 1, is_npc: false, escrow: IskCents(esc_cents),
            });
            save_market_order_meta(s, oid, MarketOrderMeta {
                range: 32_767, duration: 1, issue_unix: now.saturating_sub(2 * 86_400),
                order_state: None, account_key: ak, final_vol_remaining: None, closed_unix: None,
            });
        }
        // Zero-price test bypasses other_char; add corp PLEX sell order (is_corp && PLEX) so `!is_corp` negation mutant fails
        s.market_orders.insert(940_008, MarketOrderRecord {
            order_id: 940_008, owner_id: corp_id, station_id: JITA_STATION_ID, region_id: THE_FORGE_REGION_ID,
            type_id: PLEX_TYPE_ID, is_bid: false, price: IskCents::from_isk(5_000_000), vol_entered: 3,
            vol_remaining: 3, min_volume: 1, is_npc: false, escrow: IskCents(0),
        });
        save_market_order_meta(s, 940_008, MarketOrderMeta {
            range: 32_767, duration: 1, issue_unix: now.saturating_sub(2 * 86_400),
            order_state: None, account_key: Some(1000), final_vol_remaining: None, closed_unix: None,
        });
    });

    let _ = ctx.drain_notifications_for_char(char_id);
    let swept_cnt = sweep_expired_orders_and_notify(&ctx, now);
    assert_eq!(swept_cnt, 8);
    assert_eq!(sweep_expired_orders_and_notify(&ctx, now), 0);

    let notifs = ctx.drain_notifications_for_char(char_id);
    // Personal bid (cash) + Corp bid div 3 (cash3) + Personal PLEX sell return (plex, via
    // PlexAccountChangeHook). V24.02 client OnAccountChange handlers safely ignore "plex"
    // (walletSvc/lpStore/securityOffice filter to cash..cash7; accountSvc resets tx cache;
    // industrySvc gets None from get_accounting_key_for_name and skips it) and read PLEX via
    // Quasar BalanceChangedNotice (#931 follow-up). Exact len=3 ensures zero-price bid is silent.
    let acct_keys: Vec<(i64, String)> = notifs
        .iter()
        .filter(|n| n.event == "OnAccountChange")
        .filter_map(|n| Some((n.args.get(1)?.as_i64()?, n.args.first()?.as_str()?.to_string())))
        .collect();
    assert!(acct_keys.contains(&(char_id, "cash".to_string())), "got {acct_keys:?}");
    assert!(acct_keys.contains(&(corp_id, "cash3".to_string())), "got {acct_keys:?}");
    assert!(acct_keys.contains(&(char_id, "plex".to_string())), "got {acct_keys:?}");
    assert_eq!(acct_keys.len(), 3, "zero-price bid must not emit OnAccountChange: {acct_keys:?}");

    // OnMarketItemReceived emitted for all 5 sell orders (940_004..=940_008)
    let mkt_recv_oids: Vec<i64> = notifs
        .iter()
        .filter(|n| n.event == "OnMarketItemReceived")
        .filter_map(|n| n.args.first()?.as_i64())
        .collect();
    for expected_oid in [940_004_i64, 940_005, 940_006, 940_007, 940_008] {
        assert!(mkt_recv_oids.contains(&expected_oid), "missing {expected_oid}");
    }

    // OnItemChange emitted for Tritanium (type 34, merge diff col 9 = 20), Mexallon (type 36, new diff col 3 = 0),
    // Isogen corp deliveries (type 37, col 3 = 0), Corp PLEX (type 44992), and NOT personal PLEX
    let item_changes: Vec<(u32, i64, Vec<(i64, i64)>)> = notifs
        .iter()
        .filter(|n| n.event == "OnItemChange")
        .filter_map(|n| {
            let (tid, owner) = match &n.args[0] {
                PyRep::DBRow { columns, .. } => {
                    let tid = columns.iter().find(|(k, _)| k == "typeID")?.1.as_i64()? as u32;
                    let own = columns.iter().find(|(k, _)| k == "ownerID")?.1.as_i64()?;
                    (tid, own)
                }
                _ => return None,
            };
            let cols = match &n.args[1] {
                PyRep::Dict(entries) => entries
                    .iter()
                    .filter_map(|(k, v)| Some((k.as_i64()?, v.as_i64()?)))
                    .collect(),
                _ => return None,
            };
            Some((tid, owner, cols))
        })
        .collect();
    assert!(item_changes.contains(&(34, char_id, vec![(9, 20)])), "{item_changes:?}");
    assert!(item_changes.contains(&(36, char_id, vec![(3, 0)])), "{item_changes:?}");
    assert!(item_changes.contains(&(37, corp_id, vec![(3, 0)])), "{item_changes:?}");
    assert!(item_changes.contains(&(PLEX_TYPE_ID, corp_id, vec![(3, 0)])), "{item_changes:?}");
    assert!(!item_changes.iter().any(|(tid, own, _)| *tid == PLEX_TYPE_ID && *own == char_id));

    // Also test emit_expired_order_notifications directly with zero-remaining sell order & final_vol_remaining == 0 bid
    ctx.db.with_mut_snapshot(|s| {
        s.market_orders.insert(940_020, MarketOrderRecord {
            order_id: 940_020, owner_id: char_id, station_id: JITA_STATION_ID, region_id: THE_FORGE_REGION_ID,
            type_id: 34, is_bid: true, price: IskCents::from_isk(100), vol_entered: 10, vol_remaining: 0,
            min_volume: 1, is_npc: false, escrow: IskCents(0),
        });
        save_market_order_meta(s, 940_020, MarketOrderMeta {
            range: 32_767, duration: 1, issue_unix: now - 100, order_state: Some(4),
            account_key: None, final_vol_remaining: Some(0), closed_unix: Some(now),
        });
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    emit_expired_order_notifications(&ctx, &[(940_020, char_id, true, 34, JITA_STATION_ID)]);
    let dir_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(!dir_notifs.iter().any(|n| n.event == "OnAccountChange"));
    assert!(dir_notifs.iter().any(|n| n.event == "OnOwnOrdersChanged"));

    // 3. `handle` unknown service -> None; PlacePlexSellOrder KeyVal price Integer / non-finite / bad quantity guards;
    //    ModifyPlexCharOrder non-PLEX rejection & success; GetItemsInContainer; GetCourierContractFromItemID None.
    assert!(handle(&ctx, &mut sess, "nonexistent_svc", "Ping", &[], &kw).is_none());

    let kv_nan = PyRep::KeyVal(HashMap::from([
        ("price".into(), PyRep::Real(f64::NAN)),
        ("quantity".into(), PyRep::Integer(1)),
    ]));
    assert_eq!(
        handle(&ctx, &mut sess, "marketProxy", "PlacePlexSellOrder", &[kv_nan], &kw)
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidMarketOrder"
    );
    let kv_bad_qty = PyRep::KeyVal(HashMap::from([
        ("price".into(), PyRep::Integer(5_000_000)),
        ("quantity".into(), PyRep::String("bad".into())),
    ]));
    assert_eq!(
        handle(&ctx, &mut sess, "marketProxy", "PlacePlexSellOrder", &[kv_bad_qty], &kw)
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidMarketOrder"
    );
    ctx.db.with_mut_snapshot(|s| {
        s.characters.get_mut(&char_id).unwrap().balance = IskCents::from_isk(1_000_000);
        s.items.insert(930_100, InventoryItemRecord {
            item_id: 930_100, type_id: PLEX_TYPE_ID, owner_id: char_id, location_id: JITA_STATION_ID,
            flag: InventoryFlag::Hangar, quantity: 5, singleton: false, version: 1, ..Default::default()
        });
    });
    let kv_int_ok = PyRep::KeyVal(HashMap::from([
        ("price".into(), PyRep::Integer(6_000_000)),
        ("quantity".into(), PyRep::Integer(2)),
    ]));
    let plex_order_rep = handle(&ctx, &mut sess, "marketProxy", "PlacePlexSellOrder", &[kv_int_ok], &kw)
        .unwrap()
        .unwrap();
    let plex_oid = plex_order_rep.dict_get("orderID").and_then(PyRep::as_i64).unwrap();
    // ModifyPlexCharOrder succeeds on PLEX order once past cooldown, rejects non-PLEX order
    ctx.db.with_mut_snapshot(|s| {
        let mut m = load_market_order_meta(s, &s.market_orders[&plex_oid], now);
        m.issue_unix = now.saturating_sub(600);
        save_market_order_meta(s, plex_oid, m);
        s.market_orders.insert(940_050, MarketOrderRecord {
            order_id: 940_050, owner_id: char_id, station_id: JITA_STATION_ID, region_id: THE_FORGE_REGION_ID,
            type_id: 34, is_bid: false, price: IskCents::from_isk(10), vol_entered: 5, vol_remaining: 5,
            min_volume: 1, is_npc: false, escrow: IskCents(0),
        });
        save_market_order_meta(s, 940_050, MarketOrderMeta {
            range: 32_767, duration: 90, issue_unix: now.saturating_sub(600),
            order_state: None, account_key: None, final_vol_remaining: None, closed_unix: None,
        });
    });
    assert_eq!(
        handle(&ctx, &mut sess, "marketProxy", "ModifyPlexCharOrder", &[PyRep::Integer(940_050), PyRep::Real(12.0)], &kw)
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidPlexOrder"
    );
    assert!(
        handle(&ctx, &mut sess, "marketProxy", "ModifyPlexCharOrder", &[PyRep::Integer(plex_oid), PyRep::Real(5_900_000.0)], &kw)
            .unwrap()
            .is_ok()
    );

    // GetItemsInContainer returns owned/corp items in container_id (arg 0 and arg 1) and ignores foreign items
    ctx.db.with_mut_snapshot(|s| {
        s.items.insert(930_201, InventoryItemRecord {
            item_id: 930_201, type_id: 34, owner_id: char_id, location_id: 955_000,
            flag: InventoryFlag::Cargo, quantity: 42, singleton: false, ..Default::default()
        });
        s.items.insert(930_202, InventoryItemRecord {
            item_id: 930_202, type_id: 35, owner_id: other_char, location_id: 955_000,
            flag: InventoryFlag::Cargo, quantity: 99, singleton: false, ..Default::default()
        });
    });
    // Shifted 1-arg shape is rejected (AUTHZ-139); canonical (locationID, containerID) works and ignores foreign items.
    assert!(
        handle(&ctx, &mut sess, "contractProxy", "GetItemsInContainer", &[PyRep::Integer(955_000)], &kw)
            .unwrap()
            .is_err()
    );
    let in_cont1 = handle(
        &ctx,
        &mut sess,
        "contractProxy",
        "GetItemsInContainer",
        &[PyRep::Integer(char_id), PyRep::Integer(955_000)],
        &kw,
    )
    .unwrap()
    .unwrap();
    match &in_cont1 {
        PyRep::List(rows) => {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].dict_get("itemID").and_then(PyRep::as_i64), Some(930_201));
        }
        other => panic!("expected List, got {other:?}"),
    }

    // Unknown courier item -> PyRep::None
    assert_eq!(
        handle(&ctx, &mut sess, "contractProxy", "GetCourierContractFromItemID", &[PyRep::Integer(888_777)], &kw)
            .unwrap()
            .unwrap(),
        PyRep::None
    );
}

fn drain_balance_changed_notices(
    rx: &mut tokio::sync::mpsc::Receiver<eve_proto::quasar::EvePublicNotice>,
) -> Vec<eve_proto::quasar::EvePublicNotice> {
    let mut out = Vec::new();
    while let Ok(notice) = rx.try_recv() {
        if notice
            .payload
            .as_ref()
            .is_some_and(|p| p.type_url.ends_with("BalanceChangedNotice"))
        {
            out.push(notice);
        }
    }
    out
}

fn decode_balance_changed_notice_cents(
    notice: &eve_proto::quasar::EvePublicNotice,
) -> (i64, i64) {
    use eve_proto::quasar::{decode_zigzag64, WireMessage};

    let payload = notice.payload.as_ref().expect("BalanceChangedNotice payload");
    assert!(
        payload.type_url.ends_with("BalanceChangedNotice"),
        "expected BalanceChangedNotice, got {}",
        payload.type_url
    );
    let notice_wm = WireMessage::decode(&payload.value).expect("decode BalanceChangedNotice");
    let attr_bytes = notice_wm
        .fields
        .iter()
        .find(|f| f.field_number == 2)
        .and_then(|f| f.value.as_bytes())
        .expect("BalanceChangedNotice.attributes");
    let attr_wm = WireMessage::decode(attr_bytes).expect("decode Attributes");
    let amt_bytes = attr_wm
        .fields
        .iter()
        .find(|f| f.field_number == 2)
        .and_then(|f| f.value.as_bytes())
        .expect("Attributes.amount_transferred");
    let amt_wm = WireMessage::decode(amt_bytes).expect("decode amount_transferred");
    let amt_cents = decode_zigzag64(amt_wm.fields[0].value.as_varint().expect("amount_cents"));
    let bal_bytes = attr_wm
        .fields
        .iter()
        .find(|f| f.field_number == 3)
        .and_then(|f| f.value.as_bytes())
        .expect("Attributes.resulting_balance");
    let bal_wm = WireMessage::decode(bal_bytes).expect("decode resulting_balance");
    let bal_cents = decode_zigzag64(bal_wm.fields[0].value.as_varint().expect("balance_cents"));
    (amt_cents, bal_cents)
}

fn parse_item_change_notifications(
    notifs: &[crate::router::cache_notifications::PendingMachoNotification],
) -> Vec<(i64, u32, i64, i64, i64, Vec<(i64, i64)>)> {
    notifs
        .iter()
        .filter(|n| n.event == "OnItemChange")
        .filter_map(|n| {
            let row = n.args.first()?;
            let iid = row.dbrow_get("itemID")?.as_i64()?;
            let tid = row.dbrow_get("typeID")?.as_i64()? as u32;
            let loc = row.dbrow_get("locationID")?.as_i64()?;
            let flag = row.dbrow_get("flagID")?.as_i64()?;
            let qty = row.dbrow_get("quantity")?.as_i64()?;
            let PyRep::Dict(entries) = n.args.get(1)? else {
                return None;
            };
            let cols = entries
                .iter()
                .filter_map(|(k, v)| Some((k.as_i64()?, v.as_i64()?)))
                .collect();
            Some((iid, tid, loc, flag, qty, cols))
        })
        .collect()
}

#[test]
fn issue_1630_place_plex_sell_order_prefers_hangar_over_vault_and_emits_item_change() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let buyer_id = 90_000_002_i64;
    let corp_id = ctx.db.with_snapshot(|s| s.characters[&char_id].corporation_id);
    let mut sess = jita_session(char_id, corp_id);
    let kw = HashMap::new();
    let now = ctx.now_unix();

    let uid = ctx.db.with_mut_snapshot(|s| {
        s.market_orders.clear();
        s.items.retain(|_, i| i.type_id != PLEX_TYPE_ID);
        s.quasar_commerce.plex_tx_logs.clear();

        let cur = s.plex_vault_balance(char_id);
        let _ = s.adjust_plex_vault(char_id, 50_000 - cur);
        if let Some(ch) = s.characters.get_mut(&char_id) {
            ch.balance = IskCents::from_isk(1_000_000_000);
        }

        let mut buyer = s.characters[&char_id].clone();
        buyer.character_id = buyer_id;
        buyer.user_id = 2;
        buyer.balance = IskCents::from_isk(500_000_000);
        s.characters.insert(buyer_id, buyer);

        s.market_orders.insert(
            961_001,
            MarketOrderRecord {
                order_id: 961_001,
                owner_id: buyer_id,
                station_id: JITA_STATION_ID,
                region_id: THE_FORGE_REGION_ID,
                type_id: PLEX_TYPE_ID,
                is_bid: true,
                price: IskCents::from_isk(4_700_000),
                vol_entered: 100,
                vol_remaining: 100,
                min_volume: 1,
                is_npc: false,
                escrow: IskCents::from_isk(470_000_000),
            },
        );
        save_market_order_meta(
            s,
            961_001,
            MarketOrderMeta {
                range: 32_767,
                duration: 90,
                issue_unix: now,
                order_state: None,
                account_key: None,
                final_vol_remaining: None,
                closed_unix: None,
            },
        );

        s.characters[&char_id].user_id
    });
    ctx.db
        .acquire_online_lock(uid, sess.session_id, Some(char_id), true, now)
        .expect("online lock");
    let mut notice_rx = ctx.quasar_gateway.subscribe_session(&sess, vec![], now);

    // 1. Live V24 reproduction: WithdrawPlexFromVault(100, Jita, 'VaultToMarket', 4) -> PlacePlexSellOrder(100)
    //    while remaining Vault (49_900) >= sell quantity (100).
    crate::services::wallet_ledger::handle(
        &ctx,
        &mut sess,
        "invbroker",
        "WithdrawPlexFromVault",
        &[
            PyRep::Integer(100),
            PyRep::Integer(JITA_STATION_ID),
            PyRep::String("VaultToMarket".into()),
            PyRep::Integer(4),
        ],
        &kw,
    )
    .unwrap()
    .expect("WithdrawPlexFromVault 100");
    let hid_full = ctx.db.with_snapshot(|s| {
        assert_eq!(s.plex_vault_balance(char_id), 49_900);
        assert_eq!(s.quasar_commerce.plex_tx_logs.len(), 1);
        s.items
            .values()
            .find(|i| {
                i.owner_id == char_id
                    && i.location_id == JITA_STATION_ID
                    && i.flag == InventoryFlag::Hangar
                    && i.type_id == PLEX_TYPE_ID
            })
            .expect("withdrawn hangar PLEX stack")
            .item_id
    });
    let _ = ctx.drain_notifications_for_char(char_id);

    let full_res = handle(
        &ctx,
        &mut sess,
        "marketProxy",
        "PlacePlexSellOrder",
        &[PyRep::Real(4_700_000.0), PyRep::Integer(100), PyRep::Integer(90)],
        &kw,
    )
    .unwrap()
    .expect("PlacePlexSellOrder consuming full hangar stack");
    assert_eq!(full_res.dict_get("filledImmediately"), Some(&PyRep::Bool(true)));
    assert_eq!(
        full_res.dict_get("plexRemainingVault"),
        Some(&PyRep::Integer(49_900))
    );
    ctx.db.with_snapshot(|s| {
        assert_eq!(
            s.plex_vault_balance(char_id),
            49_900,
            "Vault must NOT be double-deducted when hangar PLEX covers the order"
        );
        assert!(
            !s.items.contains_key(&hid_full),
            "Withdrawn hangar PLEX stack must be consumed (no orphaned stack)"
        );
        assert_eq!(
            s.quasar_commerce.plex_tx_logs.len(),
            1,
            "Hangar sale must not log an extra Vault debit"
        );
    });
    assert!(
        drain_balance_changed_notices(&mut notice_rx).is_empty(),
        "Hangar PLEX sale must not emit BalanceChangedNotice"
    );
    let full_item_notifs = parse_item_change_notifications(&ctx.drain_notifications_for_char(char_id));
    assert_eq!(full_item_notifs.len(), 1, "expected 1 OnItemChange tombstone: {full_item_notifs:?}");
    assert_eq!(full_item_notifs[0].0, hid_full);
    assert_eq!(full_item_notifs[0].1, PLEX_TYPE_ID);
    assert_eq!(full_item_notifs[0].2, 6, "full consume must emit locJunkyard=6 tombstone");
    assert_eq!(full_item_notifs[0].3, 0);
    assert_eq!(full_item_notifs[0].4, 0);
    assert!(full_item_notifs[0].5.contains(&(3, JITA_STATION_ID)));
    assert!(full_item_notifs[0].5.contains(&(4, InventoryFlag::Hangar as i64)));
    assert!(full_item_notifs[0].5.contains(&(9, 100)));

    // 2. Partial hangar consumption: Withdraw 150 -> PlacePlexSellOrder(50) leaves 100 in hangar,
    //    Vault stays 49_750, and OnItemChange reports ixStackSize(9) = 150.
    crate::services::wallet_ledger::handle(
        &ctx,
        &mut sess,
        "invbroker",
        "WithdrawPlexFromVault",
        &[
            PyRep::Integer(150),
            PyRep::Integer(JITA_STATION_ID),
            PyRep::String("VaultToMarket".into()),
            PyRep::Integer(4),
        ],
        &kw,
    )
    .unwrap()
    .expect("WithdrawPlexFromVault 150");
    let hid_part = ctx.db.with_snapshot(|s| {
        assert_eq!(s.plex_vault_balance(char_id), 49_750);
        s.items
            .values()
            .find(|i| {
                i.owner_id == char_id
                    && i.location_id == JITA_STATION_ID
                    && i.flag == InventoryFlag::Hangar
                    && i.type_id == PLEX_TYPE_ID
            })
            .expect("partial hangar PLEX stack")
            .item_id
    });
    let _ = ctx.drain_notifications_for_char(char_id);

    let part_res = handle(
        &ctx,
        &mut sess,
        "marketProxy",
        "PlacePlexSellOrder",
        &[PyRep::Real(4_800_000.0), PyRep::Integer(50), PyRep::Integer(90)],
        &kw,
    )
    .unwrap()
    .expect("PlacePlexSellOrder partial hangar consume");
    assert_eq!(part_res.dict_get("filledImmediately"), Some(&PyRep::Bool(false)));
    assert_eq!(
        part_res.dict_get("plexRemainingVault"),
        Some(&PyRep::Integer(49_750))
    );
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.plex_vault_balance(char_id), 49_750);
        assert_eq!(s.items[&hid_part].quantity, 100);
        assert_eq!(s.quasar_commerce.plex_tx_logs.len(), 2);
    });
    assert!(drain_balance_changed_notices(&mut notice_rx).is_empty());
    let part_item_notifs = parse_item_change_notifications(&ctx.drain_notifications_for_char(char_id));
    assert_eq!(part_item_notifs.len(), 1, "expected 1 partial OnItemChange: {part_item_notifs:?}");
    assert_eq!(part_item_notifs[0].0, hid_part);
    assert_eq!(part_item_notifs[0].2, JITA_STATION_ID);
    assert_eq!(part_item_notifs[0].3, InventoryFlag::Hangar as i64);
    assert_eq!(part_item_notifs[0].4, 100);
    assert_eq!(part_item_notifs[0].5, vec![(9, 150)]);

    // 3. Negative rollback: duration=0 ImmediateOrderUnfilled must roll back hangar consumption with zero OnItemChange.
    let imm_err = handle(
        &ctx,
        &mut sess,
        "marketProxy",
        "PlacePlexSellOrder",
        &[PyRep::Real(4_800_000.0), PyRep::Integer(40), PyRep::Integer(0)],
        &kw,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(imm_err.code, "ImmediateOrderUnfilled");
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.items[&hid_part].quantity, 100);
        assert_eq!(s.plex_vault_balance(char_id), 49_750);
    });
    assert!(parse_item_change_notifications(&ctx.drain_notifications_for_char(char_id)).is_empty());

    // 4. Negative: locked hangar PLEX stack is not sellable when Vault < quantity.
    ctx.db.with_mut_snapshot(|s| {
        let cur = s.plex_vault_balance(char_id);
        let _ = s.adjust_plex_vault(char_id, -cur);
        s.items.get_mut(&hid_part).unwrap().flag = InventoryFlag::Locked;
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    let locked_err = handle(
        &ctx,
        &mut sess,
        "marketProxy",
        "PlacePlexSellOrder",
        &[PyRep::Real(4_800_000.0), PyRep::Integer(40), PyRep::Integer(90)],
        &kw,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(locked_err.code, "InsufficientPlexBalance");
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.items[&hid_part].quantity, 100);
    });
    assert!(parse_item_change_notifications(&ctx.drain_notifications_for_char(char_id)).is_empty());
}

#[test]
fn issue_1630_place_plex_sell_order_falls_back_to_vault_with_tx_log_and_balance_notice() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let corp_id = ctx.db.with_snapshot(|s| s.characters[&char_id].corporation_id);
    let mut sess = jita_session(char_id, corp_id);
    let kw = HashMap::new();
    let now = ctx.now_unix();

    let uid = ctx.db.with_mut_snapshot(|s| {
        s.market_orders.clear();
        s.items.retain(|_, i| i.type_id != PLEX_TYPE_ID);
        s.quasar_commerce.plex_tx_logs.clear();
        let cur = s.plex_vault_balance(char_id);
        let _ = s.adjust_plex_vault(char_id, 500 - cur);
        if let Some(ch) = s.characters.get_mut(&char_id) {
            ch.balance = IskCents::from_isk(1_000_000_000);
        }
        s.characters[&char_id].user_id
    });
    ctx.db
        .acquire_online_lock(uid, sess.session_id, Some(char_id), true, now)
        .expect("online lock");
    let mut notice_rx = ctx.quasar_gateway.subscribe_session(&sess, vec![], now);
    let _ = ctx.drain_notifications_for_char(char_id);

    // 1. 0 hangar PLEX -> deducts 100 from Vault, logs plex_tx_logs, publishes BalanceChangedNotice.
    let res_direct = handle(
        &ctx,
        &mut sess,
        "marketProxy",
        "PlacePlexSellOrder",
        &[PyRep::Real(5_000_000.0), PyRep::Integer(100), PyRep::Integer(90)],
        &kw,
    )
    .unwrap()
    .expect("direct Vault PlacePlexSellOrder");
    assert_eq!(res_direct.dict_get("plexRemainingVault"), Some(&PyRep::Integer(400)));
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.plex_vault_balance(char_id), 400);
        assert_eq!(s.quasar_commerce.plex_tx_logs.len(), 1);
        let log = &s.quasar_commerce.plex_tx_logs[0];
        assert_eq!(log.user_id, uid);
        assert_eq!(log.amount, -100);
        assert_eq!(log.balance_after, 400);
        assert_eq!(log.description, "Market PLEX Sell Order");
    });
    let n1 = notice_rx.try_recv().expect("BalanceChangedNotice published for direct Vault sell");
    assert_eq!(decode_balance_changed_notice_cents(&n1), (-10_000, 40_000));
    assert!(parse_item_change_notifications(&ctx.drain_notifications_for_char(char_id)).is_empty());

    // 2. Undersized (40) + locked (100) hangar stacks are skipped -> falls back to Vault (400 -> 300).
    let (small_id, locked_id) = (961_501_i64, 961_502_i64);
    ctx.db.with_mut_snapshot(|s| {
        s.items.insert(
            small_id,
            InventoryItemRecord {
                item_id: small_id,
                type_id: PLEX_TYPE_ID,
                owner_id: char_id,
                location_id: JITA_STATION_ID,
                flag: InventoryFlag::Hangar,
                quantity: 40,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        s.items.insert(
            locked_id,
            InventoryItemRecord {
                item_id: locked_id,
                type_id: PLEX_TYPE_ID,
                owner_id: char_id,
                location_id: JITA_STATION_ID,
                flag: InventoryFlag::Locked,
                quantity: 100,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    let _ = ctx.drain_notifications_for_char(char_id);

    let res_fallback = handle(
        &ctx,
        &mut sess,
        "marketProxy",
        "PlacePlexSellOrder",
        &[PyRep::Real(5_000_000.0), PyRep::Integer(100), PyRep::Integer(90)],
        &kw,
    )
    .unwrap()
    .expect("Vault fallback when hangar lacks sellable >= qty stack");
    assert_eq!(res_fallback.dict_get("plexRemainingVault"), Some(&PyRep::Integer(300)));
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.items[&small_id].quantity, 40);
        assert_eq!(s.items[&locked_id].quantity, 100);
        assert_eq!(s.plex_vault_balance(char_id), 300);
        assert_eq!(s.quasar_commerce.plex_tx_logs.len(), 2);
        assert_eq!(s.quasar_commerce.plex_tx_logs[1].amount, -100);
        assert_eq!(s.quasar_commerce.plex_tx_logs[1].balance_after, 300);
    });
    let n2 = notice_rx.try_recv().expect("BalanceChangedNotice on Vault fallback");
    assert_eq!(decode_balance_changed_notice_cents(&n2), (-10_000, 30_000));
    assert!(parse_item_change_notifications(&ctx.drain_notifications_for_char(char_id)).is_empty());

    // 3. Negative rollback: InsufficientFunds for broker fee must not debit Vault, log tx, or publish notice.
    ctx.db.with_mut_snapshot(|s| {
        s.characters.get_mut(&char_id).unwrap().balance = IskCents(0);
    });
    let fee_err = handle(
        &ctx,
        &mut sess,
        "marketProxy",
        "PlacePlexSellOrder",
        &[PyRep::Real(5_000_000.0), PyRep::Integer(50), PyRep::Integer(90)],
        &kw,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(fee_err.code, "InsufficientFunds");
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.plex_vault_balance(char_id), 300);
        assert_eq!(s.quasar_commerce.plex_tx_logs.len(), 2);
    });
    assert!(drain_balance_changed_notices(&mut notice_rx).is_empty());
}

#[test]
fn issue_1630_undocked_place_plex_sell_order_ignores_jita_hangar_and_uses_vault() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let corp_id = ctx.db.with_snapshot(|s| s.characters[&char_id].corporation_id);
    let mut sess = jita_session(char_id, corp_id);
    sess.station_id = None;
    sess.structure_id = None;
    let kw = HashMap::new();
    let now = ctx.now_unix();

    let jita_hangar_plex_id = 961_601_i64;
    let uid = ctx.db.with_mut_snapshot(|s| {
        s.market_orders.clear();
        s.items.retain(|_, i| i.type_id != PLEX_TYPE_ID);
        s.quasar_commerce.plex_tx_logs.clear();
        let cur = s.plex_vault_balance(char_id);
        let _ = s.adjust_plex_vault(char_id, 150 - cur);
        if let Some(ch) = s.characters.get_mut(&char_id) {
            ch.balance = IskCents::from_isk(1_000_000_000);
        }
        s.items.insert(
            jita_hangar_plex_id,
            InventoryItemRecord {
                item_id: jita_hangar_plex_id,
                type_id: PLEX_TYPE_ID,
                owner_id: char_id,
                location_id: JITA_STATION_ID,
                flag: InventoryFlag::Hangar,
                quantity: 500,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        s.characters[&char_id].user_id
    });
    ctx.db
        .acquire_online_lock(uid, sess.session_id, Some(char_id), true, now)
        .expect("online lock");
    let mut notice_rx = ctx.quasar_gateway.subscribe_session(&sess, vec![], now);
    let _ = ctx.drain_notifications_for_char(char_id);

    // 1. Undocked session with both 500 Jita hangar PLEX and 150 Vault PLEX consumes strictly from Vault.
    let res = handle(
        &ctx,
        &mut sess,
        "marketProxy",
        "PlacePlexSellOrder",
        &[PyRep::Real(5_000_000.0), PyRep::Integer(100), PyRep::Integer(90)],
        &kw,
    )
    .unwrap()
    .expect("undocked PlacePlexSellOrder consumes from Vault");
    assert_eq!(res.dict_get("plexRemainingVault"), Some(&PyRep::Integer(50)));
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.items[&jita_hangar_plex_id].quantity, 500);
        assert_eq!(s.plex_vault_balance(char_id), 50);
        assert_eq!(s.quasar_commerce.plex_tx_logs.len(), 1);
        let log = &s.quasar_commerce.plex_tx_logs[0];
        assert_eq!(log.amount, -100);
        assert_eq!(log.balance_after, 50);
        assert_eq!(log.description, "Market PLEX Sell Order");
    });
    let notices = drain_balance_changed_notices(&mut notice_rx);
    assert_eq!(notices.len(), 1, "expected 1 BalanceChangedNotice on undocked Vault sell");
    assert_eq!(decode_balance_changed_notice_cents(&notices[0]), (-10_000, 5_000));
    assert!(parse_item_change_notifications(&ctx.drain_notifications_for_char(char_id)).is_empty());

    // 2. Remaining Vault (50) < 100 must reject with InsufficientPlexBalance despite 500 in Jita hangar.
    let err = handle(
        &ctx,
        &mut sess,
        "marketProxy",
        "PlacePlexSellOrder",
        &[PyRep::Real(5_000_000.0), PyRep::Integer(100), PyRep::Integer(90)],
        &kw,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err.code, "InsufficientPlexBalance");
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.items[&jita_hangar_plex_id].quantity, 500);
        assert_eq!(s.plex_vault_balance(char_id), 50);
        assert_eq!(s.quasar_commerce.plex_tx_logs.len(), 1);
    });
    assert!(drain_balance_changed_notices(&mut notice_rx).is_empty());
    assert!(parse_item_change_notifications(&ctx.drain_notifications_for_char(char_id)).is_empty());
}

#[test]
fn place_plex_sell_order_honors_item_id_dict_payload_and_split_hangar_stacks() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let corp_id = ctx.db.with_snapshot(|s| s.characters[&char_id].corporation_id);
    let mut sess = jita_session(char_id, corp_id);
    let kw = HashMap::new();
    let now = ctx.now_unix();

    let (stack_a, stack_b) = (961_701_i64, 961_702_i64);
    let uid = ctx.db.with_mut_snapshot(|s| {
        s.market_orders.clear();
        s.items.retain(|_, i| i.type_id != PLEX_TYPE_ID);
        s.quasar_commerce.plex_tx_logs.clear();
        let cur = s.plex_vault_balance(char_id);
        let _ = s.adjust_plex_vault(char_id, 500 - cur);
        if let Some(ch) = s.characters.get_mut(&char_id) {
            ch.balance = IskCents::from_isk(1_000_000_000);
        }
        for (iid, qty) in [(stack_a, 100), (stack_b, 100)] {
            s.items.insert(
                iid,
                InventoryItemRecord {
                    item_id: iid,
                    type_id: PLEX_TYPE_ID,
                    owner_id: char_id,
                    location_id: JITA_STATION_ID,
                    flag: InventoryFlag::Hangar,
                    quantity: qty,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        s.characters[&char_id].user_id
    });
    ctx.db
        .acquire_online_lock(uid, sess.session_id, Some(char_id), true, now)
        .expect("online lock");
    let mut notice_rx = ctx.quasar_gateway.subscribe_session(&sess, vec![], now);
    let _ = ctx.drain_notifications_for_char(char_id);

    // 1. Explicit itemID in V24 4-arg KeyVal consumes stack_b instead of lower-id stack_a, leaving Vault untouched.
    let item_kv = PyRep::keyval([
        ("stationID", PyRep::Integer(JITA_STATION_ID)),
        ("typeID", PyRep::Integer(i64::from(PLEX_TYPE_ID))),
        ("itemID", PyRep::Integer(stack_b)),
        ("price", PyRep::Real(5_000_000.0)),
        ("quantity", PyRep::Integer(100)),
    ]);
    let res_targeted = handle(
        &ctx,
        &mut sess,
        "marketProxy",
        "PlacePlexSellOrder",
        &[item_kv, PyRep::Bool(false), PyRep::Integer(90), PyRep::Real(0.0)],
        &kw,
    )
    .unwrap()
    .expect("targeted itemID KeyVal PlacePlexSellOrder");
    assert_eq!(
        res_targeted.dict_get("plexRemainingVault"),
        Some(&PyRep::Integer(500))
    );
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.items[&stack_a].quantity, 100);
        assert!(!s.items.contains_key(&stack_b));
        assert_eq!(s.plex_vault_balance(char_id), 500);
        assert!(s.quasar_commerce.plex_tx_logs.is_empty());
    });
    assert!(drain_balance_changed_notices(&mut notice_rx).is_empty());
    let notifs_b = parse_item_change_notifications(&ctx.drain_notifications_for_char(char_id));
    assert_eq!(notifs_b.len(), 1);
    assert_eq!(notifs_b[0].0, stack_b);
    assert_eq!(notifs_b[0].2, 6);

    // 2. Non-PLEX typeID in Dict payload rejects cleanly without touching stack_a or Vault.
    let bad_dict = PyRep::Dict(vec![
        (PyRep::String("stationID".into()), PyRep::Integer(JITA_STATION_ID)),
        (PyRep::String("typeID".into()), PyRep::Integer(34)),
        (PyRep::String("price".into()), PyRep::Real(5_000_000.0)),
        (PyRep::String("quantity".into()), PyRep::Integer(10)),
    ]);
    let bad_err = handle(
        &ctx,
        &mut sess,
        "marketProxy",
        "PlacePlexSellOrder",
        &[bad_dict, PyRep::Bool(false), PyRep::Integer(90)],
        &kw,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(bad_err.code, "InvalidMarketOrder");
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.items[&stack_a].quantity, 100);
        assert_eq!(s.plex_vault_balance(char_id), 500);
    });

    // 3. Docked at Jita with explicit remote stationID (Amarr 60008494) must NOT consume Jita hangar stack_a.
    let remote_dict = PyRep::Dict(vec![
        (PyRep::String("stationID".into()), PyRep::Integer(60_008_494)),
        (PyRep::String("typeID".into()), PyRep::Integer(i64::from(PLEX_TYPE_ID))),
        (PyRep::String("price".into()), PyRep::Real(5_000_000.0)),
        (PyRep::String("quantity".into()), PyRep::Integer(25)),
    ]);
    let res_remote = handle(
        &ctx,
        &mut sess,
        "marketProxy",
        "PlacePlexSellOrder",
        &[remote_dict, PyRep::Bool(false), PyRep::Integer(90)],
        &kw,
    )
    .unwrap()
    .expect("remote stationID falls back to Vault");
    assert_eq!(res_remote.dict_get("plexRemainingVault"), Some(&PyRep::Integer(475)));
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.items[&stack_a].quantity, 100);
        assert_eq!(s.plex_vault_balance(char_id), 475);
        assert_eq!(s.quasar_commerce.plex_tx_logs.len(), 1);
    });
    assert_eq!(drain_balance_changed_notices(&mut notice_rx).len(), 1);
    let _ = ctx.drain_notifications_for_char(char_id);

    // 4. Split hangar stacks (60 in stack_a + 60 in stack_c) cover order for 100 PLEX with zero Vault
    //    deduction, zero full-table walks, tombstone for stack_a, and ixStackSize update for stack_c.
    let stack_c = 961_703_i64;
    ctx.db.with_mut_snapshot(|s| {
        s.items.get_mut(&stack_a).unwrap().quantity = 60;
        s.items.insert(
            stack_c,
            InventoryItemRecord {
                item_id: stack_c,
                type_id: PLEX_TYPE_ID,
                owner_id: char_id,
                location_id: JITA_STATION_ID,
                flag: InventoryFlag::Hangar,
                quantity: 60,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    ctx.db.with_snapshot(|s| s.reset_full_table_walk_counts());

    let split_kv = PyRep::keyval([
        ("stationID", PyRep::Integer(JITA_STATION_ID)),
        ("typeID", PyRep::Integer(i64::from(PLEX_TYPE_ID))),
        ("itemID", PyRep::Integer(0)),
        ("price", PyRep::Real(5_000_000.0)),
        ("quantity", PyRep::Integer(100)),
    ]);
    let res_split = handle(
        &ctx,
        &mut sess,
        "marketProxy",
        "PlacePlexSellOrder",
        &[split_kv, PyRep::Bool(false), PyRep::Integer(90)],
        &kw,
    )
    .unwrap()
    .expect("split hangar stacks cover 100 PLEX order");
    assert_eq!(res_split.dict_get("plexRemainingVault"), Some(&PyRep::Integer(475)));
    assert_eq!(
        ctx.db.with_snapshot(|s| s.full_table_walk_counts()),
        (0, 0),
        "PlacePlexSellOrder hangar resolution must avoid full-table walks"
    );
    ctx.db.with_snapshot(|s| {
        assert!(!s.items.contains_key(&stack_a));
        assert_eq!(s.items[&stack_c].quantity, 20);
        assert_eq!(s.plex_vault_balance(char_id), 475);
        assert_eq!(s.quasar_commerce.plex_tx_logs.len(), 1);
    });
    assert!(drain_balance_changed_notices(&mut notice_rx).is_empty());
    let split_notifs = parse_item_change_notifications(&ctx.drain_notifications_for_char(char_id));
    assert_eq!(split_notifs.len(), 2, "expected 2 OnItemChange notifications: {split_notifs:?}");
    let n_a = split_notifs.iter().find(|n| n.0 == stack_a).expect("stack_a tombstone");
    assert_eq!(n_a.2, 6);
    let n_c = split_notifs.iter().find(|n| n.0 == stack_c).expect("stack_c partial update");
    assert_eq!(n_c.4, 20);
    assert_eq!(n_c.5, vec![(9, 60)]);
}

#[test]
fn container_queries_enforce_batch_cap_mixed_divisions_wire_shape_no_oracle_and_depth_limit() {
    let ctx = test_ctx();
    let kw = HashMap::new();
    let corp_id = 98_920_001_i64;
    let ceo_id = 920_001_i64;
    let q1_id = 920_002_i64;
    let stranger_id = 920_003_i64;
    let box_sag1 = 920_101_i64;
    let item_sag1 = 920_102_i64;
    let box_sag2 = 920_103_i64;
    let item_sag2 = 920_104_i64;

    ctx.db.with_mut_snapshot(|s| {
        let mut corp = CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.name = "BatchCorp".into();
        corp.ticker = "BCRP".into();
        corp.ceo_id = ceo_id;
        corp.members.extend([ceo_id, q1_id]);
        corp.member_roles
            .insert(q1_id, corp_roles::ROLE_HANGAR_CAN_QUERY[0]);
        s.corporations.insert(corp_id, corp);
        for (cid, coid) in [(q1_id, corp_id), (stranger_id, 1_000_009)] {
            s.characters.insert(
                cid,
                eve_db::CharacterRecord {
                    character_id: cid,
                    corporation_id: coid,
                    ..Default::default()
                },
            );
        }
        s.items.insert(
            box_sag1,
            InventoryItemRecord {
                item_id: box_sag1, type_id: 3293, owner_id: corp_id,
                location_id: JITA_STATION_ID, flag: InventoryFlag::CorpSAG1, quantity: 1, singleton: true, ..Default::default()
            },
        );
        s.items.insert(
            item_sag1,
            InventoryItemRecord {
                item_id: item_sag1, type_id: 34, owner_id: corp_id,
                location_id: box_sag1, flag: InventoryFlag::Cargo, quantity: 10, ..Default::default()
            },
        );
        s.items.insert(
            box_sag2,
            InventoryItemRecord {
                item_id: box_sag2, type_id: 3293, owner_id: corp_id,
                location_id: JITA_STATION_ID, flag: InventoryFlag::CorpSAG2, quantity: 1, singleton: true, ..Default::default()
            },
        );
        s.items.insert(
            item_sag2,
            InventoryItemRecord {
                item_id: item_sag2, type_id: 34, owner_id: corp_id,
                location_id: box_sag2, flag: InventoryFlag::Cargo, quantity: 20, ..Default::default()
            },
        );
    });

    let mut sess_q1 = jita_session(q1_id, corp_id);
    let mut sess_stranger = jita_session(stranger_id, 1_000_009);

    // 1. Batch length > 256 rejects cleanly; 256 duplicate IDs succeeds and deduplicates.
    let too_many: Vec<PyRep> = (0..257).map(|_| PyRep::Integer(box_sag1)).collect();
    assert_eq!(
        handle(
            &ctx,
            &mut sess_q1,
            "contractProxy",
            "GetNumItemsInContainers",
            &[PyRep::Integer(JITA_STATION_ID), PyRep::List(too_many), PyRep::Bool(true)],
            &kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "InvalidContainer"
    );
    let max_batch: Vec<PyRep> = (0..256).map(|_| PyRep::Integer(box_sag1)).collect();
    let dedup_res = handle(
        &ctx,
        &mut sess_q1,
        "contractProxy",
        "GetNumItemsInContainers",
        &[PyRep::Integer(JITA_STATION_ID), PyRep::List(max_batch), PyRep::Bool(true)],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(dedup_res, PyRep::Dict(vec![(PyRep::Integer(box_sag1), PyRep::Integer(1))]));

    // 2. Mixed batch omits denied CorpSAG2 container while single denied container (even duplicated) fails with CorpRoleDenied.
    let mixed = handle(
        &ctx,
        &mut sess_q1,
        "contractProxy",
        "GetNumItemsInContainers",
        &[
            PyRep::Integer(JITA_STATION_ID),
            PyRep::List(vec![PyRep::Integer(box_sag1), PyRep::Integer(box_sag2)]),
            PyRep::Bool(true),
        ],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(mixed, PyRep::Dict(vec![(PyRep::Integer(box_sag1), PyRep::Integer(1))]));

    for single_denied in [
        vec![PyRep::Integer(box_sag2)],
        vec![PyRep::Integer(box_sag2), PyRep::Integer(box_sag2)],
    ] {
        assert_eq!(
            handle(
                &ctx,
                &mut sess_q1,
                "contractProxy",
                "GetNumItemsInContainers",
                &[PyRep::Integer(JITA_STATION_ID), PyRep::List(single_denied), PyRep::Bool(true)],
                &kw,
            )
            .unwrap()
            .unwrap_err()
            .code,
            "CorpRoleDenied"
        );
    }

    // 3. Single canonical V24 wire shape rejects shifted 1-arg calls.
    assert!(handle(&ctx, &mut sess_q1, "contractProxy", "GetItemsInContainer", &[PyRep::Integer(box_sag1)], &kw).unwrap().is_err());
    assert!(handle(&ctx, &mut sess_q1, "contractProxy", "GetNumItemsInContainers", &[PyRep::List(vec![PyRep::Integer(box_sag1)])], &kw).unwrap().is_err());

    // 4. Foreign character, player corp, NPC corp, and unknown IDs return uniform empty List/Dict (no oracle).
    for probe_id in [q1_id, corp_id, 1_000_125_i64, 999_999_888_i64] {
        assert_eq!(
            handle(
                &ctx,
                &mut sess_stranger,
                "contractProxy",
                "GetItemsInContainer",
                &[PyRep::Integer(JITA_STATION_ID), PyRep::Integer(probe_id)],
                &kw,
            )
            .unwrap()
            .unwrap(),
            PyRep::List(vec![])
        );
        assert_eq!(
            handle(
                &ctx,
                &mut sess_stranger,
                "contractProxy",
                "GetNumItemsInContainers",
                &[PyRep::Integer(JITA_STATION_ID), PyRep::List(vec![PyRep::Integer(probe_id)])],
                &kw,
            )
            .unwrap()
            .unwrap(),
            PyRep::Dict(vec![])
        );
    }

    // 5. Nesting depth > 8 and container cycles reject with InvalidContainer while depth 8 succeeds.
    let base = 920_200_i64;
    ctx.db.with_mut_snapshot(|s| {
        for depth in 0..9_i64 {
            let loc = if depth == 0 { JITA_STATION_ID } else { base + depth - 1 };
            s.items.insert(
                base + depth,
                InventoryItemRecord {
                    item_id: base + depth,
                    type_id: 3293,
                    owner_id: corp_id,
                    location_id: loc,
                    flag: if depth == 0 { InventoryFlag::CorpSAG1 } else { InventoryFlag::Cargo },
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
        }
        // Depth 9 is at base + 8; depth 8 is at base + 7. Also add cyclic containers base + 20 <-> base + 21.
        s.items.insert(
            base + 20,
            InventoryItemRecord {
                item_id: base + 20, type_id: 3293, owner_id: corp_id,
                location_id: base + 21, flag: InventoryFlag::CorpSAG1, quantity: 1, singleton: true, ..Default::default()
            },
        );
        s.items.insert(
            base + 21,
            InventoryItemRecord {
                item_id: base + 21, type_id: 3293, owner_id: corp_id,
                location_id: base + 20, flag: InventoryFlag::Cargo, quantity: 1, singleton: true, ..Default::default()
            },
        );
    });
    assert!(
        handle(
            &ctx,
            &mut sess_q1,
            "contractProxy",
            "GetItemsInContainer",
            &[PyRep::Integer(JITA_STATION_ID), PyRep::Integer(base + 7), PyRep::Bool(true)],
            &kw,
        )
        .unwrap()
        .is_ok()
    );
    for invalid_cid in [base + 8, base + 20] {
        assert_eq!(
            handle(
                &ctx,
                &mut sess_q1,
                "contractProxy",
                "GetItemsInContainer",
                &[PyRep::Integer(JITA_STATION_ID), PyRep::Integer(invalid_cid), PyRep::Bool(true)],
                &kw,
            )
            .unwrap()
            .unwrap_err()
            .code,
            "InvalidContainer"
        );
    }
}

#[test]
fn startup_check_is_readonly_expiry_guards_overflow_and_market_queries_trust_db_corp() {
    let ctx = test_ctx();
    let kw = HashMap::new();
    let char_id = 90_000_001_i64;
    let corp_a = 98_930_001_i64;
    let corp_b = 98_930_002_i64;
    let expired_at = ctx.now_unix().saturating_sub(100);

    ctx.db.with_mut_snapshot(|s| {
        s.market_orders.retain(|_, o| !is_permanent_npc_sleeper_buy_order(o));
        for cid in [corp_a, corp_b] {
            let mut corp = CorporationRecord::default();
            corp.corporation_id = cid;
            corp.name = format!("Corp{cid}");
            corp.ticker = "T".into();
            corp.ceo_id = char_id;
            corp.members.insert(char_id);
            corp.ensure_wallet_divisions();
            corp.set_division_balance(1, IskCents(i64::MAX - 10));
            s.corporations.insert(cid, corp);
        }
        s.characters.get_mut(&char_id).unwrap().corporation_id = corp_b;
        s.characters.get_mut(&char_id).unwrap().balance = IskCents(i64::MAX - 10);

        // 1. Expired personal & corp buy orders that would overflow i64::MAX on refund.
        for (oid, owner_id) in [(930_801_i64, char_id), (930_802_i64, corp_a)] {
            s.market_orders.insert(
                oid,
                MarketOrderRecord {
                    order_id: oid, owner_id, station_id: JITA_STATION_ID, region_id: THE_FORGE_REGION_ID,
                    type_id: 34, is_bid: true, price: IskCents(10_000), vol_entered: 10, vol_remaining: 10,
                    min_volume: 1, is_npc: false, escrow: IskCents(50_000),
                },
            );
            save_market_order_meta(s, oid, MarketOrderMeta {
                range: 0, duration: 1, issue_unix: expired_at.saturating_sub(90_000),
                order_state: None, account_key: Some(1000), final_vol_remaining: None, closed_unix: None,
            });
        }
        // 2. Expired sell order where hangar already holds an i32::MAX stack of Tritanium (type 34).
        s.items.insert(
            930_803,
            InventoryItemRecord {
                item_id: 930_803, type_id: 34, owner_id: char_id,
                location_id: JITA_STATION_ID, flag: InventoryFlag::Hangar, quantity: i32::MAX, ..Default::default()
            },
        );
        s.market_orders.insert(
            930_804,
            MarketOrderRecord {
                order_id: 930_804, owner_id: char_id, station_id: JITA_STATION_ID, region_id: THE_FORGE_REGION_ID,
                type_id: 34, is_bid: false, price: IskCents(500), vol_entered: 500, vol_remaining: 500,
                min_volume: 1, is_npc: false, escrow: IskCents(0),
            },
        );
        save_market_order_meta(s, 930_804, MarketOrderMeta {
            range: 32767, duration: 1, issue_unix: expired_at.saturating_sub(90_000),
            order_state: None, account_key: None, final_vol_remaining: None, closed_unix: None,
        });
        // 3. Expired PLEX sell order when PLEX Vault is at i64::MAX - 1.
        let cur_plex = s.plex_vault_balance(char_id);
        assert!(s.adjust_plex_vault(char_id, (i64::MAX - 1) - cur_plex).is_some());
        s.market_orders.insert(
            930_805,
            MarketOrderRecord {
                order_id: 930_805, owner_id: char_id, station_id: JITA_STATION_ID, region_id: THE_FORGE_REGION_ID,
                type_id: PLEX_TYPE_ID, is_bid: false, price: IskCents(500_000), vol_entered: 5, vol_remaining: 5,
                min_volume: 1, is_npc: false, escrow: IskCents(0),
            },
        );
        save_market_order_meta(s, 930_805, MarketOrderMeta {
            range: 32767, duration: 1, issue_unix: expired_at.saturating_sub(90_000),
            order_state: None, account_key: None, final_vol_remaining: None, closed_unix: None,
        });
    });

    // StartupCheck stays strictly read-only with unseeded Sleeper & expired orders present.
    let mut stale_sess = jita_session(char_id, corp_a);
    let startup = handle(&ctx, &mut stale_sess, "marketProxy", "StartupCheck", &[], &kw).unwrap().unwrap();
    assert_eq!(startup.dict_get("sleeperBuyOrdersSeeded"), Some(&PyRep::Bool(false)));
    assert_eq!(startup.dict_get("expiredOrdersSwept"), Some(&PyRep::Integer(0)));
    ctx.db.with_snapshot(|s| assert_eq!(s.market_orders[&930_801].vol_remaining, 10));

    // sweep_expired_orders keeps overflowing buy/PLEX orders open while splitting maxed item stack into a second stack.
    let trit_before: i64 = ctx.db.with_snapshot(|s| {
        s.items
            .items_in_location_with_flag(JITA_STATION_ID, InventoryFlag::Hangar)
            .filter(|i| i.owner_id == char_id && i.type_id == 34)
            .map(|i| i.quantity as i64)
            .sum()
    });
    let swept = ctx.db.with_mut_snapshot(|s| sweep_expired_orders(s, ctx.now_unix()));
    assert_eq!(swept.len(), 1);
    assert_eq!(swept[0].0, 930_804);
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.market_orders[&930_801].vol_remaining, 10);
        assert_eq!(s.market_orders[&930_802].vol_remaining, 10);
        assert_eq!(s.market_orders[&930_805].vol_remaining, 5);
        assert_eq!(s.market_orders[&930_804].vol_remaining, 0);
        let trit_total: i64 = s
            .items
            .items_in_location_with_flag(JITA_STATION_ID, InventoryFlag::Hangar)
            .filter(|i| i.owner_id == char_id && i.type_id == 34)
            .map(|i| i.quantity as i64)
            .sum();
        assert_eq!(trit_total, trit_before + 500);
    });

    // Market/Contract corp queries trust DB corporation (corp_b) over stale session (corp_a).
    assert_eq!(
        handle(
            &ctx,
            &mut stale_sess,
            "marketProxy",
            "GetCorporationOrders",
            &[PyRep::Integer(corp_a)],
            &kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "AccessDenied"
    );
    let bal_rep = handle(
        &ctx,
        &mut stale_sess,
        "account",
        "GetCashBalance",
        &[PyRep::Bool(true), PyRep::Integer(1000)],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(bal_rep, PyRep::Real(IskCents(i64::MAX - 10).to_wire_f64()));

    // CollectMyPageInfo and FinishAuction also resolve DB corporation (corp_b) over stale session (corp_a).
    ctx.db.with_mut_snapshot(|s| {
        s.contracts.insert(
            930_910,
            ContractRecord {
                contract_id: 930_910, issuer_id: char_id + 1, issuer_corp_id: corp_a, for_corp: true,
                contract_type: "Auction".into(), status: "Outstanding".into(),
                start_station_id: JITA_STATION_ID, end_station_id: JITA_STATION_ID,
                expiration_unix: ctx.now_unix().saturating_sub(10), ..Default::default()
            },
        );
        s.contracts.insert(
            930_911,
            ContractRecord {
                contract_id: 930_911, issuer_id: char_id + 1, issuer_corp_id: corp_b, for_corp: true,
                contract_type: "ItemExchange".into(), status: "Outstanding".into(),
                start_station_id: JITA_STATION_ID, end_station_id: JITA_STATION_ID, ..Default::default()
            },
        );
    });
    let page = handle(&ctx, &mut stale_sess, "contractProxy", "CollectMyPageInfo", &[], &kw).unwrap().unwrap();
    assert_eq!(page.dict_get("numOutstandingContractsForCorp"), Some(&PyRep::Integer(1)));
    assert_eq!(
        handle(&ctx, &mut stale_sess, "contractProxy", "FinishAuction", &[PyRep::Integer(930_910)], &kw)
            .unwrap()
            .unwrap_err()
            .code,
        "ContractOwnershipViolation"
    );
}
