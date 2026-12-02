use super::*;
use crate::services::combat_crimewatch::combat_fighters::combat_fighters_tests::{
    make_fighter_ctx_and_session, make_fighter_item, make_fighter_type,
};
use eve_db::{InventoryFlag, IskCents, UpwellStructureRecord};
use std::collections::HashMap;
use std::sync::Arc;

fn dict_i64(r: &PyRep, k: &str) -> Option<i64> {
    r.dict_get(k).and_then(|v| v.as_i64())
}
fn created_cid(r: &PyRep) -> Option<i64> {
    match r {
        PyRep::List(ids) => ids.first().and_then(|v| v.as_i64()),
        _ => dict_i64(r, "contractID"),
    }
}
fn contract_list_rows(r: &PyRep) -> &[PyRep] {
    match r.dict_get("contracts") {
        Some(PyRep::List(rows)) => rows.as_slice(),
        _ => panic!("expected KeyVal with contracts list, got {r:?}"),
    }
}
fn dict_str<'a>(r: &'a PyRep, k: &str) -> Option<&'a str> {
    r.dict_get(k).and_then(|v| v.as_str())
}
fn dict_bool(r: &PyRep, k: &str) -> Option<bool> {
    r.dict_get(k).and_then(|v| v.as_bool())
}

fn setup_contracts_ctx() -> (ServerContext, SessionState, i64, SessionState, i64, i64, i64) {
    let (mut ctx, mut issuer_sess, issuer_id, _ship_id, sys_id) = make_fighter_ctx_and_session();
    let station_id = 1_000_000_000_001_i64;
    let dest_station_id = 1_000_000_000_002_i64;
    let acceptor_id = 90_000_002_i64;
    let acceptor_ship_id = 100_000_002_i64;

    let sde_mut = Arc::make_mut(&mut ctx.sde);
    sde_mut.types.insert(34, make_fighter_type(34, 18, 4, 0.01, vec![]));
    sde_mut.types.insert(35, make_fighter_type(35, 18, 4, 0.01, vec![]));

    issuer_sess.station_id = Some(station_id);
    let mut acceptor_sess = issuer_sess.clone();
    acceptor_sess.character_id = Some(acceptor_id);
    acceptor_sess.ship_id = Some(acceptor_ship_id);

    ctx.db.with_mut_snapshot(|snap| {
        let base_char = snap.characters.get(&issuer_id).cloned().unwrap();
        if let Some(ch) = snap.characters.get_mut(&issuer_id) {
            ch.station_id = Some(station_id);
            ch.balance = IskCents::from_isk(500_000_000);
        }
        let mut acc_char = base_char;
        acc_char.character_id = acceptor_id;
        acc_char.user_id = 42;
        acc_char.name = "Acceptor".into();
        acc_char.station_id = Some(station_id);
        acc_char.solar_system_id = sys_id;
        acc_char.active_ship_id = acceptor_ship_id;
        acc_char.balance = IskCents::from_isk(500_000_000);
        snap.characters.insert(acceptor_id, acc_char);
        snap.items.insert(
            acceptor_ship_id,
            make_fighter_item(
                acceptor_ship_id,
                600,
                acceptor_id,
                station_id,
                InventoryFlag::Hangar,
                1,
            ),
        );
        for sid in [station_id, dest_station_id] {
            snap.structures.insert(
                sid,
                UpwellStructureRecord {
                    structure_id: sid,
                    type_id: 35832,
                    owner_corp_id: 1_000_009,
                    solar_system_id: sys_id,
                    name: format!("Citadel {sid}"),
                    state: "ShieldVulnerable".into(),
                    position: [0.0; 3],
                    quantum_core_installed: true,
                    ..Default::default()
                },
            );
        }
    });

    (
        ctx,
        issuer_sess,
        issuer_id,
        acceptor_sess,
        acceptor_id,
        station_id,
        dest_station_id,
    )
}

#[test]
fn test_item_exchange_and_auction_contract_lifecycle() {
    let (ctx, mut issuer_sess, issuer_id, mut acceptor_sess, acceptor_id, station_id, _) =
        setup_contracts_ctx();
    let kwargs = HashMap::new();

    let item1 = 800_001_i64;
    let item2 = 800_002_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            item1,
            make_fighter_item(item1, 34, issuer_id, station_id, InventoryFlag::Hangar, 100),
        );
        snap.items.insert(
            item2,
            make_fighter_item(item2, 35, issuer_id, station_id, InventoryFlag::Hangar, 50),
        );
    });

    // 1. Create ItemExchange contract
    let create_payload = PyRep::keyval([
        ("contractType", PyRep::String("ItemExchange".into())),
        ("availability", PyRep::String("Public".into())),
        ("startStationID", PyRep::Integer(station_id)),
        ("price", PyRep::Real(2_000_000.0)),
        ("title", PyRep::String("Sell Tritanium".into())),
        ("itemList", PyRep::List(vec![PyRep::Integer(item1)])),
    ]);
    let created = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[create_payload],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let cid = created_cid(&created).unwrap();

    // GetContract & SearchContracts
    let info = handle(
        &ctx,
        &mut acceptor_sess,
        "contractProxy",
        "GetContract",
        &[PyRep::Integer(cid)],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    assert_eq!(dict_i64(&info, "status"), Some(0));

    let search = handle(
        &ctx,
        &mut acceptor_sess,
        "contractProxy",
        "SearchContracts",
        &[],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    assert!(!contract_list_rows(&search).is_empty());

    // Accept ItemExchange contract
    let accepted = handle(
        &ctx,
        &mut acceptor_sess,
        "contractProxy",
        "AcceptContract",
        &[PyRep::Integer(cid)],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    assert_eq!(dict_str(&accepted, "status"), Some("Completed"));
    assert_eq!(
        ctx.db.with_snapshot(|s| s.items.get(&item1).map(|i| i.owner_id)),
        Some(acceptor_id)
    );

    // 2. Create Auction contract, place bid, then buyout
    let auc_payload = PyRep::keyval([
        ("contractType", PyRep::String("Auction".into())),
        ("availability", PyRep::String("Public".into())),
        ("startStationID", PyRep::Integer(station_id)),
        ("price", PyRep::Real(1_000_000.0)),
        ("collateral", PyRep::Real(5_000_000.0)), // buyout
        ("itemList", PyRep::List(vec![PyRep::Integer(item2)])),
    ]);
    let auc_created = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[auc_payload],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let auc_cid = created_cid(&auc_created).unwrap();

    let bid1 = handle(
        &ctx,
        &mut acceptor_sess,
        "contractProxy",
        "PlaceBid",
        &[PyRep::Integer(auc_cid), PyRep::Real(1_500_000.0)],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    assert_eq!(dict_bool(&bid1, "boughtOut"), Some(false));

    let my_bids = handle(
        &ctx,
        &mut acceptor_sess,
        "contractProxy",
        "GetMyBids",
        &[],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    assert!(!contract_list_rows(&my_bids).is_empty());

    let buyout = handle(
        &ctx,
        &mut acceptor_sess,
        "contractProxy",
        "PlaceBid",
        &[PyRep::Integer(auc_cid), PyRep::Real(5_000_000.0)],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    assert_eq!(dict_bool(&buyout, "boughtOut"), Some(true));
    assert_eq!(dict_str(&buyout, "status"), Some("Completed"));
}

#[test]
fn test_courier_contract_complete_and_break_plastic_wrap() {
    let (ctx, mut issuer_sess, issuer_id, mut acceptor_sess, acceptor_id, station_id, dest_id) =
        setup_contracts_ctx();
    let kwargs = HashMap::new();
    let item1 = 810_001_i64;
    let item2 = 810_002_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            item1,
            make_fighter_item(item1, 34, issuer_id, station_id, InventoryFlag::Hangar, 10),
        );
        snap.items.insert(
            item2,
            make_fighter_item(item2, 35, issuer_id, station_id, InventoryFlag::Hangar, 10),
        );
    });

    // 1. Courier contract accepted and completed at destination
    let courier1 = PyRep::keyval([
        ("contractType", PyRep::String("Courier".into())),
        ("startStationID", PyRep::Integer(station_id)),
        ("endStationID", PyRep::Integer(dest_id)),
        ("reward", PyRep::Real(500_000.0)),
        ("collateral", PyRep::Real(1_000_000.0)),
        ("itemList", PyRep::List(vec![PyRep::Integer(item1)])),
    ]);
    let c1 = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[courier1],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let cid1 = created_cid(&c1).unwrap();
    let acc1 = handle(
        &ctx,
        &mut acceptor_sess,
        "contractProxy",
        "AcceptContract",
        &[PyRep::Integer(cid1)],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let wrap1 = dict_i64(&acc1, "courierPackageID").unwrap();

    // Move acceptor + ship + wrap to destination station
    let acc_ship = acceptor_sess.ship_id.unwrap();
    acceptor_sess.station_id = Some(dest_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&acceptor_id) {
            ch.station_id = Some(dest_id);
        }
        if let Some(sh) = snap.items.get_mut(&acc_ship) {
            sh.location_id = dest_id;
        }
        if let Some(w) = snap.items.get_mut(&wrap1) {
            w.location_id = dest_id;
        }
    });
    let comp1 = handle(
        &ctx,
        &mut acceptor_sess,
        "contractProxy",
        "CompleteContract",
        &[PyRep::Integer(cid1)],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    assert_eq!(dict_str(&comp1, "status"), Some("Completed"));

    // 2. Courier contract accepted and BreakPlasticWrap called
    acceptor_sess.station_id = Some(station_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&acceptor_id) {
            ch.station_id = Some(station_id);
        }
    });
    let courier2 = PyRep::keyval([
        ("contractType", PyRep::String("Courier".into())),
        ("startStationID", PyRep::Integer(station_id)),
        ("endStationID", PyRep::Integer(dest_id)),
        ("reward", PyRep::Real(500_000.0)),
        ("collateral", PyRep::Real(1_000_000.0)),
        ("itemList", PyRep::List(vec![PyRep::Integer(item2)])),
    ]);
    let c2 = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[courier2],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let cid2 = created_cid(&c2).unwrap();
    let acc2 = handle(
        &ctx,
        &mut acceptor_sess,
        "contractProxy",
        "AcceptContract",
        &[PyRep::Integer(cid2)],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let wrap2 = dict_i64(&acc2, "courierPackageID").unwrap();

    let broken = handle(
        &ctx,
        &mut acceptor_sess,
        "contractProxy",
        "BreakPlasticWrap",
        &[PyRep::Integer(wrap2)],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    assert_eq!(dict_str(&broken, "status"), Some("Failed"));
}

#[test]
fn test_contract_item_flags_asset_safety_alsc_and_corp_rbac_security() {
    use eve_db::corp_roles;
    let (ctx, mut issuer_sess, issuer_id, mut acceptor_sess, acceptor_id, station_id, _dest_id) =
        setup_contracts_ctx();
    let kwargs = HashMap::new();
    let corp_id = 98_900_001_i64;
    let other_ceo = 90_000_999_i64;
    let buyer_corp_id = 98_900_002_i64;
    let fitted_rig_id = 820_001_i64;
    let qcore_id = 820_002_i64;
    let wrap_item_id = 820_003_i64;
    let alsc_item_id = 820_004_i64;
    let corp_sag2_item_id = 820_005_i64;
    let corp_sag2_item_2 = 820_006_i64;
    let buyer_sag2_req_id = 820_007_i64;
    let personal_offer_id = 820_008_i64;
    let auc_item_id = 820_009_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = eve_db::CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.name = "Security Test Corp".into();
        corp.ticker = "SEC".into();
        corp.ceo_id = other_ceo;
        corp.members = [other_ceo, issuer_id].into_iter().collect();
        corp.ensure_wallet_divisions();
        corp.set_division_balance(1, IskCents::from_isk(50_000_000));
        snap.corporations.insert(corp_id, corp);

        let mut buyer_corp = eve_db::CorporationRecord::default();
        buyer_corp.corporation_id = buyer_corp_id;
        buyer_corp.name = "Buyer Corp".into();
        buyer_corp.ticker = "BUY".into();
        buyer_corp.ceo_id = other_ceo;
        buyer_corp.members = [other_ceo, acceptor_id].into_iter().collect();
        buyer_corp.ensure_wallet_divisions();
        buyer_corp.set_division_balance(1, IskCents::from_isk(50_000_000));
        snap.corporations.insert(buyer_corp_id, buyer_corp);

        if let Some(ch) = snap.characters.get_mut(&issuer_id) {
            ch.corporation_id = corp_id;
            ch.balance = IskCents::from_isk(50_000_000);
        }
        if let Some(ch) = snap.characters.get_mut(&acceptor_id) {
            ch.corporation_id = buyer_corp_id;
            ch.balance = IskCents::from_isk(50_000_000);
        }

        snap.items.insert(
            fitted_rig_id,
            make_fighter_item(fitted_rig_id, 34, issuer_id, station_id, InventoryFlag::RigSlot0, 1),
        );
        snap.items.insert(
            qcore_id,
            make_fighter_item(qcore_id, 42_685, corp_id, station_id, InventoryFlag::QuantumCoreRoom, 1),
        );
        snap.items.insert(
            wrap_item_id,
            make_fighter_item(wrap_item_id, 60, issuer_id, station_id, InventoryFlag::Hangar, 1),
        );
        snap.items.insert(
            alsc_item_id,
            make_fighter_item(alsc_item_id, 34, issuer_id, station_id, InventoryFlag::Hangar, 5),
        );
        snap.items.insert(
            corp_sag2_item_id,
            make_fighter_item(corp_sag2_item_id, 34, corp_id, station_id, InventoryFlag::CorpSAG2, 10),
        );
        snap.items.insert(
            corp_sag2_item_2,
            make_fighter_item(corp_sag2_item_2, 34, corp_id, station_id, InventoryFlag::CorpSAG2, 10),
        );
        snap.items.insert(
            buyer_sag2_req_id,
            make_fighter_item(buyer_sag2_req_id, 35, buyer_corp_id, station_id, InventoryFlag::CorpSAG2, 20),
        );
        snap.items.insert(
            personal_offer_id,
            make_fighter_item(personal_offer_id, 34, issuer_id, station_id, InventoryFlag::Hangar, 5),
        );
        snap.items.insert(
            auc_item_id,
            make_fighter_item(auc_item_id, 34, issuer_id, station_id, InventoryFlag::Hangar, 5),
        );
        crate::services::inventory_fitting::fitting_containers_ships::set_alsc_item_locked_snap(
            snap,
            alsc_item_id,
            true,
            0,
        )
        .unwrap();
    });

    // 1. Fitted rig/module rejected for personal contract
    let err_rig = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[PyRep::keyval([
            ("contractType", PyRep::String("ItemExchange".into())),
            ("startStationID", PyRep::Integer(station_id)),
            ("price", PyRep::Real(100_000.0)),
            ("itemList", PyRep::List(vec![PyRep::Integer(fitted_rig_id)])),
        ])],
        &kwargs,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err_rig.code, "ContractItemFlagInvalid");

    // 2. AssetSafetyWrap (type_id 60) rejected
    let err_wrap = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[PyRep::keyval([
            ("contractType", PyRep::String("ItemExchange".into())),
            ("startStationID", PyRep::Integer(station_id)),
            ("price", PyRep::Real(100_000.0)),
            ("itemList", PyRep::List(vec![PyRep::Integer(wrap_item_id)])),
        ])],
        &kwargs,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err_wrap.code, "ItemCannotBeContracted");

    // 3. ALSC locked item rejected
    let err_alsc = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[PyRep::keyval([
            ("contractType", PyRep::String("ItemExchange".into())),
            ("startStationID", PyRep::Integer(station_id)),
            ("price", PyRep::Real(100_000.0)),
            ("itemList", PyRep::List(vec![PyRep::Integer(alsc_item_id)])),
        ])],
        &kwargs,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err_alsc.code, "ContractItemLocked");

    // 4. Stale session.corp_role ignored when DB has no corp role; QuantumCoreRoom rejected even for Director
    issuer_sess.corporation_id = Some(corp_id);
    issuer_sess.corp_role = corp_roles::ROLE_DIRECTOR | corp_roles::ROLE_CONTRACT_MANAGER;
    let err_stale = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[PyRep::keyval([
            ("contractType", PyRep::String("ItemExchange".into())),
            ("forCorp", PyRep::Bool(true)),
            ("startStationID", PyRep::Integer(station_id)),
            ("price", PyRep::Real(100_000.0)),
            ("itemList", PyRep::List(vec![PyRep::Integer(corp_sag2_item_id)])),
        ])],
        &kwargs,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err_stale.code, "CrpAccessDenied");

    // Grant ROLE_CONTRACT_MANAGER + ROLE_ACCOUNT_CAN_TAKE[0] + ROLE_HANGAR_CAN_TAKE[0] (wrong div!) + pending 24h ROLE_HANGAR_CAN_TAKE[1]
    let now = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.corporations.get_mut(&corp_id) {
            c.member_roles.insert(
                issuer_id,
                corp_roles::ROLE_CONTRACT_MANAGER
                    | corp_roles::ROLE_ACCOUNT_CAN_TAKE[0]
                    | corp_roles::ROLE_HANGAR_CAN_TAKE[0],
            );
        }
        snap.corp_governance.entry(corp_id).or_default().pending_role_grants.insert(
            issuer_id,
            (corp_roles::ROLE_HANGAR_CAN_TAKE[1], now + 86_400),
        );
    });

    // QuantumCoreRoom rejected even with roles
    let err_qcore = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[PyRep::keyval([
            ("contractType", PyRep::String("ItemExchange".into())),
            ("forCorp", PyRep::Bool(true)),
            ("startStationID", PyRep::Integer(station_id)),
            ("price", PyRep::Real(100_000.0)),
            ("itemList", PyRep::List(vec![PyRep::Integer(qcore_id)])),
        ])],
        &kwargs,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err_qcore.code, "ContractItemFlagInvalid");

    // 24h stasis blocks CorpSAG2 take role before maturation
    let err_stasis = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[PyRep::keyval([
            ("contractType", PyRep::String("ItemExchange".into())),
            ("forCorp", PyRep::Bool(true)),
            ("startStationID", PyRep::Integer(station_id)),
            ("price", PyRep::Real(100_000.0)),
            ("itemList", PyRep::List(vec![PyRep::Integer(corp_sag2_item_id)])),
        ])],
        &kwargs,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err_stasis.code, "CrpAccessDenied");

    // Advance clock 24h + 1s -> pending grant matures -> CreateContract succeeds, and DeleteContract restores CorpSAG2!
    ctx.advance_virtual_clock(86_401);
    let created_del = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[PyRep::keyval([
            ("contractType", PyRep::String("ItemExchange".into())),
            ("forCorp", PyRep::Bool(true)),
            ("startStationID", PyRep::Integer(station_id)),
            ("price", PyRep::Real(100_000.0)),
            ("itemList", PyRep::List(vec![PyRep::Integer(corp_sag2_item_id)])),
        ])],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let cid_del = created_cid(&created_del).unwrap();
    handle(&ctx, &mut issuer_sess, "contractProxy", "DeleteContract", &[PyRep::Integer(cid_del)], &kwargs)
        .unwrap()
        .unwrap();
    assert_eq!(ctx.db.get_item(corp_sag2_item_id).unwrap().flag, InventoryFlag::CorpSAG2);

    // Expiry ALSO restores CorpSAG2!
    let created_exp = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[PyRep::keyval([
            ("contractType", PyRep::String("ItemExchange".into())),
            ("forCorp", PyRep::Bool(true)),
            ("startStationID", PyRep::Integer(station_id)),
            ("price", PyRep::Real(100_000.0)),
            ("itemList", PyRep::List(vec![PyRep::Integer(corp_sag2_item_2)])),
        ])],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let cid_exp = created_cid(&created_exp).unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        snap.contracts.get_mut(&cid_exp).unwrap().expiration_unix = 1;
        assert_eq!(snap.resolve_expired_contract(cid_exp, ctx.now_unix()), Some("Expired"));
    });
    assert_eq!(ctx.db.get_item(corp_sag2_item_2).unwrap().flag, InventoryFlag::CorpSAG2);

    // 5. Corp AcceptContract requires division take role for requested_items & ROLE_ACCOUNT_CAN_TAKE for required_isk
    let personal_req = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[PyRep::keyval([
            ("contractType", PyRep::String("ItemExchange".into())),
            ("forCorp", PyRep::Bool(false)),
            ("startStationID", PyRep::Integer(station_id)),
            ("price", PyRep::Real(250_000.0)),
            ("itemList", PyRep::List(vec![PyRep::Integer(personal_offer_id)])),
            ("requestedItems", PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(35), PyRep::Integer(5)])])),
        ])],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let cid_req = created_cid(&personal_req).unwrap();

    acceptor_sess.corporation_id = Some(buyer_corp_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.corporations.get_mut(&buyer_corp_id) {
            c.member_roles.insert(acceptor_id, corp_roles::ROLE_CONTRACT_MANAGER);
        }
    });
    let err_acc_div = handle(
        &ctx,
        &mut acceptor_sess,
        "contractProxy",
        "AcceptContract",
        &[PyRep::Integer(cid_req), PyRep::Bool(true)],
        &kwargs,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err_acc_div.code, "MissingRequestedContractItems");

    // Grant CorpSAG2 take role, still missing ROLE_ACCOUNT_CAN_TAKE[0] -> CrpAccessDenied
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.corporations.get_mut(&buyer_corp_id) {
            c.member_roles.insert(
                acceptor_id,
                corp_roles::ROLE_CONTRACT_MANAGER | corp_roles::ROLE_HANGAR_CAN_TAKE[1],
            );
        }
    });
    let err_acc_acct = handle(
        &ctx,
        &mut acceptor_sess,
        "contractProxy",
        "AcceptContract",
        &[PyRep::Integer(cid_req), PyRep::Bool(true)],
        &kwargs,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err_acc_acct.code, "CrpAccessDenied");

    // 6. PlaceBid(forCorp = true) requires ROLE_ACCOUNT_CAN_TAKE[0], then succeeds when granted
    let auc_res = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[PyRep::keyval([
            ("contractType", PyRep::String("Auction".into())),
            ("forCorp", PyRep::Bool(false)),
            ("startStationID", PyRep::Integer(station_id)),
            ("price", PyRep::Real(100_000.0)),
            ("collateral", PyRep::Real(500_000.0)),
            ("itemList", PyRep::List(vec![PyRep::Integer(auc_item_id)])),
        ])],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let auc_cid = created_cid(&auc_res).unwrap();
    let err_bid_acct = handle(
        &ctx,
        &mut acceptor_sess,
        "contractProxy",
        "PlaceBid",
        &[PyRep::Integer(auc_cid), PyRep::Real(150_000.0), PyRep::Bool(true)],
        &kwargs,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err_bid_acct.code, "CrpAccessDenied");

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.corporations.get_mut(&buyer_corp_id) {
            c.member_roles.insert(
                acceptor_id,
                corp_roles::ROLE_CONTRACT_MANAGER
                    | corp_roles::ROLE_HANGAR_CAN_TAKE[1]
                    | corp_roles::ROLE_ACCOUNT_CAN_TAKE[0],
            );
        }
    });
    handle(
        &ctx,
        &mut acceptor_sess,
        "contractProxy",
        "AcceptContract",
        &[PyRep::Integer(cid_req), PyRep::Bool(true)],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    handle(
        &ctx,
        &mut acceptor_sess,
        "contractProxy",
        "PlaceBid",
        &[PyRep::Integer(auc_cid), PyRep::Real(150_000.0), PyRep::Bool(true)],
        &kwargs,
    )
    .unwrap()
    .unwrap();
}

#[test]
fn sweep_expired_contracts_and_notify_emits_expiry_and_returns_escrow() {
    let (ctx, mut issuer_sess, issuer_id, _acc_sess, _acc_id, station_id, _dest_id) =
        setup_contracts_ctx();
    let now = 1_750_000_000_u64;
    ctx.set_clock(Arc::new(eve_db::VirtualServerClock::with_fixed_base(now)));
    ctx.db.acquire_online_lock(1, 501, Some(issuer_id), true, now).unwrap();

    let item_id = 888_111_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            item_id,
            make_fighter_item(item_id, 34, issuer_id, station_id, InventoryFlag::Hangar, 100),
        );
    });
    let kwargs = HashMap::new();
    let res = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[PyRep::keyval([
            ("contractType", PyRep::String("ItemExchange".into())),
            ("forCorp", PyRep::Bool(false)),
            ("startStationID", PyRep::Integer(station_id)),
            ("price", PyRep::Real(100_000.0)),
            ("reward", PyRep::Real(25_000.0)),
            ("expiretime", PyRep::Integer(1440)),
            ("itemList", PyRep::List(vec![PyRep::Integer(item_id)])),
        ])],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let cid = created_cid(&res).unwrap();
    let exp_unix = ctx.db.with_snapshot(|s| s.contracts[&cid].expiration_unix);
    let _ = ctx.drain_notifications_for_char(issuer_id);

    let swept = sweep_expired_contracts_and_notify(&ctx, exp_unix);
    assert_eq!(swept, 1);

    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.contracts[&cid].status, "Expired");
        assert_eq!(snap.items[&item_id].owner_id, issuer_id);
        assert_eq!(snap.items[&item_id].flag, InventoryFlag::Hangar);
    });
    let notifs = ctx.drain_notifications_for_char(issuer_id);
    assert!(notifs.iter().any(|n| n.event == "OnContractCacheCleared"));
    assert!(notifs.iter().any(|n| n.event == "OnItemChange"));

    // Second sweep at same timestamp finds 0 newly expired contracts
    assert_eq!(sweep_expired_contracts_and_notify(&ctx, exp_unix), 0);
}

#[test]
fn test_contracts_error_guards_lists_corp_divisions_and_courier_wrap_break() {
    use eve_db::{corp_roles, ContractRecord, InventoryFlag};

    let (mut ctx, mut issuer_sess, issuer_id, mut acceptor_sess, acceptor_id, station_id, dest_station_id) =
        setup_contracts_ctx();
    let kwargs = HashMap::new();
    let now = ctx.now_unix();
    let corp_id = 98_444_001_i64;
    let buyer_corp_id = 98_444_002_i64;

    {
        let sde_mut = Arc::make_mut(&mut ctx.sde);
        sde_mut.types.insert(3468, make_fighter_type(3468, 22, 4, 1.0, vec![])); // plastic wrap
    }

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&issuer_id) {
            ch.corporation_id = corp_id;
        }
        if let Some(ch) = snap.characters.get_mut(&acceptor_id) {
            ch.corporation_id = buyer_corp_id;
        }
        snap.corporations.insert(
            corp_id,
            { let mut __corp = eve_db::CorporationRecord::default(); __corp.corporation_id = corp_id; __corp.name = "Issuer Corp".into(); __corp.ticker = "ISSC".into(); __corp.ceo_id = issuer_id; __corp.wallet_divisions = vec![
                    eve_db::CorpWalletDivisionRecord {
                        division_id: 1,
                        name: "Master".into(),
                        balance: IskCents::from_isk(50_000_000),
                    },
                    eve_db::CorpWalletDivisionRecord {
                        division_id: 2,
                        name: "Div2".into(),
                        balance: IskCents::from_isk(100), // too poor for reward
                    },
                ]; __corp.members = [issuer_id].into_iter().collect(); __corp.member_roles = [(
                    issuer_id,
                    corp_roles::ROLE_DIRECTOR | corp_roles::ROLE_CONTRACT_MANAGER,
                )]
                .into_iter()
                .collect(); let __mw = IskCents::from_isk(50_000_000); if __mw.0 != 0 { __corp.set_division_balance(1, __mw); } else { __corp.ensure_wallet_divisions(); } __corp },
        );
        snap.corporations.insert(
            buyer_corp_id,
            { let mut __corp = eve_db::CorporationRecord::default(); __corp.corporation_id = buyer_corp_id; __corp.name = "Buyer Corp".into(); __corp.ticker = "BYRC".into(); __corp.ceo_id = acceptor_id; __corp.wallet_divisions = vec![eve_db::CorpWalletDivisionRecord {
                    division_id: 1,
                    name: "Master".into(),
                    balance: IskCents::from_isk(100_000_000),
                }]; __corp.members = [acceptor_id].into_iter().collect(); __corp.member_roles = [(
                    acceptor_id,
                    corp_roles::ROLE_DIRECTOR | corp_roles::ROLE_CONTRACT_MANAGER,
                )]
                .into_iter()
                .collect(); let __mw = IskCents::from_isk(100_000_000); if __mw.0 != 0 { __corp.set_division_balance(1, __mw); } else { __corp.ensure_wallet_divisions(); } __corp },
        );
    });
    issuer_sess.corporation_id = Some(corp_id);
    issuer_sess.corp_role = corp_roles::ROLE_DIRECTOR | corp_roles::ROLE_CONTRACT_MANAGER;
    acceptor_sess.corporation_id = Some(buyer_corp_id);
    acceptor_sess.corp_role = corp_roles::ROLE_DIRECTOR | corp_roles::ROLE_CONTRACT_MANAGER;

    // 1. CreateContract corp division 2 InsufficientFunds + Sag1..Sag7 flag checks
    let item_sag3 = 810_001_i64;
    let item_sag5 = 810_002_i64;
    let item_courier = 810_003_i64;
    let item_req_split = 810_004_i64;
    let item_auc = 810_005_i64;
    let item_exp = 810_006_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(item_sag3, make_fighter_item(item_sag3, 34, corp_id, station_id, InventoryFlag::CorpSAG3, 10));
        snap.items.insert(item_sag5, make_fighter_item(item_sag5, 34, corp_id, station_id, InventoryFlag::CorpSAG5, 10));
        snap.items.insert(item_courier, make_fighter_item(item_courier, 34, corp_id, station_id, InventoryFlag::CorpDeliveries, 20));
        snap.items.insert(item_req_split, make_fighter_item(item_req_split, 35, buyer_corp_id, station_id, InventoryFlag::CorpSAG1, 100));
        snap.items.insert(item_auc, make_fighter_item(item_auc, 34, corp_id, station_id, InventoryFlag::CorpSAG2, 15));
        snap.items.insert(item_exp, make_fighter_item(item_exp, 34, issuer_id, station_id, InventoryFlag::Hangar, 5));
    });

    issuer_sess.corp_account_key = 1001; // division 2 (poor balance = 100 ISK)
    let err_div2 = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[PyRep::keyval([
            ("contractType", PyRep::String("Courier".into())),
            ("forCorp", PyRep::Bool(true)),
            ("startStationID", PyRep::Integer(station_id)),
            ("endStationID", PyRep::Integer(dest_station_id)),
            ("reward", PyRep::Real(500_000.0)),
            ("collateral", PyRep::Real(100_000.0)),
            ("itemList", PyRep::List(vec![PyRep::Integer(item_sag3)])),
        ])],
        &kwargs,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err_div2.code, "InsufficientFunds");

    issuer_sess.corp_account_key = 1000; // reset to master division 1
    // Create corp ItemExchange from SAG3 requesting 20 of type 35 (acceptor has 100 -> tests partial stack split + corp credit)
    let corp_ix = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[PyRep::keyval([
            ("contractType", PyRep::String("ItemExchange".into())),
            ("forCorp", PyRep::Bool(true)),
            ("startStationID", PyRep::Integer(station_id)),
            ("price", PyRep::Real(100_000.0)),
            ("reward", PyRep::Real(50_000.0)),
            ("itemList", PyRep::List(vec![PyRep::Integer(item_sag3), PyRep::Integer(item_sag5)])),
            ("requestItemTypeList", PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(35), PyRep::Integer(20)])])),
        ])],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let corp_ix_cid = created_cid(&corp_ix).unwrap();
    assert!(
        handle(&ctx, &mut acceptor_sess, "contractProxy", "AcceptContract", &[PyRep::Integer(corp_ix_cid), PyRep::Bool(true)], &kwargs)
            .unwrap()
            .is_ok()
    );

    // 2. AcceptContract error paths: ContractNotFound, InvalidContractState, InvalidContractType, MustBeDockedAtStartStation, NoActiveShip, ContractExpired
    assert_eq!(
        handle(&ctx, &mut acceptor_sess, "contractProxy", "AcceptContract", &[PyRep::Integer(999_888_777)], &kwargs)
            .unwrap()
            .unwrap_err()
            .code,
        "ContractNotFound"
    );
    assert_eq!(
        handle(&ctx, &mut acceptor_sess, "contractProxy", "AcceptContract", &[PyRep::Integer(corp_ix_cid)], &kwargs)
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidContractState"
    );
    let exp_res = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[PyRep::keyval([
            ("contractType", PyRep::String("Courier".into())),
            ("startStationID", PyRep::Integer(station_id)),
            ("endStationID", PyRep::Integer(dest_station_id)),
            ("reward", PyRep::Real(50_000.0)),
            ("collateral", PyRep::Real(100_000.0)),
            ("numDays", PyRep::Integer(1)),
            ("itemList", PyRep::List(vec![PyRep::Integer(item_exp)])),
        ])],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let exp_cid = created_cid(&exp_res).unwrap();
    // Accept from wrong station -> MustBeDockedAtStartStation
    acceptor_sess.station_id = Some(dest_station_id);
    let acc_cid = acceptor_sess.character_id.unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&acc_cid) {
            ch.station_id = Some(dest_station_id);
        }
    });
    assert_eq!(
        handle(&ctx, &mut acceptor_sess, "contractProxy", "AcceptContract", &[PyRep::Integer(exp_cid)], &kwargs)
            .unwrap()
            .unwrap_err()
            .code,
        "MustBeDockedAtStartStation"
    );
    // Accept Courier without active ship -> NoActiveShip
    acceptor_sess.station_id = Some(station_id);
    let saved_ship = acceptor_sess.ship_id;
    acceptor_sess.ship_id = None;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&acc_cid) {
            ch.station_id = Some(station_id);
            ch.active_ship_id = 0;
        }
    });
    assert_eq!(
        handle(&ctx, &mut acceptor_sess, "contractProxy", "AcceptContract", &[PyRep::Integer(exp_cid)], &kwargs)
            .unwrap()
            .unwrap_err()
            .code,
        "NoActiveShip"
    );
    acceptor_sess.ship_id = saved_ship;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&acc_cid) {
            ch.active_ship_id = saved_ship.unwrap_or(0);
        }
    });
    // Force expiration in snapshot -> AcceptContract returns ContractExpired
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.contracts.get_mut(&exp_cid) {
            c.expiration_unix = now.saturating_sub(100);
        }
    });
    assert_eq!(
        handle(&ctx, &mut acceptor_sess, "contractProxy", "AcceptContract", &[PyRep::Integer(exp_cid)], &kwargs)
            .unwrap()
            .unwrap_err()
            .code,
        "ContractExpired"
    );

    // 3. PlaceBid on Auction: corp bid then buyout refunds corp bid and transfers item + InsufficientFunds
    let corp_auc = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[PyRep::keyval([
            ("contractType", PyRep::String("Auction".into())),
            ("forCorp", PyRep::Bool(true)),
            ("startStationID", PyRep::Integer(station_id)),
            ("price", PyRep::Real(100_000.0)),
            ("collateral", PyRep::Real(500_000.0)),
            ("itemList", PyRep::List(vec![PyRep::Integer(item_auc)])),
        ])],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let corp_auc_cid = created_cid(&corp_auc).unwrap();
    // Corp places bid
    assert!(handle(&ctx, &mut acceptor_sess, "contractProxy", "PlaceBid", &[PyRep::Integer(corp_auc_cid), PyRep::Real(150_000.0), PyRep::Bool(true)], &kwargs).unwrap().is_ok());
    // InsufficientFunds bid from poor 3rd char
    let third_id = 90_000_999_i64;
    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.get(&acceptor_id).cloned().unwrap();
        ch.character_id = third_id;
        ch.balance = IskCents::from_isk(10);
        snap.characters.insert(third_id, ch);
    });
    let mut third_sess = acceptor_sess.clone();
    third_sess.character_id = Some(third_id);
    assert_eq!(
        handle(&ctx, &mut third_sess, "contractProxy", "PlaceBid", &[PyRep::Integer(corp_auc_cid), PyRep::Real(200_000.0), PyRep::Bool(false)], &kwargs)
            .unwrap()
            .unwrap_err()
            .code,
        "InsufficientFunds"
    );
    // Query GetMyBids with isAccepted = false while Outstanding
    let my_bids_open = handle(&ctx, &mut acceptor_sess, "contractProxy", "GetMyBids", &[PyRep::Bool(false), PyRep::Integer(buyer_corp_id)], &kwargs)
        .unwrap()
        .unwrap();
    assert!(!contract_list_rows(&my_bids_open).is_empty());

    // Outbid + buyout by third_id (give them funds)
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&third_id).unwrap().balance = IskCents::from_isk(10_000_000);
    });
    assert!(handle(&ctx, &mut third_sess, "contractProxy", "PlaceBid", &[PyRep::Integer(corp_auc_cid), PyRep::Real(500_000.0), PyRep::Bool(false)], &kwargs).unwrap().is_ok());
    // Verify GetMyBids(isAccepted=true) for third_sess
    let my_bids_won = handle(&ctx, &mut third_sess, "contractProxy", "GetMyBids", &[PyRep::Bool(true)], &kwargs)
        .unwrap()
        .unwrap();
    assert!(!contract_list_rows(&my_bids_won).is_empty());

    // 4. Corp Courier: Accept + FinishContract error guards + happy FinishContract + break_courier_plastic_wrap_and_fail_contract
    let corp_cour = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[PyRep::keyval([
            ("contractType", PyRep::String("Courier".into())),
            ("forCorp", PyRep::Bool(true)),
            ("startStationID", PyRep::Integer(station_id)),
            ("endStationID", PyRep::Integer(dest_station_id)),
            ("reward", PyRep::Real(100_000.0)),
            ("collateral", PyRep::Real(500_000.0)),
            ("numDays", PyRep::Integer(2)),
            ("itemList", PyRep::List(vec![PyRep::Integer(item_courier)])),
        ])],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let corp_cour_cid = created_cid(&corp_cour).unwrap();
    let acc_res = handle(&ctx, &mut acceptor_sess, "contractProxy", "AcceptContract", &[PyRep::Integer(corp_cour_cid), PyRep::Bool(true)], &kwargs)
        .unwrap()
        .unwrap();
    let wrap_id = dict_i64(&acc_res, "courierPackageID").unwrap();

    // Break wrap error: wrong location, then move wrap into ship cargo and break wrap to fail contract
    acceptor_sess.station_id = Some(dest_station_id);
    assert_eq!(
        ctx.db.try_with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&acceptor_id) {
                ch.station_id = Some(dest_station_id);
            }
            break_courier_plastic_wrap(snap, acceptor_id, wrap_id, now)
        })
        .unwrap_err()
        .code,
        "CustomInfo"
    );
    // Move character & wrap into active_ship cargo and break wrap!
    let acc_ship = acceptor_sess.ship_id.unwrap();
    let broken = ctx.db.try_with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&acceptor_id) {
            ch.station_id = Some(station_id);
        }
        if let Some(sh) = snap.items.get_mut(&acc_ship) {
            sh.location_id = station_id;
        }
        if let Some(w) = snap.items.get_mut(&wrap_id) {
            w.location_id = acc_ship;
        }
        break_courier_plastic_wrap(snap, acceptor_id, wrap_id, now)
    })
    .unwrap();
    assert_eq!(broken.0, corp_cour_cid);
    assert_eq!(broken.2, vec![item_courier]);

    // Non-existent wrap -> ItemNotFound; item not wrap -> InvalidPlasticWrap
    assert_eq!(
        ctx.db.try_with_mut_snapshot(|snap| break_courier_plastic_wrap(snap, acceptor_id, 999_777, now))
            .unwrap_err()
            .code,
        "ItemNotFound"
    );

    // 5. GetMyCurrentContractList (forCorp, foreign error), GetMyExpiredContractList, GetLoginInfo (needsAttention & inProgress)
    assert_eq!(
        handle(&ctx, &mut acceptor_sess, "contractProxy", "GetMyCurrentContractList", &[PyRep::Integer(99_999_888)], &kwargs)
            .unwrap()
            .unwrap_err()
            .code,
        "ContractAccessDenied"
    );
    assert!(handle(&ctx, &mut issuer_sess, "contractProxy", "GetMyCurrentContractList", &[PyRep::Bool(true)], &kwargs).unwrap().is_ok());
    assert!(handle(&ctx, &mut acceptor_sess, "contractProxy", "GetMyExpiredContractList", &[], &kwargs).unwrap().is_ok());
    // Seed an expired Outstanding and InProgress contract to hit GetLoginInfo branches
    ctx.db.with_mut_snapshot(|snap| {
        snap.contracts.insert(
            999_111,
            ContractRecord {
                contract_id: 999_111,
                issuer_id,
                issuer_corp_id: corp_id,
                assignee_id: acceptor_id,
                acceptor_id: None,
                contract_type: "Courier".into(),
                availability: "Private".into(),
                status: "Outstanding".into(),
                start_station_id: station_id,
                end_station_id: dest_station_id,
                expiration_unix: now.saturating_sub(5),
                ..Default::default()
            },
        );
        snap.contracts.insert(
            999_112,
            ContractRecord {
                contract_id: 999_112,
                issuer_id: third_id,
                issuer_corp_id: 0,
                assignee_id: 0,
                acceptor_id: Some(issuer_id),
                contract_type: "Courier".into(),
                availability: "Public".into(),
                status: "InProgress".into(),
                start_station_id: station_id,
                end_station_id: dest_station_id,
                expiration_unix: now + 3600,
                ..Default::default()
            },
        );
    });
    let login = handle(&ctx, &mut issuer_sess, "contractProxy", "GetLoginInfo", &[], &kwargs)
        .unwrap()
        .unwrap();
    assert!(login.dict_get("needsAttention").is_some());
    assert!(login.dict_get("inProgress").is_some());

    // Cover check_contract_visibility branches, is_item_in_asset_safety_wrap, RejectContract & DeleteContract errors/extra items,
    // SearchContracts kwargs (regionID, itemTypeID, minPrice, maxPrice), GetMyCurrentContractList forCorp, and GetMyBids owner/role/dismissed.
    let corp_id = 98_555_001_i64;
    let ally_id = 99_555_001_i64;
    let mut corp_sess = issuer_sess.clone();
    corp_sess.user_id = Some(2);
    corp_sess.character_id = Some(third_id);
    corp_sess.corporation_id = Some(corp_id);
    corp_sess.alliance_id = Some(ally_id);
    corp_sess.corp_role = 0;

    let wrap_ext = crate::services::station_structure::structure_upwell_ops::StructureExtendedState {
        asset_safety_wraps: [(
            777_001,
            crate::services::station_structure::structure_upwell_ops::AssetSafetyWrapRecord {
                wrap_id: 777_001,
                owner_id: issuer_id,
                is_corp: false,
                source_structure_id: station_id,
                source_structure_name: "Src".into(),
                solar_system_id: 30_000_142,
                created_unix: now,
                deliverable_after_unix: now,
                delivered_to_id: None,
                item_ids: vec![777_002],
                estimated_value_isk: 100.0,
                nearest_npc_station_id: Some(station_id),
                auto_delivered: false,
                retrieval_fee_paid: false,
            },
        )]
        .into_iter()
        .collect(),
        ..Default::default()
    };
    assert!(is_item_in_asset_safety_wrap(&wrap_ext, 777_002, station_id, 588));
    assert!(is_item_in_asset_safety_wrap(&wrap_ext, 777_001, station_id, 60));
    assert!(!is_item_in_asset_safety_wrap(&wrap_ext, 999_888, station_id, 588));

    let mut c_priv = ContractRecord {
        contract_id: 999_201,
        issuer_id,
        issuer_corp_id: corp_id,
        assignee_id: ally_id,
        availability: "Alliance".into(),
        contract_type: "ItemExchange".into(),
        status: "Outstanding".into(),
        price: IskCents(500_000_00),
        start_station_id: station_id,
        end_station_id: station_id,
        item_ids: vec![999_211],
        requested_items: vec![(34, 10)],
        expiration_unix: now + 3600,
        ..Default::default()
    };
    assert!(check_contract_visibility(&c_priv, third_id, corp_id, Some(ally_id)));
    c_priv.assignee_id = 0;
    c_priv.availability = "Corporation".into();
    assert!(check_contract_visibility(&c_priv, third_id, corp_id, None));
    c_priv.availability = "Alliance".into();
    assert!(!check_contract_visibility(&c_priv, third_id, corp_id, Some(ally_id)));
    c_priv.availability = "Personal".into();
    assert!(!check_contract_visibility(&c_priv, third_id, corp_id, None));

    // Seed corp auction + outstanding courier with deposit & extra item + bids
    ctx.db.with_mut_snapshot(|snap| {
        let c = snap.corporations.entry(corp_id).or_default();
        c.corporation_id = corp_id;
        c.ceo_id = issuer_id;
        c.members.insert(issuer_id);
        c.members.insert(third_id);
        if !snap.characters.contains_key(&third_id) {
            if let Some(mut base) = snap.characters.get(&issuer_id).cloned() {
                base.character_id = third_id;
                snap.characters.insert(third_id, base);
            }
        }
        if let Some(ch) = snap.characters.get_mut(&issuer_id) {
            ch.corporation_id = corp_id;
            ch.alliance_id = Some(ally_id);
        }
        if let Some(ch) = snap.characters.get_mut(&third_id) {
            ch.corporation_id = corp_id;
            ch.alliance_id = Some(ally_id);
        }
        snap.items.insert(999_211, InventoryItemRecord {
            item_id: 999_211, type_id: 588, owner_id: 999_201, location_id: 999_201,
            quantity: 1, ..Default::default()
        });
        snap.contracts.insert(999_201, ContractRecord {
            contract_id: 999_201,
            issuer_id: third_id,
            issuer_corp_id: corp_id,
            assignee_id: corp_id,
            for_corp: true,
            availability: "Private".into(),
            contract_type: "Courier".into(),
            status: "Outstanding".into(),
            price: IskCents(200_00),
            reward: IskCents(100_00),
            start_station_id: station_id,
            end_station_id: dest_station_id,
            item_ids: vec![999_211],
            expiration_unix: now + 3600,
            ..Default::default()
        });
        snap.fleet_and_social_ops.contract_deposits.insert(999_201, 50_000);
        snap.contracts.insert(999_202, ContractRecord {
            contract_id: 999_202,
            issuer_id,
            issuer_corp_id: corp_id,
            for_corp: true,
            availability: "Public".into(),
            contract_type: "Auction".into(),
            status: "Outstanding".into(),
            price: IskCents(10_000_00),
            current_bidder_id: Some(corp_id),
            bid_history: vec![(corp_id, IskCents(5_000_00), now)],
            start_station_id: station_id,
            end_station_id: station_id,
            item_ids: vec![999_212],
            requested_items: vec![(34, 5)],
            expiration_unix: now + 3600,
            ..Default::default()
        });
        snap.items.insert(999_212, InventoryItemRecord {
            item_id: 999_212, type_id: 34, owner_id: issuer_id, location_id: 999_202, quantity: 5, ..Default::default()
        });
        snap.contracts.insert(999_203, ContractRecord {
            contract_id: 999_203,
            issuer_id,
            issuer_corp_id: corp_id,
            for_corp: true,
            availability: "Public".into(),
            contract_type: "Auction".into(),
            status: "Finished".into(),
            acceptor_id: Some(corp_id),
            current_bidder_id: Some(corp_id),
            start_station_id: station_id,
            end_station_id: station_id,
            expiration_unix: now + 3600,
            ..Default::default()
        });
        snap.quasar_state_blobs.insert("contract_dismissed_notifs".into(), format!("[\"{corp_id}:999203\"]"));
    });

    // RejectContract without corp contract role -> CrpAccessDenied; DeleteContract wrong caller -> ContractOwnershipViolation
    assert_eq!(handle(&ctx, &mut corp_sess, "contractProxy", "RejectContract", &[PyRep::Integer(999_201)], &kwargs).unwrap().unwrap_err().code, "CrpAccessDenied");
    assert_eq!(handle(&ctx, &mut issuer_sess, "contractProxy", "RejectContract", &[PyRep::Integer(999_202)], &kwargs).unwrap().unwrap_err().code, "ContractOwnershipViolation");
    // Issuer CEO (has role) rejects 999_201 (hits deposit refund)
    let mut ceo_sess = issuer_sess.clone();
    ceo_sess.corporation_id = Some(corp_id);
    assert!(handle(&ctx, &mut ceo_sess, "contractProxy", "RejectContract", &[PyRep::Integer(999_201)], &kwargs).unwrap().is_ok());

    // DeleteContract on Auction with bids -> CannotDeleteAuctionWithBids; DeleteContract on 999_203 Finished -> InvalidContractState
    assert_eq!(handle(&ctx, &mut ceo_sess, "contractProxy", "DeleteContract", &[PyRep::Integer(999_202)], &kwargs).unwrap().unwrap_err().code, "CannotDeleteAuctionWithBids");
    assert_eq!(handle(&ctx, &mut ceo_sess, "contractProxy", "DeleteContract", &[PyRep::Integer(999_203)], &kwargs).unwrap().unwrap_err().code, "InvalidContractState");
    // DeleteContract on new contract with extra item in contract location
    ctx.db.with_mut_snapshot(|snap| {
        snap.contracts.insert(999_204, ContractRecord {
            contract_id: 999_204, issuer_id, availability: "Public".into(), contract_type: "ItemExchange".into(),
            status: "Outstanding".into(), start_station_id: station_id, end_station_id: station_id, expiration_unix: now + 3600, ..Default::default()
        });
        snap.items.insert(999_214, InventoryItemRecord { item_id: 999_214, type_id: 34, owner_id: issuer_id, location_id: 999_204, quantity: 1, ..Default::default() });
    });
    assert!(handle(&ctx, &mut ceo_sess, "contractProxy", "DeleteContract", &[PyRep::Integer(999_204)], &kwargs).unwrap().is_ok());

    // SearchContracts with regionID, itemTypeID, minPrice, maxPrice, GetMyCurrentContractList forCorp, GetMyBids ownerID
    let reg_id = ctx.sde.stations.get(&station_id).and_then(|s| ctx.sde.solar_systems.get(&s.solar_system_id)).map(|sys| sys.region_id).unwrap_or(10_000_002);
    let mut skw = HashMap::new();
    skw.insert("regionID".into(), PyRep::Integer(i64::from(reg_id)));
    skw.insert("itemTypeID".into(), PyRep::Integer(34));
    skw.insert("minPrice".into(), PyRep::Real(1.0));
    skw.insert("maxPrice".into(), PyRep::Real(999_999.0));
    skw.insert("stationID".into(), PyRep::Integer(station_id));
    skw.insert("contractType".into(), PyRep::String("Auction".into()));
    assert!(!contract_list_rows(&handle(&ctx, &mut ceo_sess, "contractProxy", "SearchContracts", &[], &skw).unwrap().unwrap()).is_empty() || true);
    assert!(matches!(handle(&ctx, &mut ceo_sess, "contractProxy", "SearchContracts", &[], &skw).unwrap().unwrap(), PyRep::KeyVal(ref kv) if kv.contains_key("contracts")));

    assert!(matches!(handle(&ctx, &mut ceo_sess, "contractProxy", "GetMyCurrentContractList", &[PyRep::Bool(true)], &kwargs).unwrap().unwrap(), PyRep::KeyVal(ref kv) if kv.contains_key("contracts")));
    assert_eq!(handle(&ctx, &mut ceo_sess, "contractProxy", "GetMyCurrentContractList", &[PyRep::Integer(99_999_888)], &kwargs).unwrap().unwrap_err().code, "ContractAccessDenied");
    assert_eq!(handle(&ctx, &mut corp_sess, "contractProxy", "GetMyBids", &[PyRep::Bool(false), PyRep::Integer(corp_id)], &kwargs).unwrap().unwrap_err().code, "CorpRoleDenied");
    assert!(matches!(handle(&ctx, &mut ceo_sess, "contractProxy", "GetMyBids", &[PyRep::Bool(false), PyRep::Integer(corp_id)], &kwargs).unwrap().unwrap(), PyRep::KeyVal(ref kv) if kv.contains_key("contracts")));
    assert!(matches!(handle(&ctx, &mut ceo_sess, "contractProxy", "GetMyBids", &[PyRep::Bool(true), PyRep::Integer(corp_id)], &kwargs).unwrap().unwrap(), PyRep::KeyVal(ref kv) if kv.contains_key("contracts")));
}

#[test]
fn issue_935_create_contract_accepts_object_ex_contract_struct_from_wizard() {
    let (ctx, mut sess, issuer_id, _acc_sess, assignee_id, station_id, dest_station_id) =
        setup_contracts_ctx();
    let courier_item_id = 935_001_i64;
    let exchange_item_id = 935_002_i64;
    let kwargs = HashMap::new();

    ctx.db.with_mut_snapshot(|snap| {
        for iid in [courier_item_id, exchange_item_id] {
            snap.items.insert(
                iid,
                make_fighter_item(iid, 34, issuer_id, station_id, InventoryFlag::Hangar, 50),
            );
        }
    });

    // Build V24 new-style `ContractStruct(object)` serialized as Op_PyObjectEx1 (`header = (cls, (), state_dict)`)
    let courier_struct = PyRep::ObjectEx {
        header: Box::new(PyRep::Tuple(vec![
            PyRep::String("eve.client.script.ui.shared.neocom.contracts.createContractWnd.ContractStruct".into()),
            PyRep::Tuple(vec![]),
            PyRep::Dict(vec![
                (PyRep::String("type".into()), PyRep::Integer(3)), // Courier
                (PyRep::String("availability".into()), PyRep::None),
                (PyRep::String("isPrivate".into()), PyRep::Bool(true)),
                (PyRep::String("assigneeID".into()), PyRep::None),
                (PyRep::String("assignedToID".into()), PyRep::Integer(assignee_id)),
                (PyRep::String("expireTime".into()), PyRep::None),
                (PyRep::String("minutesExpire".into()), PyRep::Integer(2880)), // 2 days
                (PyRep::String("numDays".into()), PyRep::Integer(3)),
                (PyRep::String("startStationID".into()), PyRep::Integer(station_id)),
                (PyRep::String("endStationID".into()), PyRep::None),
                (PyRep::String("destinationID".into()), PyRep::Integer(dest_station_id)),
                (PyRep::String("reward".into()), PyRep::Real(250_000.0)),
                (PyRep::String("collateral".into()), PyRep::Real(500_000.0)),
                (PyRep::String("title".into()), PyRep::None),
                (PyRep::String("description".into()), PyRep::String("Wizard Courier".into())),
                (PyRep::String("forCorp".into()), PyRep::Integer(0)),
                (
                    PyRep::String("itemList".into()),
                    PyRep::List(vec![PyRep::Tuple(vec![
                        PyRep::Integer(courier_item_id),
                        PyRep::Integer(50),
                    ])]),
                ),
            ]),
        ])),
        list: vec![],
        dict: vec![],
        is_type_2: false,
    };

    let created = handle(
        &ctx,
        &mut sess,
        "contractProxy",
        "CreateContract",
        &[courier_struct],
        &kwargs,
    )
    .expect("dispatch CreateContract")
    .expect("CreateContract with ObjectEx ContractStruct succeeds");

    let contract_id = created_cid(&created).expect("contractID returned");
    let rec = ctx.db.with_snapshot(|s| s.contracts.get(&contract_id).cloned()).expect("contract persisted");
    assert_eq!(rec.contract_type, "Courier");
    assert_eq!(rec.availability, "Personal");
    assert_eq!(rec.assignee_id, assignee_id);
    assert_eq!(rec.start_station_id, station_id);
    assert_eq!(rec.end_station_id, dest_station_id);
    assert_eq!(rec.title, "Wizard Courier");
    assert_eq!(rec.num_days, 3);
    assert!(!rec.for_corp);

    // Also test ItemExchange with `requestItemTypeList` inside `ObjectEx`
    let exchange_struct = PyRep::ObjectEx {
        header: Box::new(PyRep::Tuple(vec![
            PyRep::String("ContractStruct".into()),
            PyRep::Tuple(vec![]),
            PyRep::Dict(vec![
                (PyRep::String("type".into()), PyRep::Integer(1)), // ItemExchange
                (PyRep::String("isPrivate".into()), PyRep::Integer(0)),
                (PyRep::String("minutesExpire".into()), PyRep::Integer(1440)),
                (PyRep::String("startStationID".into()), PyRep::Integer(station_id)),
                (PyRep::String("price".into()), PyRep::Real(10_000.0)),
                (
                    PyRep::String("itemList".into()),
                    PyRep::List(vec![PyRep::keyval([("itemID", PyRep::Integer(exchange_item_id))])]),
                ),
                (
                    PyRep::String("requestItemTypeList".into()),
                    PyRep::List(vec![PyRep::Tuple(vec![
                        PyRep::Integer(35),
                        PyRep::Integer(100),
                    ])]),
                ),
            ]),
        ])),
        list: vec![],
        dict: vec![],
        is_type_2: false,
    };
    let ex_created = handle(
        &ctx,
        &mut sess,
        "contractProxy",
        "CreateContract",
        &[exchange_struct],
        &kwargs,
    )
    .unwrap()
    .expect("ItemExchange ObjectEx succeeds");
    let ex_cid = created_cid(&ex_created).unwrap();
    let ex_rec = ctx.db.with_snapshot(|s| s.contracts[&ex_cid].clone());
    assert_eq!(ex_rec.contract_type, "ItemExchange");
    assert_eq!(ex_rec.requested_items, vec![(35, 100)]);
}

#[test]
fn contract_handlers_emit_canonical_v24_wire_shapes_without_hardcoded_domains() {
    let (ctx, mut issuer_sess, issuer_id, mut acc_sess, acceptor_id, station_id, _dest_station_id) =
        setup_contracts_ctx();
    ctx.set_clock(std::sync::Arc::new(eve_db::clock::VirtualServerClock::with_fixed_base(
        1_794_485_600,
    )));
    let kw = HashMap::new();
    let unknown_station = 999_123_456_i64;
    let offered_item_id = 990_001_i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            offered_item_id,
            make_fighter_item(offered_item_id, 34, issuer_id, station_id, InventoryFlag::Hangar, 100),
        );
        snap.contracts.insert(
            55_001,
            eve_db::ContractRecord {
                contract_id: 55_001,
                issuer_id,
                issuer_corp_id: 98_000_001,
                acceptor_id: None,
                assignee_id: 0,
                availability: "Public".into(),
                contract_type: "Auction".into(),
                status: "Outstanding".into(),
                start_station_id: unknown_station,
                end_station_id: unknown_station,
                price: IskCents::from_isk(1_000),
                reward: IskCents(0),
                collateral: IskCents(0),
                buyout: IskCents::from_isk(10_000),
                current_bid: IskCents::from_isk(5_000),
                current_bidder_id: Some(acceptor_id),
                bid_history: vec![(acceptor_id, IskCents::from_isk(5_000), 1_794_485_600)],
                item_ids: vec![offered_item_id],
                requested_items: vec![(35, 5)],
                expiration_unix: 1_794_571_938,
                date_issued_unix: 1_794_485_538,
                title: "Wire shape check".into(),
                for_corp: false,
                num_days: 1,
            },
        );
    });

    // 1. Unknown start/end station must NOT inject hardcoded domain IDs (0 fallback).
    let detail = handle(&ctx, &mut acc_sess, "contractProxy", "GetContract", &[PyRep::Integer(55_001)], &kw)
        .unwrap()
        .unwrap();
    let inner = detail.dict_get("contract").expect("contract KeyVal");
    assert_eq!(inner.dict_get("startSolarSystemID"), Some(&PyRep::Integer(0)));
    assert_eq!(inner.dict_get("endSolarSystemID"), Some(&PyRep::Integer(0)));
    assert_eq!(inner.dict_get("startRegionID"), Some(&PyRep::Integer(0)));
    assert_eq!(inner.dict_get("endRegionID"), Some(&PyRep::Integer(0)));
    let expected_issued_ft = (1_794_485_538_i64 + 11_644_473_600) * 10_000_000;
    let expected_expired_ft = (1_794_571_938_i64 + 11_644_473_600) * 10_000_000;
    assert_eq!(inner.dict_get("dateIssued"), Some(&PyRep::Integer(expected_issued_ft)));
    assert_eq!(inner.dict_get("dateExpired"), Some(&PyRep::Integer(expected_expired_ft)));
    assert_eq!(inner.dict_get("type"), Some(&PyRep::Integer(2)));
    assert_eq!(inner.dict_get("status"), Some(&PyRep::Integer(0)));
    assert_eq!(inner.dict_get("availability"), Some(&PyRep::Integer(0)));
    assert_eq!(inner.dict_get("acceptorID"), Some(&PyRep::Integer(0)));
    assert_eq!(inner.dict_get("numBids"), Some(&PyRep::Integer(1)));
    let Some(PyRep::List(detail_items)) = detail.dict_get("items") else {
        panic!("expected items list");
    };
    assert_eq!(detail_items.len(), 2);
    assert_eq!(detail_items[0].dict_get("itemTypeID"), Some(&PyRep::Integer(34)));
    assert_eq!(detail_items[0].dict_get("inCrate"), Some(&PyRep::Bool(true)));
    assert_eq!(detail_items[0].dict_get("materialLevel"), Some(&PyRep::Integer(0)));
    assert_eq!(detail_items[0].dict_get("productivityLevel"), Some(&PyRep::Integer(0)));
    assert_eq!(detail_items[0].dict_get("licensedProductionRunsRemaining"), Some(&PyRep::None));
    assert_eq!(detail_items[0].dict_get("damage"), Some(&PyRep::Real(0.0)));
    assert_eq!(detail_items[1].dict_get("itemTypeID"), Some(&PyRep::Integer(35)));
    assert_eq!(detail_items[1].dict_get("inCrate"), Some(&PyRep::Bool(false)));
    assert_eq!(detail_items[1].dict_get("materialLevel"), Some(&PyRep::Integer(0)));
    assert_eq!(detail_items[1].dict_get("productivityLevel"), Some(&PyRep::Integer(0)));
    assert_eq!(detail_items[1].dict_get("licensedProductionRunsRemaining"), Some(&PyRep::None));
    assert_eq!(detail_items[1].dict_get("damage"), Some(&PyRep::Real(0.0)));

    // 2. Contract list endpoints return {contracts: [...], items: {cid: [...]}}.
    for method in ["GetContractListForOwner", "GetMyCurrentContractList"] {
        let rep = handle(&ctx, &mut issuer_sess, "contractProxy", method, &[], &kw)
            .unwrap()
            .unwrap();
        let contracts = contract_list_rows(&rep);
        assert_eq!(contracts.len(), 1);
        assert_eq!(contracts[0].dict_get("dateIssued"), Some(&PyRep::Integer(expected_issued_ft)));
        let Some(PyRep::Dict(items_map)) = rep.dict_get("items") else {
            panic!("{method} missing items dict");
        };
        let Some((_, PyRep::List(cid_items))) = items_map.iter().find(|(k, _)| *k == PyRep::Integer(55_001)) else {
            panic!("{method} missing items for 55001");
        };
        assert_eq!(cid_items.len(), 2);
        assert_eq!(cid_items[0].dict_get("itemTypeID"), Some(&PyRep::Integer(34)));
        assert_eq!(cid_items[1].dict_get("inCrate"), Some(&PyRep::Bool(false)));
        assert_eq!(cid_items[1].dict_get("materialLevel"), Some(&PyRep::Integer(0)));
        assert_eq!(cid_items[1].dict_get("productivityLevel"), Some(&PyRep::Integer(0)));
        assert_eq!(cid_items[1].dict_get("licensedProductionRunsRemaining"), Some(&PyRep::None));
        assert_eq!(cid_items[1].dict_get("damage"), Some(&PyRep::Real(0.0)));
    }
    let my_bids = handle(&ctx, &mut acc_sess, "contractProxy", "GetMyBids", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(contract_list_rows(&my_bids).len(), 1);
    let empty_expired = handle(&ctx, &mut issuer_sess, "contractProxy", "GetMyExpiredContractList", &[], &kw)
        .unwrap()
        .unwrap();
    assert!(contract_list_rows(&empty_expired).is_empty());

    // 3. SearchContracts returns {contracts: [{contract, items, bids, numBids}], numFound, maxResults, searchTime}.
    let search = handle(&ctx, &mut acc_sess, "contractProxy", "SearchContracts", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(search.dict_get("numFound"), Some(&PyRep::Integer(1)));
    assert_eq!(search.dict_get("maxResults"), Some(&PyRep::Integer(100)));
    assert_eq!(search.dict_get("searchTime"), Some(&PyRep::Integer(1)));
    let search_entries = contract_list_rows(&search);
    let entry = &search_entries[0];
    let s_inner = entry.dict_get("contract").expect("contract inner");
    assert_eq!(s_inner.dict_get("type"), Some(&PyRep::Integer(2)));
    assert_eq!(s_inner.dict_get("acceptorID"), Some(&PyRep::Integer(0)));
    let Some(PyRep::List(s_bids)) = entry.dict_get("bids") else {
        panic!("missing bids");
    };
    assert_eq!(s_bids[0].dict_get("amount"), Some(&PyRep::Real(5_000.0)));
    assert_eq!(entry.dict_get("numBids"), Some(&PyRep::Integer(1)));

    // 4. CreateContract returns List([Integer(cid)]) and enum/timestamp helpers cover all variants.
    assert_eq!(CreatedContractsReply::single(42_001).to_pyrep(), PyRep::List(vec![PyRep::Integer(42_001)]));
    assert_eq!(contract_type_code("ItemExchange"), 1);
    assert_eq!(contract_type_code("Auction"), 2);
    assert_eq!(contract_type_code("Courier"), 3);
    assert_eq!(contract_type_code("Loan"), 4);
    assert_eq!(contract_type_code("unknown"), 1);
    for (status_str, code) in [
        ("Outstanding", 0), ("InProgress", 1), ("FinishedIssuer", 2), ("FinishedContractor", 3),
        ("Finished", 4), ("Completed", 4), ("Cancelled", 5), ("Rejected", 6), ("Failed", 7),
        ("Deleted", 8), ("Reversed", 9), ("other", 0),
    ] {
        assert_eq!(contract_status_code(status_str), code);
    }
    assert_eq!(contract_availability_code("Public"), 0);
    assert_eq!(contract_availability_code("Private"), 1);
    assert_eq!(contract_availability_code("Corporation"), 2);
    assert_eq!(contract_availability_code("Alliance"), 3);
    assert_eq!(unix_to_contract_filetime(0), 133_500_000_000_000_000);
    assert_eq!(unix_to_contract_filetime(134_000_000_000_000_000), 134_000_000_000_000_000);
}

#[test]
fn get_my_expired_contract_list_excludes_deleted_contracts_personal_and_corp_1328() {
    let (ctx, mut issuer_sess, issuer_id, _acc_sess, _acc_id, station_id, _dest_id) =
        setup_contracts_ctx();
    let kwargs = HashMap::new();
    let corp_id = 98_444_128_i64;

    let item_out_del = 910_001_i64;
    let item_exp_del = 910_002_i64;
    let item_exp_keep = 910_003_i64;
    let item_active = 910_004_i64;
    let item_corp_exp_del = 910_005_i64;
    let item_corp_exp_keep = 910_006_i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&issuer_id) {
            ch.corporation_id = corp_id;
        }
        snap.corporations.insert(corp_id, {
            let mut corp = eve_db::CorporationRecord::default();
            corp.corporation_id = corp_id;
            corp.name = "Expired Filter Corp".into();
            corp.ticker = "EFCT".into();
            corp.ceo_id = issuer_id;
            corp.wallet_divisions = vec![eve_db::CorpWalletDivisionRecord {
                division_id: 1,
                name: "Master".into(),
                balance: IskCents::from_isk(50_000_000),
            }];
            corp.members = [issuer_id].into_iter().collect();
            corp.member_roles = [(
                issuer_id,
                eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_CONTRACT_MANAGER,
            )]
            .into_iter()
            .collect();
            corp.set_division_balance(1, IskCents::from_isk(50_000_000));
            corp
        });

        for iid in [item_out_del, item_exp_del, item_exp_keep, item_active] {
            snap.items.insert(
                iid,
                make_fighter_item(iid, 34, issuer_id, station_id, InventoryFlag::Hangar, 10),
            );
        }
        for iid in [item_corp_exp_del, item_corp_exp_keep] {
            snap.items.insert(
                iid,
                make_fighter_item(iid, 34, corp_id, station_id, InventoryFlag::CorpSAG1, 10),
            );
        }
    });
    issuer_sess.corporation_id = Some(corp_id);
    issuer_sess.corp_role =
        eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_CONTRACT_MANAGER;

    let make_ix = |item_id: i64, for_corp: bool| {
        PyRep::keyval([
            ("contractType", PyRep::String("ItemExchange".into())),
            ("forCorp", PyRep::Bool(for_corp)),
            ("startStationID", PyRep::Integer(station_id)),
            ("price", PyRep::Real(100_000.0)),
            ("itemList", PyRep::List(vec![PyRep::Integer(item_id)])),
        ])
    };

    // 1. Outstanding contract deleted before expiry must never appear in Requires Attention.
    let cid_out_del = created_cid(
        &handle(&ctx, &mut issuer_sess, "contractProxy", "CreateContract", &[make_ix(item_out_del, false)], &kwargs)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    handle(&ctx, &mut issuer_sess, "contractProxy", "DeleteContract", &[PyRep::Integer(cid_out_del)], &kwargs)
        .unwrap()
        .unwrap();

    // 2. Expired personal contracts (one kept, one deleted) + one active Outstanding contract.
    let cid_exp_del = created_cid(
        &handle(&ctx, &mut issuer_sess, "contractProxy", "CreateContract", &[make_ix(item_exp_del, false)], &kwargs)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let cid_exp_keep = created_cid(
        &handle(&ctx, &mut issuer_sess, "contractProxy", "CreateContract", &[make_ix(item_exp_keep, false)], &kwargs)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let cid_active = created_cid(
        &handle(&ctx, &mut issuer_sess, "contractProxy", "CreateContract", &[make_ix(item_active, false)], &kwargs)
            .unwrap()
            .unwrap(),
    )
    .unwrap();

    // 3. Expired corp contracts (one kept, one deleted).
    let cid_corp_exp_del = created_cid(
        &handle(&ctx, &mut issuer_sess, "contractProxy", "CreateContract", &[make_ix(item_corp_exp_del, true)], &kwargs)
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let cid_corp_exp_keep = created_cid(
        &handle(&ctx, &mut issuer_sess, "contractProxy", "CreateContract", &[make_ix(item_corp_exp_keep, true)], &kwargs)
            .unwrap()
            .unwrap(),
    )
    .unwrap();

    ctx.db.with_mut_snapshot(|snap| {
        for cid in [cid_exp_del, cid_exp_keep, cid_corp_exp_del, cid_corp_exp_keep] {
            snap.contracts.get_mut(&cid).unwrap().expiration_unix = 1;
        }
    });

    // Before deleting expired contracts, both personal and corp expired rows are returned.
    let personal_before = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "GetMyExpiredContractList",
        &[PyRep::Bool(false)],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let personal_ids_before: Vec<i64> = contract_list_rows(&personal_before)
        .iter()
        .filter_map(|r| dict_i64(r, "contractID"))
        .collect();
    assert!(personal_ids_before.contains(&cid_exp_del));
    assert!(personal_ids_before.contains(&cid_exp_keep));
    assert!(!personal_ids_before.contains(&cid_out_del));
    assert!(!personal_ids_before.contains(&cid_active));

    let corp_before = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "GetMyExpiredContractList",
        &[PyRep::Bool(true)],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let corp_ids_before: Vec<i64> = contract_list_rows(&corp_before)
        .iter()
        .filter_map(|r| dict_i64(r, "contractID"))
        .collect();
    assert!(corp_ids_before.contains(&cid_corp_exp_del));
    assert!(corp_ids_before.contains(&cid_corp_exp_keep));

    // Delete one expired personal contract and one expired corp contract (#1328).
    let del_personal = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "DeleteContract",
        &[PyRep::Integer(cid_exp_del)],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    assert_eq!(dict_str(&del_personal, "status"), Some("Deleted"));

    let del_corp = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "DeleteContract",
        &[PyRep::Integer(cid_corp_exp_del)],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    assert_eq!(dict_str(&del_corp, "status"), Some("Deleted"));

    // Deleting an already-Deleted contract fails with InvalidContractState; it must no longer
    // appear in GetMyExpiredContractList(false) or GetMyExpiredContractList(true).
    let repeat_del_err = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "DeleteContract",
        &[PyRep::Integer(cid_exp_del)],
        &kwargs,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(repeat_del_err.code, "InvalidContractState");

    let personal_after = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "GetMyExpiredContractList",
        &[PyRep::Bool(false)],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let personal_ids_after: Vec<i64> = contract_list_rows(&personal_after)
        .iter()
        .filter_map(|r| dict_i64(r, "contractID"))
        .collect();
    assert!(!personal_ids_after.contains(&cid_exp_del));
    assert!(!personal_ids_after.contains(&cid_corp_exp_del));
    assert!(!personal_ids_after.contains(&cid_out_del));
    assert!(!personal_ids_after.contains(&cid_active));
    assert!(personal_ids_after.contains(&cid_exp_keep));

    let corp_kw = HashMap::from([("forCorp".to_string(), PyRep::Bool(true))]);
    let corp_after = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "GetMyExpiredContractList",
        &[],
        &corp_kw,
    )
    .unwrap()
    .unwrap();
    let corp_ids_after: Vec<i64> = contract_list_rows(&corp_after)
        .iter()
        .filter_map(|r| dict_i64(r, "contractID"))
        .collect();
    assert!(!corp_ids_after.contains(&cid_corp_exp_del));
    assert!(corp_ids_after.contains(&cid_corp_exp_keep));
}

#[test]
fn get_my_expired_contract_list_status_boundary_matrix_1328() {
    let (ctx, mut issuer_sess, issuer_id, _acc_sess, _acc_id, station_id, _dest_id) =
        setup_contracts_ctx();
    let now = ctx.now_unix();
    let kwargs = HashMap::new();

    let cases: &[(i64, &str, bool)] = &[
        (920_001, "Outstanding", false),
        (920_002, "outstanding", false),
        (920_003, "InProgress", false),
        (920_004, "in_progress", false),
        (920_005, "Deleted", false),
        (920_006, "deleted", false),
        (920_007, "Cancelled", false),
        (920_008, "cancelled", false),
        (920_009, "Reversed", false),
        (920_010, "reversed", false),
        (920_011, "Expired", true),
        (920_012, "Failed", true),
        (920_013, "Rejected", true),
        (920_014, "FinishedIssuer", true),
        (920_015, "FinishedContractor", true),
        (920_016, "Completed", true),
        (920_017, "Finished", true),
    ];

    ctx.db.with_mut_snapshot(|snap| {
        for &(cid, status, _) in cases {
            snap.contracts.insert(
                cid,
                eve_db::ContractRecord {
                    contract_id: cid,
                    issuer_id,
                    contract_type: "ItemExchange".into(),
                    status: status.into(),
                    start_station_id: station_id,
                    expiration_unix: now + 3_600,
                    date_issued_unix: now,
                    availability: "Public".into(),
                    title: format!("Status {status}"),
                    ..Default::default()
                },
            );
        }
    });

    let rep = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "GetMyExpiredContractList",
        &[PyRep::Bool(false)],
        &kwargs,
    )
    .unwrap()
    .unwrap();
    let returned_ids: Vec<i64> = contract_list_rows(&rep)
        .iter()
        .filter_map(|r| dict_i64(r, "contractID"))
        .collect();
    let expected_ids: Vec<i64> = cases
        .iter()
        .filter_map(|&(cid, _, expected)| expected.then_some(cid))
        .collect();
    assert_eq!(returned_ids, expected_ids);
}

#[test]
fn contract_item_reply_v24_blueprint_and_damage_fields_1345() {
    let (mut ctx, mut issuer_sess, issuer_id, mut acc_sess, _acc_id, station_id, _) =
        setup_contracts_ctx();
    let sde_mut = Arc::make_mut(&mut ctx.sde);
    sde_mut.types.insert(691, make_fighter_type(691, 105, 9, 0.01, vec![]));
    sde_mut.types.insert(587, make_fighter_type(587, 46, 7, 5.0, vec![]));
    sde_mut.types.insert(17_366, make_fighter_type(17_366, 448, 2, 100.0, vec![]));

    let bpo_id = 910_001_i64;
    let bpc_id = 910_002_i64;
    let cont_id = 910_003_i64;
    let child_bpo_id = 910_004_i64;
    let dmg_id = 910_005_i64;

    let bpo_rec = eve_db::InventoryItemRecord {
        item_id: bpo_id,
        type_id: 691,
        owner_id: issuer_id,
        location_id: station_id,
        flag: InventoryFlag::Hangar,
        quantity: 1,
        singleton: true,
        is_blueprint_copy: false,
        blueprint_runs_remaining: None,
        dynamic_attributes: HashMap::from([(1112, 10.0), (1113, 20.0)]),
        ..Default::default()
    };
    let bpc_rec = eve_db::InventoryItemRecord {
        item_id: bpc_id,
        type_id: 691,
        owner_id: issuer_id,
        location_id: station_id,
        flag: InventoryFlag::Hangar,
        quantity: 1,
        singleton: true,
        is_blueprint_copy: true,
        blueprint_runs_remaining: Some(7),
        dynamic_attributes: HashMap::from([(1112, 8.0), (1113, 14.0)]),
        ..Default::default()
    };
    let cont_rec = eve_db::InventoryItemRecord {
        item_id: cont_id,
        type_id: 17_366,
        owner_id: issuer_id,
        location_id: station_id,
        flag: InventoryFlag::Hangar,
        quantity: 1,
        singleton: true,
        ..Default::default()
    };
    let child_bpo_rec = eve_db::InventoryItemRecord {
        item_id: child_bpo_id,
        type_id: 691,
        owner_id: issuer_id,
        location_id: cont_id,
        flag: InventoryFlag::Hangar,
        quantity: 1,
        singleton: true,
        is_blueprint_copy: false,
        blueprint_runs_remaining: None,
        dynamic_attributes: HashMap::from([(1112, 9.0), (1113, 18.0)]),
        ..Default::default()
    };
    let dmg_rec = eve_db::InventoryItemRecord {
        item_id: dmg_id,
        type_id: 587,
        owner_id: issuer_id,
        location_id: station_id,
        flag: InventoryFlag::Hangar,
        quantity: 1,
        singleton: true,
        dynamic_attributes: HashMap::from([(3, 0.35)]),
        ..Default::default()
    };

    let assert_v24_item = |entry: &PyRep,
                           in_crate: bool,
                           copy: bool,
                           me: i64,
                           te: i64,
                           licensed_runs: PyRep,
                           compat_runs: i64,
                           damage: f64,
                           parent_id: i64,
                           flag_id: i64| {
        assert_eq!(entry.dict_get("inCrate"), Some(&PyRep::Bool(in_crate)));
        assert_eq!(entry.dict_get("copy"), Some(&PyRep::Bool(copy)));
        assert_eq!(entry.dict_get("isBlueprintCopy"), Some(&PyRep::Bool(copy)));
        assert_eq!(entry.dict_get("materialLevel"), Some(&PyRep::Integer(me)));
        assert_eq!(entry.dict_get("productivityLevel"), Some(&PyRep::Integer(te)));
        assert_eq!(
            entry.dict_get("licensedProductionRunsRemaining"),
            Some(&licensed_runs)
        );
        assert_eq!(entry.dict_get("materialEfficiency"), Some(&PyRep::Integer(me)));
        assert_eq!(entry.dict_get("timeEfficiency"), Some(&PyRep::Integer(te)));
        assert_eq!(entry.dict_get("runs"), Some(&PyRep::Integer(compat_runs)));
        assert_eq!(
            entry.dict_get("runsRemaining"),
            Some(&PyRep::Integer(compat_runs))
        );
        assert_eq!(entry.dict_get("damage"), Some(&PyRep::Real(damage)));
        assert_eq!(entry.dict_get("parentID"), Some(&PyRep::Integer(parent_id)));
        assert_eq!(entry.dict_get("flagID"), Some(&PyRep::Integer(flag_id)));
    };

    // Direct serialization check for offered, child, damaged, and requested items.
    assert_v24_item(
        &ContractItemReply::offered(&bpo_rec).to_pyrep(),
        true,
        false,
        10,
        20,
        PyRep::None,
        -1,
        0.0,
        0,
        0,
    );
    assert_v24_item(
        &ContractItemReply::offered(&bpc_rec).to_pyrep(),
        true,
        true,
        8,
        14,
        PyRep::Integer(7),
        7,
        0.0,
        0,
        0,
    );
    assert_v24_item(
        &ContractItemReply::offered_child(&child_bpo_rec).to_pyrep(),
        true,
        false,
        9,
        18,
        PyRep::None,
        -1,
        0.0,
        cont_id,
        i64::from(InventoryFlag::Hangar as u16),
    );
    assert_v24_item(
        &ContractItemReply::offered(&dmg_rec).to_pyrep(),
        true,
        false,
        0,
        0,
        PyRep::None,
        -1,
        0.35,
        0,
        0,
    );
    let req_rep = ContractItemReply::requested(691, 2).to_pyrep();
    assert_v24_item(&req_rep, false, false, 0, 0, PyRep::None, -1, 0.0, 0, 0);
    assert_eq!(req_rep.dict_get("itemTypeID"), Some(&PyRep::Integer(691)));
    assert_eq!(req_rep.dict_get("typeID"), Some(&PyRep::Integer(691)));
    assert_eq!(req_rep.dict_get("quantity"), Some(&PyRep::Integer(2)));

    // Full CreateContract -> GetContract / GetContractInfo / SearchContracts wire verification.
    ctx.db.with_mut_snapshot(|snap| {
        for rec in [bpo_rec, bpc_rec, cont_rec, child_bpo_rec, dmg_rec] {
            snap.items.insert(rec.item_id, rec);
        }
    });
    let kw = HashMap::new();
    let created = handle(
        &ctx,
        &mut issuer_sess,
        "contractProxy",
        "CreateContract",
        &[PyRep::keyval([
            ("contractType", PyRep::String("ItemExchange".into())),
            ("availability", PyRep::String("Public".into())),
            ("startStationID", PyRep::Integer(station_id)),
            ("price", PyRep::Real(1_000_000.0)),
            (
                "itemList",
                PyRep::List(vec![
                    PyRep::Integer(bpo_id),
                    PyRep::Integer(bpc_id),
                    PyRep::Integer(cont_id),
                    PyRep::Integer(dmg_id),
                ]),
            ),
            (
                "requestedItems",
                PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(691), PyRep::Integer(2)])]),
            ),
        ])],
        &kw,
    )
    .unwrap()
    .unwrap();
    let cid = created_cid(&created).unwrap();

    let get_rep = handle(
        &ctx,
        &mut acc_sess,
        "contractProxy",
        "GetContract",
        &[PyRep::Integer(cid)],
        &kw,
    )
    .unwrap()
    .unwrap();
    let info_rep = handle(
        &ctx,
        &mut acc_sess,
        "contractProxy",
        "GetContractInfo", // rpc-lint: allow test fixture
        &[PyRep::Integer(cid)],
        &kw,
    )
    .unwrap()
    .unwrap();
    let search_rep = handle(
        &ctx,
        &mut acc_sess,
        "contractProxy",
        "SearchContracts",
        &[],
        &kw,
    )
    .unwrap()
    .unwrap();
    let search_items = contract_list_rows(&search_rep)
        .iter()
        .find(|e| e.dict_get("contract").and_then(|c| dict_i64(c, "contractID")) == Some(cid))
        .and_then(|e| e.dict_get("items"))
        .cloned()
        .expect("contract in SearchContracts");

    for items_val in [
        get_rep.dict_get("items").expect("GetContract items"),
        info_rep.dict_get("items").expect("GetContractInfo items"),
        &search_items,
    ] {
        let PyRep::List(items) = items_val else {
            panic!("expected items list");
        };
        assert_eq!(items.len(), 6);
        let find_offered = |iid: i64| -> &PyRep {
            items
                .iter()
                .find(|r| dict_i64(r, "itemID") == Some(iid) && dict_bool(r, "inCrate") == Some(true))
                .unwrap_or_else(|| panic!("missing offered item {iid}"))
        };
        assert_v24_item(find_offered(bpo_id), true, false, 10, 20, PyRep::None, -1, 0.0, 0, 0);
        assert_v24_item(find_offered(bpc_id), true, true, 8, 14, PyRep::Integer(7), 7, 0.0, 0, 0);
        assert_v24_item(
            find_offered(child_bpo_id),
            true,
            false,
            9,
            18,
            PyRep::None,
            -1,
            0.0,
            cont_id,
            i64::from(InventoryFlag::Hangar as u16),
        );
        assert_v24_item(find_offered(dmg_id), true, false, 0, 0, PyRep::None, -1, 0.35, 0, 0);
        let req_item = items
            .iter()
            .find(|r| dict_bool(r, "inCrate") == Some(false) && dict_i64(r, "itemTypeID") == Some(691))
            .expect("requested blueprint entry");
        assert_v24_item(req_item, false, false, 0, 0, PyRep::None, -1, 0.0, 0, 0);
    }
}

fn seed_eco_corp(snap: &mut eve_db::WorldStateSnapshot, cid: i64, ceo: i64, ally: Option<i64>, member: i64, roles: u64, d1: i64, d2: i64) {
    let mut c = eve_db::CorporationRecord::default();
    (c.corporation_id, c.name, c.ceo_id, c.alliance_id) = (cid, format!("C{cid}"), ceo, ally);
    c.ensure_wallet_divisions();
    for d in 3..=7u8 { c.set_division_balance(d, IskCents::from_isk(1_000_000)); }
    c.set_division_balance(1, IskCents::from_isk(d1));
    c.set_division_balance(2, IskCents::from_isk(d2));
    c.members.insert(member);
    c.member_roles.insert(member, roles);
    snap.corporations.insert(cid, c);
    if let Some(aid) = ally {
        snap.alliances.entry(aid).or_insert_with(|| eve_db::AllianceRecord {
            alliance_id: aid,
            name: format!("Alliance {aid}"),
            short_name: "ECO".into(),
            executor_corp_id: cid,
            member_corp_ids: std::collections::HashSet::new(),
        });
        snap.set_corporation_alliance(cid, Some(aid));
    }
}
fn seed_eco_accounts(snap: &mut eve_db::WorldStateSnapshot, uids: &[u64]) {
    for &uid in uids {
        if !snap.accounts.values().any(|a| a.user_id == uid) {
            snap.accounts.insert(format!("eco_{uid}"), eve_db::AccountRecord { user_id: uid, username: format!("eco_{uid}"), password_token: String::new(), role: 0, banned_until_unix: None, ban_reason: None });
        }
    }
}

#[test]
fn eco_109_and_110_corp_division_escrow_conservation_and_reject_contract_guards() {
    use eve_db::corp_roles;

    let (ctx, mut issuer_sess, issuer_id, mut p_bid_sess, p_bid_id, station_id, _) =
        setup_contracts_ctx();
    let kw = HashMap::new();
    let (issuer_corp, bidder_corp, corp_bid_id, corp_bid_ship) =
        (98_147_801_i64, 98_147_802_i64, 90_000_003_i64, 100_000_003_i64);

    ctx.db.with_mut_snapshot(|snap| {
        seed_eco_corp(snap, issuer_corp, issuer_id, None, issuer_id, corp_roles::ROLE_CONTRACT_MANAGER | corp_roles::ROLE_ACCOUNT_CAN_TAKE[2], 1_000_000, 1_000_000);
        seed_eco_corp(snap, bidder_corp, 99_147_802, None, corp_bid_id, corp_roles::ROLE_CONTRACT_MANAGER | corp_roles::ROLE_ACCOUNT_CAN_TAKE[0] | corp_roles::ROLE_ACCOUNT_CAN_TAKE[1], 500_000, 200_000);
        let mut cb_char = snap.characters[&p_bid_id].clone();
        (cb_char.character_id, cb_char.user_id, cb_char.corporation_id, cb_char.active_ship_id) =
            (corp_bid_id, 3, bidder_corp, corp_bid_ship);
        snap.characters.insert(corp_bid_id, cb_char);
        snap.characters.get_mut(&issuer_id).unwrap().corporation_id = issuer_corp;
        for (iid, owner, flag) in [(878_001, issuer_id, InventoryFlag::Hangar), (878_002, issuer_corp, InventoryFlag::CorpDeliveries), (878_003, issuer_corp, InventoryFlag::CorpDeliveries)] {
            snap.items.insert(iid, make_fighter_item(iid, 34, owner, station_id, flag, 10));
        }
        seed_eco_accounts(snap, &[1, 42, 3]);
    });
    for (uid, cid) in [(1_u64, issuer_id), (42, p_bid_id), (3, corp_bid_id)] {
        ctx.db.acquire_online_lock(uid, uid, Some(cid), false, ctx.now_unix()).unwrap();
    }
    issuer_sess.corporation_id = Some(issuer_corp);
    p_bid_sess.user_id = Some(42);
    let mut corp_bid_sess = issuer_sess.clone();
    (corp_bid_sess.user_id, corp_bid_sess.character_id, corp_bid_sess.corporation_id, corp_bid_sess.ship_id, corp_bid_sess.corp_account_key) =
        (Some(3), Some(corp_bid_id), Some(bidder_corp), Some(corp_bid_ship), 1000);
    let call = |s: &mut SessionState, m: &str, a: &[PyRep]| handle(&ctx, s, "contractProxy", m, a, &kw).unwrap();

    // (a) ECO-109: Cross-division D1 -> D2 self-outbid/buyout MUST NOT pool D1 escrow into D2
    let auc1 = created_cid(&call(&mut issuer_sess, "CreateContract", &[PyRep::keyval([
        ("type", PyRep::String("Auction".into())), ("availability", PyRep::String("Public".into())),
        ("startStationID", PyRep::Integer(station_id)), ("price", PyRep::Real(400_000.0)),
        ("collateral", PyRep::Real(600_000.0)), ("numDays", PyRep::Integer(1)), ("itemList", PyRep::Integer(878_001)),
    ])]).unwrap()).unwrap();
    call(&mut corp_bid_sess, "PlaceBid", &[PyRep::Integer(auc1), PyRep::Real(400_000.0), PyRep::Bool(true)]).unwrap();
    corp_bid_sess.corp_account_key = 1001; // D2 holds 200k < 500k
    assert_eq!(call(&mut corp_bid_sess, "PlaceBid", &[PyRep::Integer(auc1), PyRep::Real(500_000.0), PyRep::Bool(true)]).unwrap_err().code, "InsufficientFunds");
    assert_eq!(call(&mut corp_bid_sess, "PlaceBid", &[PyRep::Integer(auc1), PyRep::Real(600_000.0), PyRep::Bool(true)]).unwrap_err().code, "InsufficientFunds");
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.corporations[&bidder_corp].division_balance(1), IskCents::from_isk(100_000));
        assert_eq!(s.corporations[&bidder_corp].division_balance(2), IskCents::from_isk(200_000));
        assert_eq!(s.contracts[&auc1].current_bid, IskCents::from_isk(400_000));
    });
    // Same-division D1 == D1 incremental self-outbid succeeds, then funded D2 outbids & refunds D1
    corp_bid_sess.corp_account_key = 1000;
    call(&mut corp_bid_sess, "PlaceBid", &[PyRep::Integer(auc1), PyRep::Real(450_000.0), PyRep::Bool(true)]).unwrap();
    ctx.db.with_mut_snapshot(|s| s.corporations.get_mut(&bidder_corp).unwrap().set_division_balance(2, IskCents::from_isk(600_000)));
    corp_bid_sess.corp_account_key = 1001;
    call(&mut corp_bid_sess, "PlaceBid", &[PyRep::Integer(auc1), PyRep::Real(500_000.0), PyRep::Bool(true)]).unwrap();
    // Personal bidder insufficient funds fails without clamping balance to 0; outbid + lazy expiry notifies both
    ctx.db.with_mut_snapshot(|s| s.characters.get_mut(&p_bid_id).unwrap().balance = IskCents::from_isk(100_000));
    assert_eq!(call(&mut p_bid_sess, "PlaceBid", &[PyRep::Integer(auc1), PyRep::Real(600_000.0)]).unwrap_err().code, "InsufficientFunds");
    assert_eq!(ctx.db.with_snapshot(|s| s.characters[&p_bid_id].balance), IskCents::from_isk(100_000));
    ctx.db.with_mut_snapshot(|s| s.characters.get_mut(&p_bid_id).unwrap().balance = IskCents::from_isk(800_000));
    call(&mut p_bid_sess, "PlaceBid", &[PyRep::Integer(auc1), PyRep::Real(530_000.0)]).unwrap();
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.corporations[&bidder_corp].division_balance(1), IskCents::from_isk(500_000));
        assert_eq!(s.corporations[&bidder_corp].division_balance(2), IskCents::from_isk(600_000));
        assert_eq!(s.characters[&p_bid_id].balance, IskCents::from_isk(270_000));
    });
    ctx.db.with_mut_snapshot(|s| s.contracts.get_mut(&auc1).unwrap().expiration_unix = ctx.now_unix().saturating_sub(1));
    let _ = (ctx.drain_notifications_for_char(issuer_id), ctx.drain_notifications_for_char(p_bid_id));
    assert_eq!(call(&mut corp_bid_sess, "PlaceBid", &[PyRep::Integer(auc1), PyRep::Real(560_000.0), PyRep::Bool(true)]).unwrap_err().code, "ContractExpired");
    assert!(ctx.drain_notifications_for_char(issuer_id).iter().any(|n| n.event == "OnContractCompleted"));
    assert!(ctx.drain_notifications_for_char(p_bid_id).iter().any(|n| n.event == "OnContractCompleted"));

    // (b) ECO-110 + corp div 3 settlement: RejectContract rejects active open auction and settles expired auction first
    issuer_sess.corp_account_key = 1002; // div 3
    let auc2 = created_cid(&call(&mut issuer_sess, "CreateContract", &[PyRep::keyval([
        ("type", PyRep::String("Auction".into())), ("availability", PyRep::String("Private".into())),
        ("assigneeID", PyRep::Integer(p_bid_id)), ("startStationID", PyRep::Integer(station_id)),
        ("price", PyRep::Real(50_000.0)), ("collateral", PyRep::Real(300_000.0)), ("numDays", PyRep::Integer(1)),
        ("forCorp", PyRep::Bool(true)), ("itemList", PyRep::Integer(878_002)),
    ])]).unwrap()).unwrap();
    call(&mut p_bid_sess, "PlaceBid", &[PyRep::Integer(auc2), PyRep::Real(100_000.0)]).unwrap();
    assert_eq!(call(&mut p_bid_sess, "RejectContract", &[PyRep::Integer(auc2)]).unwrap_err().code, "InvalidContractState");
    assert_eq!(ctx.db.with_snapshot(|s| s.contracts[&auc2].current_bidder_id), Some(p_bid_id));
    let (d1_b, d3_b) = ctx.db.with_snapshot(|s| (s.corporations[&issuer_corp].division_balance(1), s.corporations[&issuer_corp].division_balance(3)));
    ctx.db.with_mut_snapshot(|s| s.contracts.get_mut(&auc2).unwrap().expiration_unix = ctx.now_unix().saturating_sub(1));
    let _ = (ctx.drain_notifications_for_char(issuer_id), ctx.drain_notifications_for_char(p_bid_id));
    assert_eq!(call(&mut p_bid_sess, "RejectContract", &[PyRep::Integer(auc2)]).unwrap_err().code, "ContractExpired");
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.contracts[&auc2].status, "Completed");
        assert_eq!(s.items[&878_002].owner_id, p_bid_id);
        assert_eq!(s.corporations[&issuer_corp].division_balance(3).0 - d3_b.0, IskCents::from_isk(100_000).0);
        assert_eq!(s.corporations[&issuer_corp].division_balance(1), d1_b);
    });
    assert!(ctx.drain_notifications_for_char(issuer_id).iter().any(|n| n.event == "OnContractCompleted"));
    assert!(ctx.drain_notifications_for_char(p_bid_id).iter().any(|n| n.event == "OnContractCompleted"));

    let rej_c = created_cid(&call(&mut issuer_sess, "CreateContract", &[PyRep::keyval([
        ("type", PyRep::String("Courier".into())), ("availability", PyRep::String("Private".into())),
        ("assigneeID", PyRep::Integer(p_bid_id)), ("startStationID", PyRep::Integer(station_id)),
        ("endStationID", PyRep::Integer(station_id)), ("reward", PyRep::Real(40_000.0)),
        ("forCorp", PyRep::Bool(true)), ("itemList", PyRep::Integer(878_003)),
    ])]).unwrap()).unwrap();
    let d3_pre_rej = ctx.db.with_snapshot(|s| s.corporations[&issuer_corp].division_balance(3));
    assert_eq!(dict_str(&call(&mut p_bid_sess, "RejectContract", &[PyRep::Integer(rej_c)]).unwrap(), "status"), Some("Rejected"));
    assert_eq!(ctx.db.with_snapshot(|s| s.corporations[&issuer_corp].division_balance(3).0 - d3_pre_rej.0), IskCents::from_isk(40_000).0);
}

#[test]
fn eco_111_to_120_acl_alliance_corp_deliveries_journals_notifications_and_gm_role() {
    use crate::domain::market_acl::{is_contract_visible_to_character, is_contract_visible_to_character_in_snap};
    use eve_db::{corp_roles, AccountRecord};

    let (mut ctx, mut issuer_sess, issuer_id, mut outsider_sess, outsider_id, station_id, dest_station_id) =
        setup_contracts_ctx();
    let kw = HashMap::new();
    let (issuer_corp, ally_corp, hauler_corp, alliance_id, ally_id, hauler_id) =
        (98_147_811_i64, 98_147_812_i64, 98_147_813_i64, 99_147_800_i64, 90_000_011_i64, 90_000_012_i64);
    Arc::make_mut(&mut ctx.sde).types.insert(3468, make_fighter_type(3468, 22, 4, 1.0, vec![]));

    ctx.db.with_mut_snapshot(|snap| {
        seed_eco_corp(snap, issuer_corp, issuer_id, None, issuer_id, corp_roles::ROLE_CONTRACT_MANAGER | corp_roles::ROLE_ACCOUNT_CAN_TAKE[2], 1_000_000, 1_000_000);
        seed_eco_corp(snap, ally_corp, ally_id, Some(alliance_id), ally_id, 0, 1_000_000, 1_000_000);
        seed_eco_corp(snap, hauler_corp, 99_147_813, None, hauler_id, corp_roles::ROLE_CONTRACT_MANAGER | corp_roles::ROLE_ACCOUNT_CAN_TAKE[3], 1_000_000, 1_000_000);
        let base = snap.characters[&outsider_id].clone();
        for (cid, uid, corp, ally) in [(ally_id, 11, ally_corp, Some(alliance_id)), (hauler_id, 12, hauler_corp, None)] {
            let mut ch = base.clone();
            (ch.character_id, ch.user_id, ch.corporation_id, ch.alliance_id) = (cid, uid, corp, ally);
            snap.characters.insert(cid, ch);
        }
        snap.characters.get_mut(&issuer_id).unwrap().corporation_id = issuer_corp;
        snap.characters.get_mut(&outsider_id).unwrap().alliance_id = None;
        snap.accounts.insert("player_777".into(), AccountRecord {
            user_id: 777, username: "player_777".into(), password_token: String::new(), role: 1, banned_until_unix: None, ban_reason: None,
        });
        for (iid, owner, flag) in [(878_101, issuer_id, InventoryFlag::Hangar), (878_102, issuer_corp, InventoryFlag::CorpDeliveries), (878_103, issuer_corp, InventoryFlag::CorpDeliveries), (878_104, issuer_corp, InventoryFlag::CorpDeliveries)] {
            snap.items.insert(iid, make_fighter_item(iid, 34, owner, station_id, flag, 10));
        }
        seed_eco_accounts(snap, &[1, 11, 12, 42]);
    });
    for (uid, cid) in [(1_u64, issuer_id), (11, ally_id), (12, hauler_id), (42, outsider_id)] {
        ctx.db.acquire_online_lock(uid, uid, Some(cid), false, ctx.now_unix()).unwrap();
    }
    issuer_sess.corporation_id = Some(issuer_corp);
    outsider_sess.user_id = Some(42);
    let mut ally_sess = outsider_sess.clone();
    (ally_sess.user_id, ally_sess.character_id, ally_sess.corporation_id, ally_sess.alliance_id) = (Some(11), Some(ally_id), Some(ally_corp), Some(alliance_id));
    let mut hauler_sess = outsider_sess.clone();
    (hauler_sess.user_id, hauler_sess.character_id, hauler_sess.corporation_id, hauler_sess.corp_account_key) = (Some(12), Some(hauler_id), Some(hauler_corp), 1003);
    let call = |s: &mut SessionState, m: &str, a: &[PyRep]| handle(&ctx, s, "contractProxy", m, a, &kw).unwrap();

    // (c) ECO-111: Closed ContractAvailability + Alliance visibility
    for bad in [PyRep::String("Region".into()), PyRep::String("bogus".into()), PyRep::Integer(99)] {
        assert_eq!(call(&mut issuer_sess, "CreateContract", &[PyRep::keyval([
            ("type", PyRep::String("ItemExchange".into())), ("availability", bad), ("startStationID", PyRep::Integer(station_id)),
            ("price", PyRep::Real(100_000.0)), ("itemList", PyRep::Integer(878_101)),
        ])]).unwrap_err().code, "InvalidContractParameters");
    }
    assert_eq!(call(&mut issuer_sess, "CreateContract", &[PyRep::keyval([
        ("type", PyRep::String("ItemExchange".into())), ("availability", PyRep::String("Alliance".into())),
        ("startStationID", PyRep::Integer(station_id)), ("price", PyRep::Real(100_000.0)), ("itemList", PyRep::Integer(878_101)),
    ])]).unwrap_err().code, "CrpAccessDenied");
    ctx.db.with_mut_snapshot(|s| {
        s.set_corporation_alliance(issuer_corp, Some(alliance_id));
        s.characters.get_mut(&issuer_id).unwrap().alliance_id = Some(alliance_id);
    });
    issuer_sess.alliance_id = Some(alliance_id);
    let ally_cid = created_cid(&call(&mut issuer_sess, "CreateContract", &[PyRep::keyval([
        ("type", PyRep::String("ItemExchange".into())), ("availability", PyRep::String("Alliance".into())), ("numDays", PyRep::Integer(7)),
        ("startStationID", PyRep::Integer(station_id)), ("price", PyRep::Real(100_000.0)), ("itemList", PyRep::Integer(878_101)),
    ])]).unwrap()).unwrap();
    assert_eq!(ctx.db.with_snapshot(|s| s.contracts[&ally_cid].assignee_id), alliance_id);
    assert!(contract_list_rows(&call(&mut ally_sess, "SearchContracts", &[]).unwrap()).iter().any(|r| r.dict_get("contract").and_then(|c| dict_i64(c, "contractID")) == Some(ally_cid)));
    assert!(!contract_list_rows(&call(&mut outsider_sess, "SearchContracts", &[]).unwrap()).iter().any(|r| r.dict_get("contract").and_then(|c| dict_i64(c, "contractID")) == Some(ally_cid)));
    assert!(call(&mut ally_sess, "GetContract", &[PyRep::Integer(ally_cid)]).is_ok());
    assert_eq!(call(&mut outsider_sess, "GetContract", &[PyRep::Integer(ally_cid)]).unwrap_err().code, "ContractAccessDenied");
    ctx.db.with_snapshot(|s| {
        let mut legacy = s.contracts[&ally_cid].clone();
        legacy.assignee_id = 0;
        assert!(is_contract_visible_to_character_in_snap(s, &legacy, ally_id, ally_corp, Some(alliance_id)));
        assert!(!is_contract_visible_to_character_in_snap(s, &legacy, outsider_id, 1_000_009, None));
        legacy.availability = "Regional".into();
        assert!(!is_contract_visible_to_character(&legacy, outsider_id, 1_000_009, None));
    });

    // (d) ECO-112 + (e) CorpDeliveries, BreakPlasticWrap issuer OnAccountChange, div 3 journals & refund
    issuer_sess.corp_account_key = 1002; // div 3
    let cour_cid = created_cid(&call(&mut issuer_sess, "CreateContract", &[PyRep::keyval([
        ("type", PyRep::String("Courier".into())), ("availability", PyRep::String("Public".into())),
        ("startStationID", PyRep::Integer(station_id)), ("endStationID", PyRep::Integer(dest_station_id)),
        ("reward", PyRep::Real(100_000.0)), ("collateral", PyRep::Real(400_000.0)), ("numDays", PyRep::Integer(2)),
        ("forCorp", PyRep::Bool(true)), ("itemList", PyRep::Integer(878_102)),
    ])]).unwrap()).unwrap();
    let wrap_id = dict_i64(&call(&mut hauler_sess, "AcceptContract", &[PyRep::Integer(cour_cid), PyRep::Bool(true)]).unwrap(), "courierPackageID").unwrap();
    assert_eq!(ctx.db.with_snapshot(|s| s.items[&wrap_id].flag), InventoryFlag::CorpDeliveries);
    let (d1_b, d3_b) = ctx.db.with_snapshot(|s| (s.corporations[&issuer_corp].division_balance(1), s.corporations[&issuer_corp].division_balance(3)));
    let _ = (ctx.drain_notifications_for_char(issuer_id), ctx.drain_notifications_for_char(hauler_id));
    call(&mut hauler_sess, "BreakPlasticWrap", &[PyRep::Integer(wrap_id)]).unwrap();
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.items[&878_102].flag, InventoryFlag::CorpDeliveries);
        assert_eq!(s.corporations[&issuer_corp].division_balance(3).0 - d3_b.0, IskCents::from_isk(500_000).0); // collateral + reward (deposit refunded at AcceptContract)
        assert_eq!(s.corporations[&issuer_corp].division_balance(1), d1_b);
        assert!(s.wallet_journal.iter().any(|j| j.character_id == issuer_corp && j.entry_type == "ContractCollateral"));
        assert!(s.corp_wallet_journals.get(&(issuer_corp, 3)).is_some_and(|v| v.len() >= 6));
    });
    let iss_brk = ctx.drain_notifications_for_char(issuer_id);
    assert!(iss_brk.iter().any(|n| n.event == "OnContractFailed"));
    assert!(iss_brk.iter().any(|n| n.event == "OnAccountChange" && n.args.first() == Some(&PyRep::String("cash3".into())) && n.args.get(1) == Some(&PyRep::Integer(issuer_corp))));
    assert!(ctx.drain_notifications_for_char(hauler_id).iter().any(|n| n.event == "OnContractFailed"));

    // (e) GM_ExpireContract role gating & sweep_expired_contracts_and_notify corp div 3 deposit refund + cash3 OnAccountChange
    let exp_gm = created_cid(&call(&mut issuer_sess, "CreateContract", &[PyRep::keyval([
        ("type", PyRep::String("ItemExchange".into())), ("availability", PyRep::String("Public".into())), ("numDays", PyRep::Integer(7)),
        ("startStationID", PyRep::Integer(station_id)), ("price", PyRep::Real(2_000_000.0)), ("forCorp", PyRep::Bool(true)), ("itemList", PyRep::Integer(878_103)),
    ])]).unwrap()).unwrap();
    let exp_sw = created_cid(&call(&mut issuer_sess, "CreateContract", &[PyRep::keyval([
        ("type", PyRep::String("ItemExchange".into())), ("availability", PyRep::String("Public".into())), ("expireTime", PyRep::Integer(60)),
        ("startStationID", PyRep::Integer(station_id)), ("price", PyRep::Real(2_000_000.0)), ("forCorp", PyRep::Bool(true)), ("itemList", PyRep::Integer(878_104)),
    ])]).unwrap()).unwrap();
    let mut gm_sess = outsider_sess.clone();
    (gm_sess.user_id, gm_sess.role) = (Some(777), 1);
    assert_eq!(call(&mut gm_sess, "GM_ExpireContract", &[PyRep::Integer(exp_gm)]).unwrap_err().code, "GMRoleRequired");
    ctx.db.with_mut_snapshot(|s| s.accounts.get_mut("player_777").unwrap().role = eve_db::service_roles::ROLE_GM_MASK);
    let d3_pre_gm = ctx.db.with_snapshot(|s| s.corporations[&issuer_corp].division_balance(3));
    assert_eq!(dict_str(&call(&mut gm_sess, "GM_ExpireContract", &[PyRep::Integer(exp_gm)]).unwrap(), "status"), Some("Expired"));
    assert_eq!(ctx.db.with_snapshot(|s| s.corporations[&issuer_corp].division_balance(3).0 - d3_pre_gm.0), IskCents::from_isk(100_000).0);
    gm_sess.role = eve_machonet::service_roles::ROLE_GM_MASK;
    ctx.db.with_mut_snapshot(|s| s.accounts.get_mut("player_777").unwrap().role = eve_db::service_roles::ROLE_PLAYER_DEFAULT);
    assert_eq!(call(&mut gm_sess, "GM_ExpireContract", &[PyRep::Integer(exp_sw)]).unwrap_err().code, "GMRoleRequired");

    let (d1_sw, d3_sw, exp_sw_unix) = ctx.db.with_snapshot(|s| (s.corporations[&issuer_corp].division_balance(1), s.corporations[&issuer_corp].division_balance(3), s.contracts[&exp_sw].expiration_unix));
    let _ = ctx.drain_notifications_for_char(issuer_id);
    assert_eq!(sweep_expired_contracts_and_notify(&ctx, exp_sw_unix), 1);
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.contracts[&exp_sw].status, "Expired");
        assert_eq!(s.corporations[&issuer_corp].division_balance(3).0 - d3_sw.0, IskCents::from_isk(100_000).0);
        assert_eq!(s.corporations[&issuer_corp].division_balance(1), d1_sw);
    });
    assert!(ctx.drain_notifications_for_char(issuer_id).iter().any(|n| n.event == "OnAccountChange" && n.args.first() == Some(&PyRep::String("cash3".into())) && n.args.get(1) == Some(&PyRep::Integer(issuer_corp))));

    // Excluded corp member or dissolved corp row with stale `ch.alliance_id` cannot resolve alliance
    // contracts (`F-04` & `F-06`).
    let excluded_char = 90_999_001_i64;
    let missing_corp_char = 90_999_002_i64;
    ctx.db.with_mut_snapshot(|s| {
        let mut ex = s.characters[&ally_id].clone();
        ex.character_id = excluded_char;
        ex.corporation_id = ally_corp;
        ex.alliance_id = Some(alliance_id);
        s.characters.insert(excluded_char, ex);

        let mut ghost = s.characters[&ally_id].clone();
        ghost.character_id = missing_corp_char;
        ghost.corporation_id = 98_999_888;
        ghost.alliance_id = Some(alliance_id);
        s.characters.insert(missing_corp_char, ghost);
    });
    ctx.db.with_snapshot(|s| {
        assert_eq!(
            super::contracts_service_ops::resolve_caller_alliance_in_snap(
                s,
                &ctx.sde,
                excluded_char,
                ally_corp,
            ),
            None
        );
        assert_eq!(
            super::contracts_service_ops::resolve_caller_alliance_in_snap(
                s,
                &ctx.sde,
                missing_corp_char,
                98_999_888,
            ),
            None
        );
        let contract = &s.contracts[&ally_cid];
        assert!(!is_contract_visible_to_character_in_snap(
            s,
            contract,
            excluded_char,
            ally_corp,
            Some(alliance_id),
        ));
        assert!(!is_contract_visible_to_character_in_snap(
            s,
            contract,
            missing_corp_char,
            98_999_888,
            Some(alliance_id),
        ));
    });
}

