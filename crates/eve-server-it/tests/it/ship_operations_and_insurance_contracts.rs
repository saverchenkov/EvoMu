//! Parity tests for ship operations and insurance contracts.

use crate::common;
use eve_db::{InventoryFlag, InventoryItemRecord};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use std::collections::HashMap;

fn new_test_ctx() -> ServerContext {
    let sde = std::sync::Arc::new(eve_sde::SdeRegistry::open(&eve_sde::SdeRegistry::default_db_path()).expect("sde"));
    let db = std::sync::Arc::new(eve_db::WorldRepository::with_demo_seed());
    let ctx = ServerContext::with_sde_and_repository(sde, db).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);
    ctx
}

fn seed_item(ctx: &ServerContext, item_id: i64, type_id: u32, owner_id: i64, location_id: i64, flag: InventoryFlag, quantity: i32, singleton: bool) {
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(item_id, InventoryItemRecord { item_id, type_id, owner_id, location_id, flag, quantity, singleton, version: 1, ..Default::default() });
    });
}

#[tokio::test]
async fn test_insurance_contracts_get_for_ship_and_corp_roles() {
    // parity: rpc:insuranceSvc.GetContractForShip
    // parity: rpc:insuranceSvc.GetInsurancePrice
    // parity: feat:combat.insurance-contracts
    eve_testkit::attest(&[
        "rpc:insuranceSvc.GetContractForShip",
        "rpc:insuranceSvc.GetInsurancePrice",
        "feat:combat.insurance-contracts",
    ]);
    let ctx = new_test_ctx();
    let kw = HashMap::new();
    let mut sess = SessionState::new(8801);
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(90_000_001)], &kw, None).await.unwrap();

    let char_id = 90_000_001i64;
    let station_id = 60_003_760i64;
    let ship_id = 920_001i64;
    seed_item(&ctx, ship_id, 587, char_id, station_id, InventoryFlag::Hangar, 1, true);

    // GetInsurancePrice: takes ship typeID or shipID and returns float base price
    let expected_ref_val = eve_server::formulas::compute_ship_insurance_reference_value(&ctx.sde, 587);
    assert!(expected_ref_val > 0.0);
    let p_type = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "GetInsurancePrice", &[PyRep::Integer(587)], &kw, None).await.unwrap();
    assert_eq!(p_type.as_f64(), Some(expected_ref_val));
    let p_ship = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "GetInsurancePrice", &[PyRep::Integer(ship_id)], &kw, None).await.unwrap();
    assert_eq!(p_ship.as_f64(), Some(expected_ref_val));

    // GetInsurancePrice with foreign ship item fails with OwnershipViolation
    let foreign_test_ship = 920_002i64;
    seed_item(&ctx, foreign_test_ship, 587, 90_000_002, station_id, InventoryFlag::Hangar, 1, true);
    let p_foreign_err = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "GetInsurancePrice", &[PyRep::Integer(foreign_test_ship)], &kw, None).await.unwrap_err();
    assert_eq!(p_foreign_err.code, "OwnershipViolation");

    // InsureShip with missing tier/cost argument fails with InsureShipInvalidCost
    let missing_tier_err = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "InsureShip", &[PyRep::Integer(ship_id)], &kw, None).await.unwrap_err();
    assert_eq!(missing_tier_err.code, "InsureShipInvalidCost");

    let initial = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "GetContractForShip", &[PyRep::Integer(ship_id)], &kw, None).await.unwrap();
    assert_eq!(initial, PyRep::None);

    let bal0 = ctx.db.with_snapshot(|s| s.characters.get(&char_id).unwrap().balance);
    // Insure with fractional tier input 0.5 (Basic)
    let insure_res = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "InsureShip", &[PyRep::Integer(ship_id), PyRep::Real(0.5)], &kw, None).await.unwrap();
    let PyRep::KeyVal(ins_kv) = insure_res else { panic!("expected KeyVal") };
    let cost = ins_kv.get("costISK").and_then(|v| v.as_f64()).unwrap();
    let payout = ins_kv.get("payoutISK").and_then(|v| v.as_f64()).unwrap();
    assert!(cost > 0.0 && payout > cost);
    let bal1 = ctx.db.with_snapshot(|s| s.characters.get(&char_id).unwrap().balance);
    assert_eq!(bal0.0 - bal1.0, eve_db::IskCents::from_f64_isk(cost).0);

    // Attempting to insure an already insured ship without voidOld fails with InsureShipFailedSingleContract
    // and includes the existing contract owner's integer ID in `ownerName` (#828).
    let single_err = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "InsureShip", &[PyRep::Integer(ship_id), PyRep::Real(0.5)], &kw, None).await.unwrap_err();
    assert_eq!(single_err.code, "InsureShipFailedSingleContract");
    assert_eq!(
        single_err.message,
        format!("InsureShipFailedSingleContract (ownerName={char_id})")
    );
    assert_eq!(ctx.db.with_snapshot(|s| s.characters.get(&char_id).unwrap().balance), bal1);

    // Contract details after first insurance
    let contract_res = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "GetContractForShip", &[PyRep::Integer(ship_id)], &kw, None).await.unwrap();
    let PyRep::KeyVal(c_kv) = contract_res else { panic!("expected KeyVal") };
    assert_eq!(c_kv.get("shipID").and_then(|v| v.as_i64()), Some(ship_id));
    assert_eq!(c_kv.get("shipTypeID").and_then(|v| v.as_i64()), Some(587));
    assert_eq!(c_kv.get("ownerID").and_then(|v| v.as_i64()), Some(char_id));
    let frac = c_kv.get("fraction").and_then(|v| v.as_f64()).unwrap();
    assert!((frac - 0.5).abs() < 1e-6);
    let initial_j = ctx.db.with_snapshot(|s| s.wallet_journal.iter().any(|j| j.character_id == char_id && j.entry_type == "19"));
    assert!(initial_j, "InsureShip must create WalletJournalEntry type 19");

    // Insure with ISK premium and voidOld=True (replaces existing contract with Platinum)
    let platinum_premium = expected_ref_val * 0.30;
    let mut kw_void = HashMap::new();
    kw_void.insert("voidOld".into(), PyRep::Bool(true));
    let up_res = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "InsureShip", &[PyRep::Integer(ship_id), PyRep::Real(platinum_premium)], &kw_void, None).await.unwrap();
    let PyRep::KeyVal(up_ins_kv) = up_res else { panic!("expected KeyVal") };
    let up_cost = up_ins_kv.get("costISK").and_then(|v| v.as_f64()).unwrap();
    assert!((up_cost - platinum_premium).abs() < 1e-4);
    let bal2 = ctx.db.with_snapshot(|s| s.characters.get(&char_id).unwrap().balance);
    assert_eq!(bal1.0 - bal2.0, eve_db::IskCents::from_f64_isk(platinum_premium).0);

    let replaced_res = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "GetContractForShip", &[PyRep::Integer(ship_id)], &kw, None).await.unwrap();
    let PyRep::KeyVal(rep_kv) = replaced_res else { panic!("expected KeyVal") };
    let rep_frac = rep_kv.get("fraction").and_then(|v| v.as_f64()).unwrap();
    assert!((rep_frac - 1.0).abs() < 1e-6);

    // Negative test: invalid client-supplied ISK premium (R-INS-02)
    let bal_before_invalid = ctx.db.with_snapshot(|s| s.characters.get(&char_id).unwrap().balance);
    let inv_err = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "InsureShip", &[PyRep::Integer(ship_id), PyRep::Real(1.01)], &kw_void, None).await.unwrap_err();
    assert_eq!(inv_err.code, "InsureShipInvalidCost");
    let bal_after_invalid = ctx.db.with_snapshot(|s| s.characters.get(&char_id).unwrap().balance);
    assert_eq!(bal_before_invalid, bal_after_invalid);

    // Test all 6 tiers via GetInsurancePrices reference value -> client-equivalent insurance formula (R-INS-03)
    let prices_res = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "GetInsurancePrices", &[PyRep::Integer(587)], &kw, None).await.unwrap();
    let PyRep::Dict(prices_dict) = prices_res else { panic!("expected Dict, got {prices_res:?}") };
    let ref_val = prices_dict.iter().find(|(k, _)| k.as_i64() == Some(587)).and_then(|(_, v)| v.as_f64()).expect("587 insurance reference price");
    let tiers = eve_server::formulas::compute_insurance_levels(ref_val);
    assert_eq!(tiers.len(), 6);

    let expected_fractions = [0.5, 0.6, 0.7, 0.8, 0.9, 1.0];
    for (i, (name, cost_isk, payout_isk)) in tiers.into_iter().enumerate() {
        let exp_frac = expected_fractions[i];

        let tier_res = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "InsureShip", &[PyRep::Integer(ship_id), PyRep::Real(cost_isk)], &kw_void, None).await.unwrap();
        let PyRep::KeyVal(t_kv) = tier_res else { panic!("expected KeyVal") };
        assert_eq!(t_kv.get("level").and_then(|v| v.as_str()), Some(name));
        assert_eq!(t_kv.get("costISK").and_then(|v| v.as_f64()), Some(cost_isk));
        assert_eq!(t_kv.get("payoutISK").and_then(|v| v.as_f64()), Some(payout_isk));
        assert_eq!(t_kv.get("fraction").and_then(|v| v.as_f64()), Some(exp_frac));
        assert!(t_kv.get("startDate").and_then(|v| v.as_i64()).is_some());
        assert!(t_kv.get("endDate").and_then(|v| v.as_i64()).is_some());

        let contract_res = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "GetContractForShip", &[PyRep::Integer(ship_id)], &kw, None).await.unwrap();
        let PyRep::KeyVal(c_kv) = contract_res else { panic!("expected KeyVal") };
        assert_eq!(c_kv.get("level").and_then(|v| v.as_str()), Some(name));
        assert_eq!(c_kv.get("costISK").and_then(|v| v.as_f64()), Some(cost_isk));
        assert_eq!(c_kv.get("payoutISK").and_then(|v| v.as_f64()), Some(payout_isk));
        assert_eq!(c_kv.get("fraction").and_then(|v| v.as_f64()), Some(exp_frac));
        assert!(c_kv.get("startDate").and_then(|v| v.as_i64()).is_some());
        assert!(c_kv.get("endDate").and_then(|v| v.as_i64()).is_some());
    }

    // Non-ship category rejection
    let non_ship_id = 920_009i64;
    seed_item(&ctx, non_ship_id, 34, char_id, station_id, InventoryFlag::Hangar, 1, true);
    let non_ship_err = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "InsureShip", &[PyRep::Integer(non_ship_id), PyRep::Real(1.0)], &kw, None).await.unwrap_err();
    assert_eq!(non_ship_err.code, "InsureShipFailed");
    assert_eq!(non_ship_err.message, "InsureShipFailed");

    // Test packaged ship rejection
    let packaged_ship_id = 920_003i64;
    seed_item(&ctx, packaged_ship_id, 587, char_id, station_id, InventoryFlag::Hangar, 1, false);
    let pkg_err = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "InsureShip", &[PyRep::Integer(packaged_ship_id), PyRep::Real(1.0)], &kw, None).await.unwrap_err();
    assert_eq!(pkg_err.code, "InsureShipNotAssembled");

    // Corporate ship insurance and R-INS-01 payout routing
    let test_corp_id = 1_000_175i64;
    let corp_ship_id = 920_004i64;
    seed_item(&ctx, corp_ship_id, 587, test_corp_id, station_id, InventoryFlag::Hangar, 1, true);
    let corp_initial_bal = eve_db::IskCents::from_isk(50_000_000);
    ctx.db.with_mut_snapshot(|s| {
        let corp = { let mut __corp = eve_db::CorporationRecord::default();
            __corp.corporation_id = test_corp_id;
            __corp.name = "Corp Ins".into();
            __corp.ticker = "CI".into();
            __corp.ceo_id = 999_888;
            __corp.members = std::collections::HashSet::from([char_id]);
            __corp.member_roles = HashMap::from([(char_id, eve_db::corp_roles::ROLE_DIRECTOR)]);
            __corp.wallet_divisions = eve_db::CorporationRecord::default_wallet_divisions(corp_initial_bal);
            let __mw = corp_initial_bal;
            if __mw.0 != 0 { __corp.set_division_balance(1, __mw); } else { __corp.ensure_wallet_divisions(); }
            __corp };
        s.corporations.insert(test_corp_id, corp);
        if let Some(c) = s.characters.get_mut(&char_id) { c.corporation_id = test_corp_id; }
    });
    sess.corporation_id = Some(test_corp_id);
    sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    let mut kw_corp = HashMap::new();
    kw_corp.insert("isCorpItem".into(), PyRep::Bool(true));
    let corp_ins = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "InsureShip", &[PyRep::Integer(corp_ship_id), PyRep::Real(0.5)], &kw_corp, None).await.unwrap();
    assert!(matches!(corp_ins, PyRep::KeyVal(_)));
    let corp_single_err = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "InsureShip", &[PyRep::Integer(corp_ship_id), PyRep::Real(1.0)], &kw_corp, None).await.unwrap_err();
    assert_eq!(corp_single_err.code, "InsureShipFailedSingleContract");
    assert_eq!(
        corp_single_err.message,
        format!("InsureShipFailedSingleContract (ownerName={test_corp_id})")
    );
    let mut kw_corp_void = kw_corp.clone();
    kw_corp_void.insert("voidOld".into(), PyRep::Bool(true));
    let corp_ins_replaced = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "InsureShip", &[PyRep::Integer(corp_ship_id), PyRep::Real(1.0)], &kw_corp_void, None).await.unwrap();
    assert!(matches!(corp_ins_replaced, PyRep::KeyVal(_)));
    let corp_j = ctx.db.with_snapshot(|s| s.wallet_journal.iter().any(|j| j.character_id == test_corp_id && j.entry_type == "19"));
    assert!(corp_j, "Corporate insurance must append WalletJournalEntry type 19 with corp as payer");

    // R-INS-01: Destroy corp-insured ship and verify payout goes to corp master wallet, leaving pilot balance untouched
    let pilot_bal_before_payout = ctx.db.with_snapshot(|s| s.characters.get(&char_id).unwrap().balance);
    let corp_bal_before_payout = ctx.db.with_snapshot(|s| s.corporations.get(&test_corp_id).unwrap().master_wallet_balance());
    let payout_returned = eve_server::services::combat_crimewatch::combat_wrecks_killmails::process_ship_insurance_payout(
        &ctx, char_id, corp_ship_id, 587, false,
    );
    assert!(payout_returned > 0.0);
    let corp_bal_after_payout = ctx.db.with_snapshot(|s| s.corporations.get(&test_corp_id).unwrap().master_wallet_balance());
    let pilot_bal_after_payout = ctx.db.with_snapshot(|s| s.characters.get(&char_id).unwrap().balance);
    assert_eq!(pilot_bal_after_payout, pilot_bal_before_payout, "Pilot personal balance must NOT change for corp-insured ship payout!");
    assert_eq!(corp_bal_after_payout.0 - corp_bal_before_payout.0, eve_db::IskCents::from_f64_isk(payout_returned).0, "Corp master wallet must increase by exact insurance payout!");
    let corp_div1_bal = ctx.db.with_snapshot(|s| s.corporations.get(&test_corp_id).unwrap().wallet_divisions[0].balance);
    assert_eq!(corp_div1_bal, corp_bal_after_payout, "Corp division 1 must match master wallet");
    let corp_payout_j = ctx.db.with_snapshot(|s| s.wallet_journal.iter().any(|j| j.character_id == test_corp_id && j.entry_type == "insurance_payout"));
    assert!(corp_payout_j, "Wallet journal must record insurance_payout with corp as character_id");

    sess.corp_role = 0;

    // Test persistence across SQLite restart
    let pid = std::process::id();
    let sqlite_path = std::env::temp_dir().join(format!("evomu_ins_{pid}.sqlite"));
    let sqlite_wal = std::path::PathBuf::from(format!("{}-wal", sqlite_path.display()));
    let sqlite_shm = std::path::PathBuf::from(format!("{}-shm", sqlite_path.display()));
    let _ = std::fs::remove_file(&sqlite_path);
    let _ = std::fs::remove_file(&sqlite_wal);
    let _ = std::fs::remove_file(&sqlite_shm);
    ctx.db.save_to_sqlite(&sqlite_path).expect("save_to_sqlite");
    let reopened_repo = std::sync::Arc::new(eve_db::WorldRepository::open_sqlite(&sqlite_path).expect("reopen"));
    let ctx2 = ServerContext::with_repository(reopened_repo).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let restored_res = ctx2.dispatch_rpc(&mut sess, "insuranceSvc", None, "GetContractForShip", &[PyRep::Integer(ship_id)], &kw, None).await.unwrap();
    let PyRep::KeyVal(res_kv) = restored_res else { panic!("expected KeyVal") };
    assert!((res_kv.get("fraction").and_then(|v| v.as_f64()).unwrap() - 1.0).abs() < 1e-6);
    drop(ctx2);
    let _ = std::fs::remove_file(&sqlite_path);
    let _ = std::fs::remove_file(&sqlite_wal);
    let _ = std::fs::remove_file(&sqlite_shm);

    let not_found_err = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "GetContractForShip", &[PyRep::Integer(999_999_999)], &kw, None).await.unwrap_err();
    assert_eq!(not_found_err.code, "ShipNotFound");

    let foreign_ship_id = 920_002i64;
    seed_item(&ctx, foreign_ship_id, 587, 90_000_002, station_id, InventoryFlag::Hangar, 1, true);
    let owner_err = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "GetContractForShip", &[PyRep::Integer(foreign_ship_id)], &kw, None).await.unwrap_err();
    assert_eq!(owner_err.code, "OwnershipViolation");

    let my_contracts = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "GetContracts", &[PyRep::Bool(false)], &kw, None).await.unwrap();
    let PyRep::List(c_list) = my_contracts else { panic!("expected List") };
    assert!(!c_list.is_empty());

    ctx.db.with_mut_snapshot(|s| {
        if let Some(corp) = s.corporations.get_mut(&test_corp_id) {
            corp.member_roles.insert(char_id, 0);
        }
    });
    let corp_denied = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "GetContracts", &[PyRep::Bool(true)], &kw, None).await.unwrap_err();
    assert_eq!(corp_denied.code, "CorpRoleDenied");

    ctx.db.with_mut_snapshot(|s| {
        if let Some(corp) = s.corporations.get_mut(&test_corp_id) {
            corp.member_roles
                .insert(char_id, eve_db::corp_roles::ROLE_DIRECTOR);
        }
    });
    sess.corp_role |= eve_db::corp_roles::ROLE_DIRECTOR;
    let corp_contracts = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "GetContracts", &[PyRep::Bool(true)], &kw, None).await.unwrap();
    let PyRep::List(_) = corp_contracts else { panic!("expected List") };

    let unins_res = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "UnInsureShip", &[PyRep::Integer(ship_id)], &kw, None).await.unwrap();
    let PyRep::KeyVal(unins_kv) = unins_res else { panic!("expected KeyVal") };
    assert_eq!(unins_kv.get("voided"), Some(&PyRep::Bool(true)));

    let contract_after_void = ctx.dispatch_rpc(&mut sess, "insuranceSvc", None, "GetContractForShip", &[PyRep::Integer(ship_id)], &kw, None).await.unwrap();
    assert_eq!(contract_after_void, PyRep::None);
}

#[tokio::test]
async fn test_ship_lifecycle_leave_ship_jettison_and_drop() {
    // parity: rpc:ship.LeaveShip
    // parity: rpc:ship.Jettison
    // parity: rpc:ship.Drop
    eve_testkit::attest(&["rpc:ship.LeaveShip", "rpc:ship.Jettison", "rpc:ship.Drop"]);
    let ctx = new_test_ctx();
    let kw = HashMap::new();
    let mut sess = SessionState::new(8802);
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(90_000_001)], &kw, None).await.unwrap();

    let char_id = 90_000_001i64;
    let station_id = 60_003_760i64;
    let sys_id = 30_000_142u32;
    let ship_id = 100_000_001i64;

    let cargo_item_id = 930_001i64;
    seed_item(&ctx, cargo_item_id, 34, char_id, ship_id, InventoryFlag::Cargo, 100, false);

    let jet_dock_err = ctx.dispatch_rpc(&mut sess, "ship", None, "Jettison", &[PyRep::List(vec![PyRep::Integer(cargo_item_id)])], &kw, None).await.unwrap_err();
    assert_eq!(jet_dock_err.code, "CannotJettisonWhileDocked");

    let drop_dock_err = ctx.dispatch_rpc(&mut sess, "ship", None, "Drop", &[PyRep::List(vec![PyRep::Integer(cargo_item_id)])], &kw, None).await.unwrap_err();
    assert_eq!(drop_dock_err.code, "CannotDropWhileDocked");

    ctx.advance_secs(12);
    let leave_res = ctx.dispatch_rpc(&mut sess, "ship", None, "LeaveShip", &[], &kw, None).await.unwrap();
    let capsule_id = leave_res.as_i64().unwrap();
    assert_eq!(sess.ship_id, Some(capsule_id));

    let old_ship = ctx.db.with_snapshot(|snap| snap.items.get(&ship_id).map(|i| (i.location_id, i.flag)));
    assert_eq!(old_ship, Some((station_id, InventoryFlag::Hangar)));

    let leave_cap_err = ctx.dispatch_rpc(&mut sess, "ship", None, "LeaveShip", &[], &kw, None).await.unwrap_err();
    assert_eq!(leave_cap_err.code, "CannotEjectFromCapsule");

    ctx.advance_secs(12);
    ctx.dispatch_rpc(&mut sess, "ship", None, "Board", &[PyRep::Integer(ship_id)], &kw, None).await.unwrap();
    assert!(
        ctx.db.with_snapshot(|snap| !snap.items.contains_key(&capsule_id)),
        "ship.Board from docked capsule must consume and remove the capsule from station hangar (#1070)"
    );
    ctx.advance_secs(12);
    let leave_fresh = ctx.dispatch_rpc(&mut sess, "ship", None, "LeaveShip", &[], &kw, None).await.unwrap();
    let second_capsule_id = leave_fresh.as_i64().expect("second capsule id");
    assert_ne!(
        second_capsule_id, capsule_id,
        "LeaveShip after Board consumed prior capsule must issue a fresh capsule (#1070)"
    );
    ctx.advance_secs(12);
    ctx.dispatch_rpc(&mut sess, "ship", None, "Board", &[PyRep::Integer(ship_id)], &kw, None).await.unwrap();
    assert!(
        ctx.db.with_snapshot(|snap| !snap.items.contains_key(&second_capsule_id)),
        "Second docked ship.Board must also consume the second capsule (#1070)"
    );
    ctx.advance_secs(12);
    ctx.dispatch_rpc(&mut sess, "stationSvc", None, "Undock", &[], &kw, None).await.unwrap();

    let leave_sp_err = ctx.dispatch_rpc(&mut sess, "ship", None, "LeaveShip", &[], &kw, None).await.unwrap_err();
    assert_eq!(leave_sp_err.code, "CannotLeaveShipInSpace");

    let fitted_mod_id = 930_090i64;
    seed_item(&ctx, fitted_mod_id, 34, char_id, ship_id, InventoryFlag::LoSlot0, 1, true);
    let jet_fit_err = ctx.dispatch_rpc(&mut sess, "ship", None, "Jettison", &[PyRep::List(vec![PyRep::Integer(fitted_mod_id)])], &kw, None).await.unwrap_err();
    assert_eq!(jet_fit_err.code, "CannotJettisonFittedModule");

    let rig_id = 930_091i64;
    seed_item(&ctx, rig_id, 31047, char_id, ship_id, InventoryFlag::RigSlot0, 1, true);
    let jet_rig_err = ctx.dispatch_rpc(&mut sess, "ship", None, "Jettison", &[PyRep::List(vec![PyRep::Integer(rig_id)])], &kw, None).await.unwrap_err();
    assert_eq!(jet_rig_err.code, "CannotJettisonFittedModule");

    let stored_ship_id = 930_092i64;
    seed_item(&ctx, stored_ship_id, 587, char_id, ship_id, InventoryFlag::ShipHangar, 1, true);
    let jet_ship_err = ctx.dispatch_rpc(&mut sess, "ship", None, "Jettison", &[PyRep::List(vec![PyRep::Integer(stored_ship_id)])], &kw, None).await.unwrap_err();
    assert_eq!(jet_ship_err.code, "CannotJettisonStoredShip");

    let cargo_ship_id = 930_093i64;
    seed_item(&ctx, cargo_ship_id, 587, char_id, ship_id, InventoryFlag::Cargo, 1, true);
    let jet_cat6_err = ctx.dispatch_rpc(&mut sess, "ship", None, "Jettison", &[PyRep::List(vec![PyRep::Integer(cargo_ship_id)])], &kw, None).await.unwrap_err();
    assert_eq!(jet_cat6_err.code, "CannotJettisonShip");

    let cont_id = 930_094i64;
    seed_item(&ctx, cont_id, 3465, char_id, ship_id, InventoryFlag::Cargo, 1, true);
    let jet_cont_err = ctx.dispatch_rpc(&mut sess, "ship", None, "Jettison", &[PyRep::List(vec![PyRep::Integer(cont_id)])], &kw, None).await.unwrap_err();
    assert_eq!(jet_cont_err.code, "CannotPutContainerInContainer");

    let huge_cargo_id = 930_095i64;
    seed_item(&ctx, huge_cargo_id, 34, char_id, ship_id, InventoryFlag::Cargo, 10_000_000, false);
    let jet_cap_err = ctx.dispatch_rpc(&mut sess, "ship", None, "Jettison", &[PyRep::List(vec![PyRep::Integer(huge_cargo_id)])], &kw, None).await.unwrap_err();
    assert_eq!(jet_cap_err.code, "CapacityExceeded");

    let jet_res = ctx.dispatch_rpc(&mut sess, "ship", None, "Jettison", &[PyRep::List(vec![PyRep::Integer(cargo_item_id)])], &kw, None).await.unwrap();
    let PyRep::Tuple(jet_tup) = jet_res else { panic!("expected Tuple") };
    let jetcan_id = match &jet_tup[0] { PyRep::List(l) => l[0].as_i64().unwrap(), _ => panic!("expected List") };
    let PyRep::List(jet_items) = &jet_tup[1] else { panic!("expected List") };
    assert_eq!(jet_items.len(), 1);
    assert_eq!(jet_items[0].as_i64(), Some(cargo_item_id));

    let item_loc = ctx.db.with_snapshot(|s| s.items.get(&cargo_item_id).map(|i| (i.location_id, i.flag)));
    assert_eq!(item_loc, Some((jetcan_id, InventoryFlag::Cargo)));

    let sys = ctx.systems.get_or_spawn(sys_id);
    assert!(sys.get_ball_snapshot(jetcan_id).await.unwrap().is_some());

    let cargo2_id = 930_002i64;
    seed_item(&ctx, cargo2_id, 34, char_id, ship_id, InventoryFlag::Cargo, 50, false);
    let cd_err = ctx.dispatch_rpc(&mut sess, "ship", None, "Jettison", &[PyRep::List(vec![PyRep::Integer(cargo2_id)])], &kw, None).await.unwrap_err();
    assert_eq!(cd_err.code, "JettisonCooldownActive");

    let drop_err = ctx.dispatch_rpc(&mut sess, "ship", None, "Drop", &[PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(cargo2_id), PyRep::Integer(1)])])], &kw, None).await.unwrap_err();
    assert_eq!(drop_err.code, "UserError");

    let bubble_id = 930_096i64;
    seed_item(&ctx, bubble_id, 12198, char_id, ship_id, InventoryFlag::Cargo, 1, true);
    let drop_bubble_err = ctx.dispatch_rpc(&mut sess, "ship", None, "Drop", &[PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(bubble_id), PyRep::Integer(1)])])], &kw, None).await.unwrap_err();
    assert_eq!(drop_bubble_err.code, "UserError");

    let drone_id = 930_097i64;
    seed_item(&ctx, drone_id, 2454, char_id, ship_id, InventoryFlag::Cargo, 1, true);
    let drop_drone_err = ctx.dispatch_rpc(&mut sess, "ship", None, "Drop", &[PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(drone_id), PyRep::Integer(1)])])], &kw, None).await.unwrap_err();
    assert_eq!(drop_drone_err.code, "UserError");

    let depot_item_id = 930_003i64;
    seed_item(&ctx, depot_item_id, 33474, char_id, ship_id, InventoryFlag::Cargo, 1, true);

    let drop_foreign_err = ctx.dispatch_rpc(&mut sess, "ship", None, "Drop", &[PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(depot_item_id), PyRep::Integer(1)])]), PyRep::Integer(999_999_999)], &kw, None).await.unwrap_err();
    assert_eq!(drop_foreign_err.code, "UserError");

    let drop_res = ctx.dispatch_rpc(&mut sess, "ship", None, "Drop", &[PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(depot_item_id), PyRep::Integer(1)])])], &kw, None).await.unwrap();
    let PyRep::Dict(dp_dict) = drop_res else { panic!("expected Dict") };
    let launched = dp_dict.iter().find(|(k, _)| k.as_i64() == Some(depot_item_id)).map(|(_, v)| v).unwrap();
    let PyRep::List(ball_ids) = launched else { panic!("expected List") };
    assert_eq!(ball_ids.len(), 1);
    assert_eq!(ball_ids[0].as_i64(), Some(depot_item_id));

    let depot_loc = ctx.db.with_snapshot(|s| s.items.get(&depot_item_id).map(|i| (i.location_id, i.type_id)));
    assert_eq!(depot_loc, Some((sys_id as i64, 33474)));
    assert!(sys.get_ball_snapshot(depot_item_id).await.unwrap().is_some());

    let stack_depot_id = 930_004i64;
    seed_item(&ctx, stack_depot_id, 33474, char_id, ship_id, InventoryFlag::Cargo, 5, false);
    let drop_stack_res = ctx.dispatch_rpc(&mut sess, "ship", None, "Drop", &[PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(stack_depot_id), PyRep::Integer(2)])])], &kw, None).await.unwrap();
    let PyRep::Dict(stack_dict) = drop_stack_res else { panic!("expected Dict") };
    let launched_stack_id = stack_dict.iter().find(|(k, _)| k.as_i64() == Some(stack_depot_id)).and_then(|(_, v)| match v {
        PyRep::List(l) => l.first().and_then(|x| x.as_i64()),
        _ => None,
    }).unwrap();
    assert_ne!(launched_stack_id, stack_depot_id);
    let rem_qty = ctx.db.with_snapshot(|s| s.items.get(&stack_depot_id).map(|i| i.quantity));
    assert_eq!(rem_qty, Some(3));

    // LaunchFromContainer item validation, parent location check, item_positions, and SlimItemMeta.owner_id
    let unlaunched_cargo_id = 930_050i64;
    seed_item(&ctx, unlaunched_cargo_id, 34, char_id, ship_id, InventoryFlag::Cargo, 10, false);
    let inv_launch = ctx.dispatch_rpc(&mut sess, "ship", None, "LaunchFromContainer", &[PyRep::Integer(ship_id), PyRep::Integer(unlaunched_cargo_id)], &kw, None).await.unwrap_err();
    assert_eq!(inv_launch.code, "InvalidLaunchItem");

    let parent_docked = 930_051i64;
    let docked_container = 930_052i64;
    seed_item(&ctx, parent_docked, 587, char_id, station_id, InventoryFlag::Hangar, 1, true);
    seed_item(&ctx, docked_container, 3465, char_id, parent_docked, InventoryFlag::Cargo, 1, true);
    let not_in_sp = ctx.dispatch_rpc(&mut sess, "ship", None, "LaunchFromContainer", &[PyRep::Integer(parent_docked), PyRep::Integer(docked_container)], &kw, None).await.unwrap_err();
    assert_eq!(not_in_sp.code, "LaunchAccessDenied");

    // Launch valid assembled container from active ship in space
    let launchable_cont_id = 930_053i64;
    seed_item(&ctx, launchable_cont_id, 3465, char_id, ship_id, InventoryFlag::Cargo, 1, true);
    let ok_launch = ctx.dispatch_rpc(&mut sess, "ship", None, "LaunchFromContainer", &[PyRep::Integer(ship_id), PyRep::Integer(launchable_cont_id)], &kw, None).await.unwrap();
    assert!(matches!(ok_launch, PyRep::KeyVal(_)));
    assert!(ctx.db.with_snapshot(|s| s.item_positions.contains_key(&launchable_cont_id)));
    let launched_ball_meta = sys
        .test_with_ballpark_async(move |bp| bp.ball_slim_meta.get(&launchable_cont_id).cloned())
        .await;
    assert_eq!(launched_ball_meta.map(|m| m.owner_id), Some(char_id));
}


pub(crate) mod ship_bays_boarding_and_corp_hangars {
    #[allow(unused_imports)]
    use super::*;

// Parity tests for ship bays, scoop variants, store vessel, board stored ship, and ship password POS forcefields.

use crate::common;
use eve_db::{InventoryFlag, InventoryItemRecord};
use eve_destiny::{Ball, CombatState, DVec3, MovementMode, SlimItemMeta};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use std::collections::HashMap;

fn new_test_ctx() -> ServerContext {
    let sde = std::sync::Arc::new(eve_sde::SdeRegistry::open(&eve_sde::SdeRegistry::default_db_path()).expect("sde"));
    let db = std::sync::Arc::new(eve_db::WorldRepository::with_demo_seed());
    let ctx = ServerContext::with_sde_and_repository(sde, db).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);
    ctx
}

fn seed_item(ctx: &ServerContext, item_id: i64, type_id: u32, owner_id: i64, location_id: i64, flag: InventoryFlag, quantity: i32, singleton: bool) {
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(item_id, InventoryItemRecord { item_id, type_id, owner_id, location_id, flag, quantity, singleton, version: 1, ..Default::default() });
    });
}

async fn spawn_space_item(ctx: &ServerContext, sys_id: u32, id: i64, type_id: u32, group_id: u32, category_id: u32, owner_id: i64, pos: DVec3) {
    let sys = ctx.systems.get_or_spawn(sys_id);
    let _ = sys.spawn_ball_with_meta(
        Ball { id, type_id, position: pos, velocity: DVec3::ZERO, max_velocity: 100.0, inertia: 1.0, mass: 1_000.0, radius: 20.0, speed_fraction: 0.0, mode: MovementMode::Stop },
        CombatState::default(),
        SlimItemMeta { group_id, category_id, owner_id, corp_id: -1, alliance_id: -1, ..Default::default() },
    ).await;
}

#[tokio::test]
async fn test_ship_bays_scoop_store_board_space_and_password() {
    // parity: rpc:ship.Scoop
    // parity: rpc:ship.ScoopToFleetHangar
    // parity: rpc:ship.ScoopToInfrastructureHold
    // parity: rpc:ship.ScoopToMobileDepotHold
    // parity: rpc:ship.ScoopToSMA
    // parity: rpc:ship.SetShipPassword
    // parity: rpc:ship.StoreVessel
    eve_testkit::attest(&[
        "rpc:ship.Scoop",
        "rpc:ship.ScoopToFleetHangar",
        "rpc:ship.ScoopToInfrastructureHold",
        "rpc:ship.ScoopToMobileDepotHold",
        "rpc:ship.ScoopToSMA",
        "rpc:ship.SetShipPassword",
        "rpc:ship.StoreVessel",
    ]);

    let ctx = new_test_ctx();
    let kw = HashMap::new();
    let mut sess = SessionState::new(8803);
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(90_000_001)], &kw, None).await.unwrap();

    let char_id = 90_000_001i64;
    let station_id = 60_003_760i64;
    let sys_id = 30_000_142u32;
    let orca_id = 820_010i64;
    seed_item(&ctx, orca_id, 28606, char_id, station_id, InventoryFlag::Hangar, 1, true);

    let foreign_char_id = 90_000_002i64;
    let foreign_corp_id = 1_000_045i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&foreign_char_id) {
            ch.corporation_id = foreign_corp_id;
        }
    });

    let get_cfg = ctx.dispatch_rpc(&mut sess, "ship", None, "GetShipConfiguration", &[PyRep::Integer(orca_id)], &kw, None).await.unwrap();
    let PyRep::Dict(cfg_dict) = get_cfg else { panic!("expected Dict") };
    assert!(cfg_dict.len() >= 4);

    let new_cfg = vec![
        (PyRep::String("SMB_AllowCorpAccess".into()), PyRep::Bool(true)),
        (PyRep::String("FleetHangar_AllowCorpAccess".into()), PyRep::Bool(true)),
        (PyRep::String("SMB_AllowFleetAccess".into()), PyRep::Bool(false)),
        (PyRep::String("FleetHangar_AllowFleetAccess".into()), PyRep::Bool(false)),
    ];
    ctx.dispatch_rpc(&mut sess, "ship", None, "ConfigureShip", &[PyRep::Integer(orca_id), PyRep::Dict(new_cfg)], &kw, None).await.unwrap();

    ctx.db.with_mut_snapshot(|s| { s.characters.get_mut(&char_id).unwrap().active_ship_id = orca_id; });
    sess.ship_id = Some(orca_id);

    // Set active ship password for POS forcefield
    let pw_res = ctx.dispatch_rpc(&mut sess, "ship", None, "SetShipPassword", &[PyRep::String("orca-pass".into())], &kw, None).await.unwrap();
    assert_eq!(pw_res, PyRep::None);

    let mut sess_foreign = SessionState::new(8804);
    common::login_pilot(&ctx, &mut sess_foreign, "other", "other-secret").await;
    ctx.dispatch_rpc(&mut sess_foreign, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(foreign_char_id)], &kw, None).await.unwrap();

    let pw_err = ctx.dispatch_rpc(&mut sess_foreign, "ship", None, "SetShipPassword", &[PyRep::Integer(orca_id), PyRep::String("hack".into())], &kw, None).await.unwrap_err();
    assert_eq!(pw_err.code, "OwnershipViolation");

    // Verify SetShipPassword persisted
    let saved_pw = ctx.db.with_snapshot(|snap| {
        snap.kv(eve_db::Ns::ShipAccessConfig)
            .get::<eve_db::ShipAccessConfigRecord>(orca_id, "")
            .and_then(|cfg| cfg.password)
    });
    assert_eq!(saved_pw, Some("orca-pass".into()));

    // R-PW-01: SetShipPassword gates POS forcefield coverage
    use eve_server::services::inventory_fitting::fitting_ship_bays::can_enter_forcefield;
    let tower_id = 999_999i64;
    let foreign_ship_id = 820_090i64;
    seed_item(&ctx, foreign_ship_id, 587, foreign_char_id, station_id, InventoryFlag::Hangar, 1, true);
    ctx.db.with_mut_snapshot(|s| {
        if let Some(ch) = s.characters.get_mut(&foreign_char_id) { ch.active_ship_id = foreign_ship_id; }
    });
    sess_foreign.ship_id = Some(foreign_ship_id);

    ctx.db.with_mut_snapshot(|s| {
        s.items.insert(tower_id, InventoryItemRecord { item_id: tower_id, owner_id: char_id, ..Default::default() });
        let mut settings = eve_db::snapshot_ext::StarbaseDetailSettings::default();
        settings.password = Some("orca-pass".into());
        settings.allow_corporation_members = false;
        settings.allow_alliance_members = false;
        s.starbase_settings.insert(tower_id, settings);
    });

    // Tower owner can always enter without password match, even if POS password does not match ship password
    ctx.db.with_mut_snapshot(|s| {
        if let Some(settings) = s.starbase_settings.get_mut(&tower_id) { settings.password = Some("tower-secure-pass".into()); }
    });
    assert!(can_enter_forcefield(&ctx, char_id, orca_id, tower_id));
    let rpc_owner_assume = ctx.dispatch_rpc(&mut sess, "posMgr", None, "AssumeStructureControl", &[PyRep::Integer(tower_id)], &kw, None).await.unwrap();
    assert_eq!(rpc_owner_assume, PyRep::None);

    // Foreign pilot (not owner, allow_corp = false):
    // Without matching ship password cannot enter forcefield
    assert!(!can_enter_forcefield(&ctx, foreign_char_id, foreign_ship_id, tower_id));

    // Non-owner with wrong password calling AssumeStructureControl fails with ForcefieldPasswordMismatch
    let assume_err = ctx.dispatch_rpc(&mut sess_foreign, "posMgr", None, "AssumeStructureControl", &[PyRep::Integer(tower_id)], &kw, None).await.unwrap_err();
    assert_eq!(assume_err.code, "ForcefieldPasswordMismatch");

    // Foreign pilot sets ship password matching POS password -> can enter forcefield
    ctx.dispatch_rpc(&mut sess_foreign, "ship", None, "SetShipPassword", &[PyRep::String("tower-secure-pass".into())], &kw, None).await.unwrap();
    assert!(can_enter_forcefield(&ctx, foreign_char_id, foreign_ship_id, tower_id));

    // R-PW-01: SMA and Fleet Hangar access depends ONLY on config flags, NOT passwords
    let ore_id = 820_021i64;
    seed_item(&ctx, ore_id, 1228, foreign_char_id, station_id, InventoryFlag::Hangar, 20, false);
    let foreign_docked_ship = 820_091i64;
    seed_item(&ctx, foreign_docked_ship, 587, foreign_char_id, station_id, InventoryFlag::Hangar, 1, true);

    // Foreign character is NOT in same corp and NOT in same fleet -> denied access regardless of password
    let mut kw_with_pw = HashMap::new();
    kw_with_pw.insert("password".into(), PyRep::String("orca-pass".into()));
    let add_foreign = ctx.dispatch_rpc(&mut sess_foreign, "invbroker", None, "Add", &[PyRep::Integer(ore_id), PyRep::Integer(orca_id), PyRep::Integer(155)], &kw_with_pw, None).await.unwrap_err();
    assert_eq!(add_foreign.code, "FleetHangarAccessDenied");

    // Put foreign character in same fleet
    let fleet_id = 55_001i64;
    ctx.db.with_mut_snapshot(|s| {
        let mut fl = eve_db::FleetRecord::default();
        fl.fleet_id = fleet_id;
        fl.boss_id = char_id;
        fl.members = vec![char_id, foreign_char_id];
        s.fleets.insert(fleet_id, fl);
    });

    // Fleet access is currently false -> still denied
    let add_fleet_denied = ctx.dispatch_rpc(&mut sess_foreign, "invbroker", None, "Add", &[PyRep::Integer(ore_id), PyRep::Integer(orca_id), PyRep::Integer(155)], &kw, None).await.unwrap_err();
    assert_eq!(add_fleet_denied.code, "FleetHangarAccessDenied");

    // Enable fleet access flag on Orca
    let allow_fleet_cfg = vec![
        (PyRep::String("FleetHangar_AllowFleetAccess".into()), PyRep::Bool(true)),
        (PyRep::String("SMB_AllowFleetAccess".into()), PyRep::Bool(true)),
    ];
    ctx.dispatch_rpc(&mut sess, "ship", None, "ConfigureShip", &[PyRep::Integer(orca_id), PyRep::Dict(allow_fleet_cfg)], &kw, None).await.unwrap();

    // Fleet member requires ship password while one is configured (#176), succeeds with password, and succeeds without once cleared (#510)
    let fleet_pw_err = ctx.dispatch_rpc(&mut sess_foreign, "invbroker", None, "Add", &[PyRep::Integer(ore_id), PyRep::Integer(orca_id), PyRep::Integer(155)], &kw, None).await.unwrap_err();
    assert_eq!(fleet_pw_err.code, "FleetHangarAccessDenied");
    let add_fleet_pw = ctx.dispatch_rpc(&mut sess_foreign, "invbroker", None, "Add", &[PyRep::Integer(ore_id), PyRep::Integer(orca_id), PyRep::Integer(155)], &kw_with_pw, None).await.unwrap();
    assert!(matches!(add_fleet_pw, PyRep::KeyVal(_)));
    ctx.dispatch_rpc(&mut sess, "ship", None, "SetShipPassword", &[PyRep::Integer(orca_id), PyRep::String(String::new())], &kw, None).await.unwrap();
    let ore_id2 = 820_022i64;
    seed_item(&ctx, ore_id2, 1228, foreign_char_id, station_id, InventoryFlag::Hangar, 20, false);
    let add_fleet_ok = ctx.dispatch_rpc(&mut sess_foreign, "invbroker", None, "Add", &[PyRep::Integer(ore_id2), PyRep::Integer(orca_id), PyRep::Integer(155)], &kw, None).await.unwrap();
    assert!(matches!(add_fleet_ok, PyRep::KeyVal(_)));

    // Persistence across SQLite restart: POS forcefield password persists
    let ctx_reloaded = crate::sp6_logoff_and_server_tick::persist_and_reopen_sqlite(&ctx, "ship_pw");
    assert!(can_enter_forcefield(&ctx_reloaded, foreign_char_id, foreign_ship_id, tower_id));

    // Store docked ship into Orca SMA
    let spare_rifter_id = 820_001i64;
    seed_item(&ctx, spare_rifter_id, 587, char_id, station_id, InventoryFlag::Hangar, 1, true);
    let store_docked = ctx.dispatch_rpc(&mut sess, "ship", None, "StoreVessel", &[PyRep::Integer(spare_rifter_id), PyRep::Integer(orca_id)], &kw, None).await.unwrap();
    let PyRep::KeyVal(sd_kv) = store_docked else { panic!("expected KeyVal") };
    assert_eq!(sd_kv.get("storedShipID").and_then(|v| v.as_i64()), Some(spare_rifter_id));
    assert_eq!(sd_kv.get("flagID").and_then(|v| v.as_i64()), Some(90));

    // Undock Orca into space
    ctx.db.with_mut_snapshot(|snap| {
        let sk = snap.skills.entry(char_id).or_default();
        sk.insert(29637, eve_db::TrainedSkillRecord { type_id: 29637, level: 5, skill_points: 256_000.0 });
        sk.insert(3327, eve_db::TrainedSkillRecord { type_id: 3327, level: 5, skill_points: 256_000.0 });
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.clone_grade = 2;
        }
    });
    ctx.advance_secs(12);
    ctx.dispatch_rpc(&mut sess, "ship", None, "Board", &[PyRep::Integer(orca_id)], &kw, None).await.unwrap();
    ctx.advance_secs(12);
    ctx.dispatch_rpc(&mut sess, "stationSvc", None, "Undock", &[], &kw, None).await.unwrap();

    let sys = ctx.systems.get_or_spawn(sys_id);
    let orca_pos = sys.get_ball_snapshot(orca_id).await.ok().flatten().map(|(_, b)| b.position).unwrap_or(DVec3::ZERO);

    // Negative test: ship.Scoop out-of-range (> 2500m)
    let far_can_id = 820_009i64;
    seed_item(&ctx, far_can_id, 3467, 0, sys_id as i64, InventoryFlag::None, 1, true);
    spawn_space_item(&ctx, sys_id, far_can_id, 3467, 340, 2, 0, orca_pos + DVec3::new(5000.0, 0.0, 0.0)).await;
    let far_err = ctx.dispatch_rpc(&mut sess, "ship", None, "Scoop", &[PyRep::Integer(far_can_id)], &kw, None).await.unwrap_err();
    assert_eq!(far_err.code, "OutOfRange");

    // Foreign ship ScoopToSMA negative test
    let foreign_sma_ship = 820_092i64;
    seed_item(&ctx, foreign_sma_ship, 587, foreign_char_id, sys_id as i64, InventoryFlag::None, 1, true);
    spawn_space_item(&ctx, sys_id, foreign_sma_ship, 587, 25, 6, foreign_char_id, orca_pos + DVec3::new(450.0, 0.0, 0.0)).await;
    let foreign_sma_err = ctx.dispatch_rpc(&mut sess, "ship", None, "ScoopToSMA", &[PyRep::Integer(foreign_sma_ship)], &kw, None).await.unwrap_err();
    assert_eq!(foreign_sma_err.code, "OwnershipViolation");

    // Ship with non-charge cargo cannot be scooped into SMA
    let cargo_ship_id = 820_080i64;
    seed_item(&ctx, cargo_ship_id, 587, char_id, sys_id as i64, InventoryFlag::None, 1, true);
    seed_item(&ctx, 820_081i64, 34, char_id, cargo_ship_id, InventoryFlag::Cargo, 10, false);
    spawn_space_item(&ctx, sys_id, cargo_ship_id, 587, 25, 6, char_id, orca_pos + DVec3::new(480.0, 0.0, 0.0)).await;
    let sma_cargo_err = ctx.dispatch_rpc(&mut sess, "ship", None, "ScoopToSMA", &[PyRep::Integer(cargo_ship_id)], &kw, None).await.unwrap_err();
    assert_eq!(sma_cargo_err.code, "ShipHasNonChargeCargo");

    // ScoopToSMA
    let space_rifter_id = 820_002i64;
    seed_item(&ctx, space_rifter_id, 587, char_id, sys_id as i64, InventoryFlag::None, 1, true);
    spawn_space_item(&ctx, sys_id, space_rifter_id, 587, 25, 6, char_id, orca_pos + DVec3::new(500.0, 0.0, 0.0)).await;

    let scoop_sma = ctx.dispatch_rpc(&mut sess, "ship", None, "ScoopToSMA", &[PyRep::Integer(space_rifter_id)], &kw, None).await.unwrap();
    let PyRep::KeyVal(ssma_kv) = scoop_sma else { panic!("expected KeyVal") };
    assert_eq!(ssma_kv.get("flagID").and_then(|v| v.as_i64()), Some(90));
    assert!(sys.get_ball_snapshot(space_rifter_id).await.unwrap().is_none());

    // ScoopToFleetHangar
    let space_ore_id = 820_003i64;
    seed_item(&ctx, space_ore_id, 1228, char_id, sys_id as i64, InventoryFlag::None, 50, false);
    spawn_space_item(&ctx, sys_id, space_ore_id, 1228, 18, 4, char_id, orca_pos + DVec3::new(400.0, 0.0, 0.0)).await;
    let scoop_fh = ctx.dispatch_rpc(&mut sess, "ship", None, "ScoopToFleetHangar", &[PyRep::Integer(space_ore_id)], &kw, None).await.unwrap();
    let PyRep::KeyVal(sfh_kv) = scoop_fh else { panic!("expected KeyVal") };
    assert_eq!(sfh_kv.get("flagID").and_then(|v| v.as_i64()), Some(155));

    // ScoopToInfrastructureHold (Orca has no inf hold -> squall has inf hold)
    let infra_id = 820_004i64;
    seed_item(&ctx, infra_id, 12198, char_id, sys_id as i64, InventoryFlag::None, 1, true);
    spawn_space_item(&ctx, sys_id, infra_id, 12198, 361, 22, char_id, orca_pos + DVec3::new(300.0, 0.0, 0.0)).await;
    let orca_no_inf = ctx.dispatch_rpc(&mut sess, "ship", None, "ScoopToInfrastructureHold", &[PyRep::Integer(infra_id)], &kw, None).await.unwrap_err();
    assert_eq!(orca_no_inf.code, "NoInfrastructureHold");

    let squall_id = 820_030i64;
    seed_item(&ctx, squall_id, 81008, char_id, sys_id as i64, InventoryFlag::None, 1, true);
    spawn_space_item(&ctx, sys_id, squall_id, 81008, 1202, 6, char_id, orca_pos + DVec3::new(100.0, 0.0, 0.0)).await;
    ctx.db.with_mut_snapshot(|s| { s.characters.get_mut(&char_id).unwrap().active_ship_id = squall_id; });
    sess.ship_id = Some(squall_id);
    let scoop_inf = ctx.dispatch_rpc(&mut sess, "ship", None, "ScoopToInfrastructureHold", &[PyRep::Integer(infra_id)], &kw, None).await.unwrap();
    let PyRep::KeyVal(sinf_kv) = scoop_inf else { panic!("expected KeyVal") };
    assert_eq!(sinf_kv.get("flagID"), Some(&PyRep::Integer(185)));

    ctx.db.with_mut_snapshot(|s| { s.characters.get_mut(&char_id).unwrap().active_ship_id = orca_id; });
    sess.ship_id = Some(orca_id);

    // ScoopToMobileDepotHold
    let depot_id = 820_005i64;
    seed_item(&ctx, depot_id, 33474, char_id, sys_id as i64, InventoryFlag::None, 1, true);
    spawn_space_item(&ctx, sys_id, depot_id, 33474, 1246, 22, char_id, orca_pos + DVec3::new(200.0, 0.0, 0.0)).await;
    let meta_id = 820_040i64;
    seed_item(&ctx, meta_id, 77114, char_id, sys_id as i64, InventoryFlag::None, 1, true);
    spawn_space_item(&ctx, sys_id, meta_id, 77114, 25, 6, char_id, orca_pos + DVec3::new(150.0, 0.0, 0.0)).await;
    ctx.db.with_mut_snapshot(|s| { s.characters.get_mut(&char_id).unwrap().active_ship_id = meta_id; });
    sess.ship_id = Some(meta_id);
    let scoop_depot = ctx.dispatch_rpc(&mut sess, "ship", None, "ScoopToMobileDepotHold", &[PyRep::Integer(depot_id)], &kw, None).await.unwrap();
    let PyRep::KeyVal(sdep_kv) = scoop_depot else { panic!("expected KeyVal") };
    assert_eq!(sdep_kv.get("flagID"), Some(&PyRep::Integer(179)));
    ctx.db.with_mut_snapshot(|s| { s.characters.get_mut(&char_id).unwrap().active_ship_id = orca_id; });
    sess.ship_id = Some(orca_id);

    // Scoop (cargo hold) - foreign theft, anchored, and structure negative tests
    let can_theft_id = 820_006i64;
    seed_item(&ctx, can_theft_id, 3467, foreign_char_id, sys_id as i64, InventoryFlag::None, 1, true);
    spawn_space_item(&ctx, sys_id, can_theft_id, 3467, 340, 2, foreign_char_id, orca_pos + DVec3::new(250.0, 0.0, 0.0)).await;
    let can_theft_err = ctx.dispatch_rpc(&mut sess, "ship", None, "Scoop", &[PyRep::Integer(can_theft_id)], &kw, None).await.unwrap_err();
    assert_eq!(can_theft_err.code, "OwnershipViolation");

    ctx.db.with_mut_snapshot(|s| { s.sp6_lifecycle.space_object_meta.insert(can_theft_id, eve_db::PersistedSpaceObjectMeta { anchor_completed: true, ..Default::default() }); });
    let anch_err = ctx.dispatch_rpc(&mut sess, "ship", None, "Scoop", &[PyRep::Integer(can_theft_id)], &kw, None).await.unwrap_err();
    assert_eq!(anch_err.code, "CannotScoopAnchored");
    ctx.db.with_mut_snapshot(|s| { s.sp6_lifecycle.space_object_meta.remove(&can_theft_id); });

    let struct_id = 820_082i64;
    seed_item(&ctx, struct_id, 35832, char_id, sys_id as i64, InventoryFlag::None, 1, true);
    spawn_space_item(&ctx, sys_id, struct_id, 35832, 1657, 65, char_id, orca_pos + DVec3::new(260.0, 0.0, 0.0)).await;
    let struct_err = ctx.dispatch_rpc(&mut sess, "ship", None, "Scoop", &[PyRep::Integer(struct_id)], &kw, None).await.unwrap_err();
    assert_eq!(struct_err.code, "CannotScoopStructure");

    // Scoop unowned container into cargo hold
    ctx.db.with_mut_snapshot(|s| { s.items.get_mut(&can_theft_id).unwrap().owner_id = 0; });
    let scoop_res = ctx.dispatch_rpc(&mut sess, "ship", None, "Scoop", &[PyRep::Integer(can_theft_id)], &kw, None).await.unwrap();
    let PyRep::KeyVal(sc_kv) = scoop_res else { panic!("expected KeyVal") };
    assert_eq!(sc_kv.get("flagID"), Some(&PyRep::Integer(5)));

    // Foreign pilot cannot store a ship owned by someone else from space
    let foreign_space_ship = 820_050i64;
    seed_item(&ctx, foreign_space_ship, 587, foreign_char_id, sys_id as i64, InventoryFlag::None, 1, true);
    spawn_space_item(&ctx, sys_id, foreign_space_ship, 587, 25, 6, foreign_char_id, orca_pos + DVec3::new(300.0, 0.0, 0.0)).await;
    let store_foreign_space = ctx.dispatch_rpc(&mut sess, "ship", None, "StoreVessel", &[PyRep::Integer(foreign_space_ship), PyRep::Integer(orca_id)], &kw, None).await.unwrap_err();
    assert_eq!(store_foreign_space.code, "OwnershipViolation");

    // StoreVessel in space
    let live_frigate_id = 820_007i64;
    seed_item(&ctx, live_frigate_id, 587, foreign_char_id, sys_id as i64, InventoryFlag::None, 1, true);
    spawn_space_item(&ctx, sys_id, live_frigate_id, 587, 25, 6, foreign_char_id, orca_pos + DVec3::new(1000.0, 0.0, 0.0)).await;

    sess_foreign.station_id = None;
    sess_foreign.structure_id = None;
    sess_foreign.solar_system_id = Some(sys_id);
    sess_foreign.ship_id = Some(live_frigate_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&foreign_char_id) {
            ch.station_id = None; ch.structure_id = None; ch.solar_system_id = sys_id; ch.active_ship_id = live_frigate_id;
        }
    });

    let store_space = ctx.dispatch_rpc(&mut sess_foreign, "ship", None, "StoreVessel", &[PyRep::Integer(orca_id)], &kw, None).await.unwrap();
    let PyRep::KeyVal(ssp_kv) = store_space else { panic!("expected KeyVal") };
    let cap_id = ssp_kv.get("capsuleID").and_then(|v| v.as_i64()).unwrap();
    assert_eq!(ssp_kv.get("storedShipID").and_then(|v| v.as_i64()), Some(live_frigate_id));
    assert_eq!(ssp_kv.get("hostShipID").and_then(|v| v.as_i64()), Some(orca_id));
    assert_eq!(ssp_kv.get("flagID").and_then(|v| v.as_i64()), Some(90));
    assert_eq!(sess_foreign.ship_id, Some(cap_id));
    assert!(sys.get_ball_snapshot(live_frigate_id).await.unwrap().is_none());
    assert!(sys.get_ball_snapshot(cap_id).await.unwrap().is_some());

    // Second frigate stored: capsule reuse on StoreVessel
    let second_frigate_id = 820_008i64;
    seed_item(&ctx, second_frigate_id, 587, foreign_char_id, sys_id as i64, InventoryFlag::None, 1, true);
    spawn_space_item(&ctx, sys_id, second_frigate_id, 587, 25, 6, foreign_char_id, orca_pos + DVec3::new(600.0, 0.0, 0.0)).await;
    sess_foreign.ship_id = Some(second_frigate_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&foreign_char_id) { ch.active_ship_id = second_frigate_id; }
    });
    let store_second = ctx.dispatch_rpc(&mut sess_foreign, "ship", None, "StoreVessel", &[PyRep::Integer(orca_id)], &kw, None).await.unwrap();
    let PyRep::KeyVal(ssp2_kv) = store_second else { panic!("expected KeyVal") };
    let cap_id2 = ssp2_kv.get("capsuleID").and_then(|v| v.as_i64()).unwrap();
    assert_eq!(cap_id2, cap_id, "StoreVessel must reuse character's existing capsule");

    // Foreign-corp POS forcefield gating on BoardStoredShip and StoreVessel
    ctx.dispatch_rpc(&mut sess_foreign, "ship", None, "SetShipPassword", &[PyRep::String("wrong-pass".into())], &kw, None).await.unwrap();

    ctx.db.with_mut_snapshot(|s| {
        if let Some(t) = s.items.get_mut(&tower_id) { t.location_id = sys_id as i64; t.type_id = 16213; t.singleton = true; }
        s.item_positions.insert(tower_id, [orca_pos.x + 200.0, orca_pos.y, orca_pos.z]);
        if let Some(st) = s.starbase_settings.get_mut(&tower_id) {
            st.password = Some("pos-hostile".into());
            st.allow_corporation_members = false;
            st.use_alliance_standings = true;
            st.attack_standing_threshold = Some(0.0);
        }
    });

    // R-PW-02: Stranger with use_alliance_standings=true but wrong password is denied forcefield entry
    assert!(!can_enter_forcefield(&ctx, foreign_char_id, second_frigate_id, tower_id));

    // BoardStoredShip fails due to forcefield password mismatch
    let ff_board_err = ctx.dispatch_rpc(&mut sess_foreign, "ship", None, "BoardStoredShip", &[PyRep::Integer(orca_id), PyRep::Integer(second_frigate_id)], &kw, None).await.unwrap_err();
    assert_eq!(ff_board_err.code, "ForcefieldAccessDenied");

    // BoardStoredShip: foreign pilot cannot board Orca owner's stored ship
    let theft_err = ctx.dispatch_rpc(&mut sess_foreign, "ship", None, "BoardStoredShip", &[PyRep::Integer(orca_id), PyRep::Integer(spare_rifter_id)], &kw, None).await.unwrap_err();
    assert_eq!(theft_err.code, "OwnershipViolation");

    // Setting matching ship password grants forcefield access to board
    ctx.dispatch_rpc(&mut sess_foreign, "ship", None, "SetShipPassword", &[PyRep::String("pos-hostile".into())], &kw, None).await.unwrap();

    let _ = ctx.drain_notifications_for_char(foreign_char_id);
    let board_second = ctx.dispatch_rpc(&mut sess_foreign, "ship", None, "BoardStoredShip", &[PyRep::Integer(orca_id), PyRep::Integer(second_frigate_id)], &kw, None).await.unwrap();
    let PyRep::KeyVal(bsma2_kv) = board_second else { panic!("expected KeyVal") };
    assert_eq!(bsma2_kv.get("shipID").and_then(|v| v.as_i64()), Some(second_frigate_id));
    assert_eq!(ctx.db.with_snapshot(|s| s.items.get(&second_frigate_id).map(|i| i.owner_id)), Some(foreign_char_id));
    assert_eq!(sess_foreign.ship_id, Some(second_frigate_id));
    assert!(sys.get_ball_snapshot(cap_id).await.unwrap().is_none(), "capsule consumed on boarding stored ship in space");
    let space_board_notifs = ctx.drain_notifications_for_char(foreign_char_id);
    assert!(
        !space_board_notifs.iter().any(|n| n.event == "OnItemChange"),
        "in-space BoardStoredShip must suppress stored-ship (#13 gate) and capsule-tombstone (#12/#931) OnItemChange: {space_board_notifs:?}"
    );

    let vacated_char = sys
        .test_with_ballpark_async(move |bp| {
            bp.ball_slim_meta.get(&live_frigate_id).and_then(|m| m.char_id)
        })
        .await;
    assert_eq!(vacated_char, None, "vacated ship slim item char_id must be None");

    // Foreign pilot now in second_frigate_id. Test StoreVessel against forcefield:
    ctx.dispatch_rpc(&mut sess_foreign, "ship", None, "SetShipPassword", &[PyRep::String("wrong-pass".into())], &kw, None).await.unwrap();
    let ff_store_err = ctx.dispatch_rpc(&mut sess_foreign, "ship", None, "StoreVessel", &[PyRep::Integer(orca_id)], &kw, None).await.unwrap_err();
    assert_eq!(ff_store_err.code, "ForcefieldAccessDenied");

    // Setting matching password allows StoreVessel
    ctx.dispatch_rpc(&mut sess_foreign, "ship", None, "SetShipPassword", &[PyRep::String("pos-hostile".into())], &kw, None).await.unwrap();
    let ff_store_ok = ctx.dispatch_rpc(&mut sess_foreign, "ship", None, "StoreVessel", &[PyRep::Integer(orca_id)], &kw, None).await.unwrap();
    let PyRep::KeyVal(ff_s_kv) = ff_store_ok else { panic!("expected KeyVal") };
    assert_eq!(ff_s_kv.get("storedShipID").and_then(|v| v.as_i64()), Some(second_frigate_id));
}

#[tokio::test]
async fn test_r2_track4_corp_hangars_structures_and_market() {
    let ctx = new_test_ctx();
    let mut sess = SessionState::new(8901);
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    let kw = HashMap::new();
    let char_id = 90_000_001i64;
    let foreign_char_id = 90_000_002i64;
    let station_id = 60_003_760i64;
    let sys_id = 30_000_142u32;
    ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(char_id)], &kw, None).await.unwrap();
    let corp_id = 98_000_001_i64;
    sess.corporation_id = Some(corp_id);
    sess.corp_role = u64::MAX;
    ctx.db.with_mut_snapshot(|s| {
        if let Some(ch) = s.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
        }
        let corp = s
            .corporations
            .entry(corp_id)
            .or_insert_with(|| eve_db::CorporationRecord::new(corp_id, "Test Corp", "TSTC", char_id));
        corp.members.insert(char_id);
        corp.member_roles.insert(char_id, u64::MAX);
        s.corp_role_assignments.insert(
            (corp_id, char_id),
            eve_db::snapshot_ext::CorpMemberRoleAssignment {
                character_id: char_id,
                roles: u64::MAX,
                roles_at_hq: u64::MAX,
                roles_at_base: u64::MAX,
                roles_at_other: u64::MAX,
                ..Default::default()
            },
        );
    });

    // 1. Issue #86: Splitting a stack from CorpSAG1 preserves corp_id on the residual stack
    let corp_stack_id = 890_001i64;
    seed_item(&ctx, corp_stack_id, 34, corp_id, station_id, InventoryFlag::CorpSAG1, 100, false);
    let mut split_kw = HashMap::new();
    split_kw.insert("qty".into(), PyRep::Integer(40));
    let _ = ctx.dispatch_rpc(&mut sess, "invbroker", None, "Add", &[PyRep::Integer(corp_stack_id), PyRep::Integer(station_id), PyRep::Integer(4)], &split_kw, None).await.unwrap();
    let (res_owner, res_qty) = ctx.db.with_snapshot(|s| {
        let it = s.items.get(&corp_stack_id).unwrap();
        (it.owner_id, it.quantity)
    });
    assert_eq!(res_owner, corp_id, "Residual stack in CorpSAG1 must retain corporation owner_id");
    assert_eq!(res_qty, 60);

    // 2. Issue #97: GetBlueprintDataByOwner & GetJobsByOwner reject foreign owner_id
    let bp_err = ctx.dispatch_rpc(&mut sess, "blueprintManager", None, "GetBlueprintDataByOwner", &[PyRep::Integer(foreign_char_id)], &kw, None).await.unwrap_err();
    assert_eq!(bp_err.code, "IndustryBlueprintAccessDenied");
    let job_err = ctx.dispatch_rpc(&mut sess, "industryManager", None, "GetJobsByOwner", &[PyRep::Integer(foreign_char_id)], &kw, None).await.unwrap_err();
    assert_eq!(job_err.code, "IndustryJobAccessDenied");

    // 3. Issue #82: LootAll rejects foreign Mobile Depot (group 1246, type 33474)
    let ship_id = sess.ship_id.unwrap_or(100_000_001);
    sess.station_id = None;
    sess.solar_system_id = Some(sys_id);
    ctx.db.with_mut_snapshot(|s| {
        if let Some(ch) = s.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.solar_system_id = sys_id;
            ch.active_ship_id = ship_id;
        }
        if let Some(sh) = s.items.get_mut(&ship_id) {
            sh.location_id = sys_id as i64;
            sh.flag = InventoryFlag::None;
        }
    });
    spawn_space_item(&ctx, sys_id, ship_id, 587, 25, 6, char_id, DVec3::ZERO).await;
    let foreign_depot_id = 890_002i64;
    seed_item(&ctx, foreign_depot_id, 33474, foreign_char_id, sys_id as i64, InventoryFlag::None, 1, true);
    seed_item(&ctx, 890_003i64, 34, foreign_char_id, foreign_depot_id, InventoryFlag::Cargo, 10, false);
    spawn_space_item(&ctx, sys_id, foreign_depot_id, 33474, 1246, 22, foreign_char_id, DVec3::new(500.0, 0.0, 0.0)).await;
    let loot_err = ctx.dispatch_rpc(&mut sess, "invbroker", None, "LootAll", &[PyRep::Integer(foreign_depot_id)], &kw, None).await.unwrap_err();
    assert_eq!(loot_err.code, "AccessDenied");
}

#[tokio::test]
async fn test_r2_track5_economy_market_and_trading() {
    let ctx = new_test_ctx();
    let mut sess = SessionState::new(8951);
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    let kw = HashMap::new();
    let char_id = 90_000_001i64;
    let station_id = 60_003_760i64;
    ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(char_id)], &kw, None).await.unwrap();

    // 1. Issue #96: GetCorporationOrders rejects foreign corp_id
    let foreign_corp_err = ctx.dispatch_rpc(&mut sess, "marketProxy", None, "GetCorporationOrders", &[PyRep::Integer(98_999_999)], &kw, None).await.unwrap_err();
    assert_eq!(foreign_corp_err.code, "AccessDenied");

    // 2. Issue #99: WithdrawPlexFromVault rejects i32::MAX + 10 overflow BEFORE debiting vault
    ctx.db.with_mut_snapshot(|s| {
        s.adjust_plex_vault(char_id, 5_000_000_000);
    });
    let bal_before = ctx.db.with_snapshot(|s| s.plex_vault_balance(char_id));
    let overflow_qty = (i32::MAX as i64) + 10;
    let plex_err = ctx.dispatch_rpc(&mut sess, "invbroker", None, "WithdrawPlexFromVault", &[PyRep::Integer(overflow_qty), PyRep::Integer(station_id), PyRep::Integer(4)], &kw, None).await.unwrap_err();
    assert_eq!(plex_err.code, "InvalidArgument");
    let bal_after = ctx.db.with_snapshot(|s| s.plex_vault_balance(char_id));
    assert_eq!(bal_before, bal_after, "PLEX vault must not be debited on i32 overflow");

    // Also reject invalid fitted flag (e.g. LoSlot0 = 11)
    let flag_err = ctx.dispatch_rpc(&mut sess, "invbroker", None, "WithdrawPlexFromVault", &[PyRep::Integer(10), PyRep::Integer(station_id), PyRep::Integer(11)], &kw, None).await.unwrap_err();
    assert_eq!(flag_err.code, "InvalidFlag");

    // 3. Issue #100: Direct trade rejects OfferMoney / MakeOffer if a participant undocks
    let char_b = 90_000_002i64;
    let char_b_uid = ctx.db.with_mut_snapshot(|s| {
        let ch = s.characters.get_mut(&char_b).expect("char_b");
        ch.station_id = Some(station_id);
        ch.user_id
    });
    ctx.db
        .acquire_online_lock(char_b_uid, 8952, Some(char_b), false, ctx.now_unix())
        .unwrap();
    let init_res = ctx.dispatch_rpc(&mut sess, "trademgr", None, "InitiateTrade", &[PyRep::Integer(char_b)], &kw, None).await.unwrap();
    let trade_id = if let Some(tid) = init_res
        .dict_get("tradeContainerID")
        .or_else(|| init_res.dict_get("tradeID"))
        .and_then(|v| v.as_i64())
    {
        tid
    } else if let Some(bid) = eve_testkit::client_harness::extract_bound_id_from_wire_rep(&init_res) {
        ctx.dispatch_rpc(&mut sess, "trademgr", None, "List", &[PyRep::Integer(bid as i64)], &kw, None)
            .await
            .unwrap()
            .dict_get("tradeContainerID")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
    } else {
        0
    };
    ctx.db.with_mut_snapshot(|s| {
        if let Some(cb) = s.characters.get_mut(&char_b) {
            cb.station_id = None;
            cb.structure_id = None;
        }
    });
    let trade_err = ctx.dispatch_rpc(&mut sess, "trademgr", None, "OfferMoney", &[PyRep::Integer(trade_id), PyRep::Real(1000.0)], &kw, None).await.unwrap_err();
    assert_eq!(trade_err.code, "NotDockedAtStation");
}

#[tokio::test]
async fn test_r2_track6_quasar_esi_and_protocol() {
    let ctx = new_test_ctx();
    let mut sess = SessionState::new(8991);
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    let kw = HashMap::new();
    let char_id = 90_000_001i64;
    ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(char_id)], &kw, None).await.unwrap();

    // 1. Issue #101: LSC SendMessage rejects spoofing a foreign solar system or corporation channel
    let chat_sys_err = ctx.dispatch_rpc(
        &mut sess,
        "LSC",
        None,
        "SendMessage",
        &[PyRep::String("solarsystemid2:30002187".into()), PyRep::String("spoofed".into())],
        &kw,
        None,
    ).await.unwrap_err();
    assert_eq!(chat_sys_err.code, "ChannelAccessDenied");

    let chat_corp_err = ctx.dispatch_rpc(
        &mut sess,
        "LSC",
        None,
        "SendMessage",
        &[PyRep::String("corpid:98999999".into()), PyRep::String("spoofed".into())],
        &kw,
        None,
    ).await.unwrap_err();
    assert_eq!(chat_corp_err.code, "ChannelAccessDenied");

    // 2. Issue #101: mailMgr.SendMail rejects sending mass mail to a foreign corporation
    ctx.db.with_mut_snapshot(|s| {
        s.corporations.insert(
            98_999_999,
            { let mut __corp = eve_db::CorporationRecord::default();
                __corp.corporation_id = 98_999_999;
                __corp.name = "Foreign Corp".into();
                __corp.ticker = "FRGN".into();
                __corp.ceo_id = 90_000_002;
                __corp.members = [90_000_002].into_iter().collect();
                __corp },
        );
    });
    let mail_err = ctx.dispatch_rpc(
        &mut sess,
        "mailMgr",
        None,
        "SendMail",
        &[
            PyRep::List(Vec::new()),
            PyRep::None,
            PyRep::Integer(98_999_999),
            PyRep::String("Spam".into()),
            PyRep::String("Body".into()),
        ],
        &kw,
        None,
    ).await.unwrap_err();
    assert_eq!(mail_err.code, "CorpMailAccessDenied");

    // 3. Issue #109: shipCosmeticsMgr.GetEnabledCosmetics returns persisted ship_logos from quasar_cosmetics_live
    let ship_id = sess.ship_id.unwrap_or(100_000_001);
    let ship_tid = ctx.db.with_snapshot(|s| s.items.get(&ship_id).map(|i| i.type_id).unwrap_or(587));
    eve_server::services::quasar_auth_user::with_identity_store(&ctx.db, |id| {
        id.char_corp_logo_ships.entry(char_id as u64).or_default().push(u64::from(ship_tid));
    });
    ctx.db.with_mut_snapshot(|s| {
        let mut live = eve_server::services::quasar_cosmetics_live::CosmeticsLiveData::default();
        let mut slots = std::collections::BTreeMap::new();
        slots.insert(0, 2u8);
        live.ship_logos.insert(ship_id as u64, slots);
        s.quasar_state_blobs.insert("quasar_cosmetics_live".into(), serde_json::to_string(&live).unwrap());
    });
    let enabled_res = ctx.dispatch_rpc(
        &mut sess,
        "shipCosmeticsMgr",
        None,
        "GetEnabledCosmetics",
        &[PyRep::Integer(ship_id)],
        &kw,
        None,
    ).await.unwrap();
    let PyRep::Dict(entries) = enabled_res else { panic!("expected Dict") };
    assert_eq!(entries.len(), 1);
}

#[tokio::test]
async fn test_gh_1070_docked_board_from_capsule_removes_capsule_and_refreshes_inventory() {
    // parity: rpc:ship.Board
    // parity: rpc:ship.LeaveShip
    eve_testkit::attest(&["rpc:ship.Board", "rpc:ship.LeaveShip"]);
    let ctx = new_test_ctx();
    let kw = HashMap::new();
    let char_id = 90_000_001i64;
    let station_id = 60_003_760i64;
    let ship_id = 100_000_001i64;

    let mut harness = common::new_wire_harness(&ctx, 88_070);
    harness
        .call_ok(
            "authentication",
            None,
            "Login",
            &[
                PyRep::String("demo".into()),
                PyRep::String("demo-secret".into()),
            ],
            &kw,
        )
        .await;
    harness
        .call_ok(
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            &[PyRep::Integer(char_id)],
            &kw,
        )
        .await;

    // 1. Station docked: LeaveShip creates capsule (type 670) in station hangar.
    ctx.advance_secs(12);
    let leave_rep = harness.call_ok("ship", None, "LeaveShip", &[], &kw).await;
    let capsule_id = leave_rep.as_i64().expect("capsule_id from LeaveShip");
    assert_ne!(capsule_id, ship_id);
    assert_eq!(
        ctx.db.with_snapshot(|s| s.items.get(&capsule_id).map(|i| (i.type_id, i.location_id, i.flag))),
        Some((670, station_id, InventoryFlag::Hangar))
    );

    // Bind station ships hangar inventory (container 10002) and confirm capsule is present before Board.
    let bind_station = harness
        .call_ok(
            "invbroker",
            None,
            "MachoBindObject",
            &[
                PyRep::Integer(station_id),
                PyRep::Tuple(vec![
                    PyRep::String("GetInventory".into()),
                    PyRep::Tuple(vec![PyRep::Integer(10_002)]),
                    PyRep::Dict(Vec::new()),
                ]),
            ],
            &kw,
        )
        .await;
    let inv_bid = eve_testkit::client_harness::extract_bound_id_from_wire_rep(&bind_station)
        .expect("expected bound inventory id");

    let list_before = harness
        .call_ok("invbroker", Some(inv_bid), "List", &[PyRep::Integer(4)], &kw)
        .await;
    let extract_row_ids_and_types = |rep: &PyRep| -> Vec<(i64, i64, i64)> {
        let items = match rep {
            PyRep::ObjectEx { list, .. } => list.clone(),
            PyRep::List(items) => items.clone(),
            _ => Vec::new(),
        };
        items
            .into_iter()
            .filter_map(|r| {
                let item_id = r.dbrow_get("itemID")?.as_i64()?;
                let type_id = r.dbrow_get("typeID")?.as_i64()?;
                let loc_id = r.dbrow_get("locationID")?.as_i64()?;
                Some((item_id, type_id, loc_id))
            })
            .collect()
    };
    let rows_before = extract_row_ids_and_types(&list_before);
    assert!(
        rows_before.iter().any(|&(id, tid, loc)| id == capsule_id && tid == 670 && loc == station_id),
        "Capsule {capsule_id} should be in station hangar before boarding ship: {rows_before:?}"
    );

    let _ = harness.drain_notifications();
    ctx.advance_secs(12);
    let board_out = harness
        .call_exchange("ship", None, "Board", &[PyRep::Integer(ship_id)], &kw)
        .await;
    assert!(board_out.result.is_ok(), "ship.Board must succeed: {:?}", board_out.result);

    // Capsule must be removed from DB snapshot and from station hangar List(4).
    assert!(
        ctx.db.with_snapshot(|s| !s.items.contains_key(&capsule_id)),
        "Capsule {capsule_id} must be removed from snapshot when boarding ship {ship_id}"
    );
    let list_after = harness
        .call_ok("invbroker", Some(inv_bid), "List", &[PyRep::Integer(4)], &kw)
        .await;
    let rows_after = extract_row_ids_and_types(&list_after);
    assert!(
        !rows_after.iter().any(|&(id, tid, _)| id == capsule_id || tid == 670),
        "Station hangar List(4) must not contain Capsule (670) after boarding ship: {rows_after:?}"
    );
    assert!(
        rows_after.iter().any(|&(id, _, loc)| id == ship_id && loc == station_id),
        "Boarded ship {ship_id} must remain in station hangar: {rows_after:?}"
    );

    // Verify wire frame ordering required by V24 Inventory.OnInvChangeAny:
    // SessionChangeNotification (updating session.shipid from capsule_id -> ship_id; macho_listener
    // suppresses duplicate OnSessionChanged in notifications when SessionChangeNotification is sent)
    // MUST precede OnItemChange moving capsule_id from station_id to locationJunkyard (6)
    // so GetActiveShip() == ship_id when OnInvChangeAny runs.
    assert!(
        !board_out.session_change_packets.is_empty(),
        "SessionChangeNotification must be emitted on ship.Board"
    );
    let is_capsule_tombstone = |args: &[PyRep], old_loc: i64, cap_id: i64| -> bool {
        let Some(row) = args.first() else {
            return false;
        };
        let item_id = row.dbrow_get("itemID").and_then(|v| v.as_i64());
        let type_id = row.dbrow_get("typeID").and_then(|v| v.as_i64());
        let new_loc = row.dbrow_get("locationID").and_then(|v| v.as_i64());
        let new_flag = row.dbrow_get("flagID").and_then(|v| v.as_i64());
        let new_qty = row.dbrow_get("quantity").and_then(|v| v.as_i64());
        let Some(PyRep::Dict(entries)) = args.get(1) else {
            return false;
        };
        let find_change = |ix: i64| {
            entries
                .iter()
                .find_map(|(k, v)| (k == &PyRep::Integer(ix)).then(|| v.as_i64()).flatten())
        };
        item_id == Some(cap_id)
            && type_id == Some(670)
            && new_loc == Some(6)
            && new_flag == Some(0)
            && new_qty == Some(0)
            && find_change(3) == Some(old_loc)
            && find_change(4) == Some(4)
            && find_change(9) == Some(1)
            && find_change(5).is_none()
    };
    let is_target_hull_item_change = |args: &[PyRep], expected_ship_id: i64| -> bool {
        args.first()
            .and_then(|row| row.dbrow_get("itemID"))
            .and_then(|v| v.as_i64())
            == Some(expected_ship_id)
    };
    assert!(
        !board_out.notifications.iter().any(|(ev, args)| {
            ev == "OnItemChange" && is_target_hull_item_change(args, ship_id)
        }),
        "Docked ship.Board must not emit synthetic target-hull OnItemChange (#931 site #7): {:?}",
        board_out.notifications
    );
    let sess_change_frame_idx = board_out
        .frames
        .iter()
        .position(|f| matches!(&f.kind, eve_testkit::client_harness::ClientWireFrameKind::SessionChange { .. }))
        .expect("SessionChange frame must be present in board_out.frames");
    let cap_item_change_frame_idx = board_out
        .frames
        .iter()
        .position(|f| {
            matches!(
                &f.kind,
                eve_testkit::client_harness::ClientWireFrameKind::Notification { event, args }
                    if event == "OnItemChange" && is_capsule_tombstone(args, station_id, capsule_id)
            )
        })
        .expect("Capsule tombstone OnItemChange frame must be present in board_out.frames");
    assert!(
        sess_change_frame_idx < cap_item_change_frame_idx,
        "SessionChange frame (idx {sess_change_frame_idx}) must precede capsule tombstone OnItemChange frame (idx {cap_item_change_frame_idx})"
    );
    let notifs = &board_out.notifications;
    assert!(
        notifs
            .iter()
            .any(|(ev, args)| ev == "OnItemChange" && is_capsule_tombstone(args, station_id, capsule_id)),
        "Canonical OnItemChange tombstone moving capsule to locationJunkyard (6) with flagID=0, quantity=0, and changes {{3: station_id, 4: 4, 9: 1}} (without ixQuantity 5) must be emitted"
    );

    // 2. Upwell structure docked: LeaveShip -> Board also removes capsule and emits OnItemChange after SessionChange.
    let structure_id = 1_030_000_001_070i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            structure_id,
            eve_db::UpwellStructureRecord {
                structure_id,
                type_id: 35_832,
                owner_corp_id: 1_000_009,
                solar_system_id: 30_000_142,
                name: "GH1070 Keepstar".into(),
                position: [100_000.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: 10_000.0,
                armor_hp: 10_000.0,
                hull_hp: 10_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = Some(structure_id);
        }
        if let Some(ship) = snap.items.get_mut(&ship_id) {
            ship.location_id = structure_id;
            ship.flag = InventoryFlag::Hangar;
        }
    });
    harness.transport_mut().inner.session.station_id = None;
    harness.transport_mut().inner.session.structure_id = Some(structure_id);

    ctx.advance_secs(12);
    let struct_leave_rep = harness.call_ok("ship", None, "LeaveShip", &[], &kw).await;
    let struct_cap_id = struct_leave_rep.as_i64().expect("structure capsule id");
    assert_eq!(
        ctx.db.with_snapshot(|s| s.items.get(&struct_cap_id).map(|i| (i.type_id, i.location_id, i.flag))),
        Some((670, structure_id, InventoryFlag::Hangar))
    );

    let _ = harness.drain_notifications();
    ctx.advance_secs(12);
    let struct_board_out = harness
        .call_exchange("ship", None, "Board", &[PyRep::Integer(ship_id)], &kw)
        .await;
    assert!(struct_board_out.result.is_ok(), "structure ship.Board must succeed: {:?}", struct_board_out.result);
    assert!(
        ctx.db.with_snapshot(|s| !s.items.contains_key(&struct_cap_id)),
        "Structure-docked capsule {struct_cap_id} must be removed when boarding ship {ship_id}"
    );
    assert!(
        !struct_board_out.notifications.iter().any(|(ev, args)| {
            ev == "OnItemChange" && is_target_hull_item_change(args, ship_id)
        }),
        "Structure docked ship.Board must not emit synthetic target-hull OnItemChange (#931 site #7): {:?}",
        struct_board_out.notifications
    );
    let struct_sess_frame_idx = struct_board_out
        .frames
        .iter()
        .position(|f| matches!(&f.kind, eve_testkit::client_harness::ClientWireFrameKind::SessionChange { .. }))
        .expect("SessionChange frame on structure Board");
    let struct_item_frame_idx = struct_board_out
        .frames
        .iter()
        .position(|f| {
            matches!(
                &f.kind,
                eve_testkit::client_harness::ClientWireFrameKind::Notification { event, args }
                    if event == "OnItemChange" && is_capsule_tombstone(args, structure_id, struct_cap_id)
            )
        })
        .expect("Capsule tombstone OnItemChange frame on structure Board");
    assert!(struct_sess_frame_idx < struct_item_frame_idx);
    let struct_notifs = &struct_board_out.notifications;
    assert!(
        struct_notifs
            .iter()
            .any(|(ev, args)| ev == "OnItemChange" && is_capsule_tombstone(args, structure_id, struct_cap_id)),
        "Canonical OnItemChange tombstone moving structure capsule to locationJunkyard (6)"
    );
}

}

#[tokio::test]
async fn insurance_payout_default_40pct_and_concord_suppression() {
    // parity: feat:combat.insurance-payout, feat:combat.insurance-contracts, feat:combat.insurance-buy
    eve_testkit::attest(&[
        "feat:combat.insurance-payout",
        "feat:combat.insurance-contracts",
        "feat:combat.insurance-buy",
    ]);

    let ctx = new_test_ctx();
    let kw = HashMap::new();
    let mut sess = SessionState::new(8899);
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    let char_id = 90_000_001_i64;
    let attacker_id = 90_000_002_i64;
    let station_id = 60_003_760_i64;
    let sys_id = 30_000_142_u32;
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(char_id)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID");

    let rifter_type = 587_u32;
    let base_price = eve_server::formulas::compute_ship_insurance_reference_value(&ctx.sde, rifter_type);
    let (_, expected_40pct) = eve_server::formulas::compute_insurance_quote(base_price, 0.40);
    assert!(expected_40pct > 0.0, "Rifter 40% default insurance payout must be > 0");

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let spawn_ship_in_space = |ship_id: i64| {
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                ship_id,
                InventoryItemRecord {
                    item_id: ship_id,
                    type_id: rifter_type,
                    owner_id: char_id,
                    location_id: sys_id as i64,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.station_id = None;
                ch.solar_system_id = sys_id;
                ch.active_ship_id = ship_id;
            }
        });
    };

    // 1. Uninsured ship destroyed by normal attacker pays default 40% payout
    let ship_uninsured = 920_801_i64;
    spawn_ship_in_space(ship_uninsured);
    let _ = sys_handle
        .spawn_ball_with_combat(
            eve_destiny::Ball {
                id: ship_uninsured,
                type_id: rifter_type,
                position: glam::DVec3::ZERO,
                velocity: glam::DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 0.5,
                mass: 1_000_000.0,
                radius: 30.0,
                speed_fraction: 0.0,
                mode: eve_destiny::MovementMode::Stop,
            },
            ctx.build_type_combat_state(rifter_type),
        )
        .await;
    let bal_before_uninsured = ctx.db.with_snapshot(|s| s.characters.get(&char_id).unwrap().balance);
    let res_uninsured = eve_server::combat::death_pipeline::execute_death_pipeline_sync(
        &ctx,
        sys_id,
        char_id,
        ship_uninsured,
        attacker_id,
        glam::DVec3::ZERO,
        11,
    )
    .expect("uninsured ship destruction");
    assert!(
        (res_uninsured.insurance_payout_isk - expected_40pct).abs() < 1e-2,
        "uninsured ship must pay 40% default ({expected_40pct}), got {}",
        res_uninsured.insurance_payout_isk
    );
    let bal_after_uninsured = ctx.db.with_snapshot(|s| s.characters.get(&char_id).unwrap().balance);
    assert_eq!(
        bal_after_uninsured.0 - bal_before_uninsured.0,
        eve_db::IskCents::from_f64_isk(res_uninsured.insurance_payout_isk).0,
        "wallet must be credited by exact 40% insurance payout"
    );

    let dock_for_insurance = |sess: &mut SessionState| {
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.station_id = Some(station_id);
            }
        });
        sess.station_id = Some(station_id);
    };

    // 2. Platinum insured ship (100% tier) pays full insured amount (> 40% default)
    let ship_insured = 920_802_i64;
    seed_item(&ctx, ship_insured, rifter_type, char_id, station_id, InventoryFlag::Hangar, 1, true);
    dock_for_insurance(&mut sess);
    let ins_res = ctx
        .dispatch_rpc(
            &mut sess,
            "insuranceSvc",
            None,
            "InsureShip",
            &[PyRep::Integer(ship_insured), PyRep::Real(1.0)],
            &kw,
            None,
        )
        .await
        .expect("InsureShip Platinum");
    let plat_payout = ins_res.dict_get("payoutISK").and_then(|v| v.as_f64()).unwrap();
    assert!(plat_payout > expected_40pct, "Platinum payout {plat_payout} must exceed 40% {expected_40pct}");

    spawn_ship_in_space(ship_insured);
    let _ = sys_handle
        .spawn_ball_with_combat(
            eve_destiny::Ball {
                id: ship_insured,
                type_id: rifter_type,
                position: glam::DVec3::new(500.0, 0.0, 0.0),
                velocity: glam::DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 0.5,
                mass: 1_000_000.0,
                radius: 30.0,
                speed_fraction: 0.0,
                mode: eve_destiny::MovementMode::Stop,
            },
            ctx.build_type_combat_state(rifter_type),
        )
        .await;
    let bal_before_plat = ctx.db.with_snapshot(|s| s.characters.get(&char_id).unwrap().balance);
    let res_plat = eve_server::combat::death_pipeline::execute_death_pipeline_sync(
        &ctx,
        sys_id,
        char_id,
        ship_insured,
        attacker_id,
        glam::DVec3::new(500.0, 0.0, 0.0),
        22,
    )
    .expect("Platinum insured ship destruction");
    assert!(
        (res_plat.insurance_payout_isk - plat_payout).abs() < 1e-2,
        "insured ship must pay full Platinum payout ({plat_payout}), got {}",
        res_plat.insurance_payout_isk
    );
    let bal_after_plat = ctx.db.with_snapshot(|s| s.characters.get(&char_id).unwrap().balance);
    assert_eq!(
        bal_after_plat.0 - bal_before_plat.0,
        eve_db::IskCents::from_f64_isk(res_plat.insurance_payout_isk).0
    );

    // 3. Negative variant: Criminal pilot destroyed by CONCORD suppresses insurance payout to 0.0
    let ship_concord = 920_803_i64;
    seed_item(&ctx, ship_concord, rifter_type, char_id, station_id, InventoryFlag::Hangar, 1, true);
    dock_for_insurance(&mut sess);
    let _ = ctx
        .dispatch_rpc(
            &mut sess,
            "insuranceSvc",
            None,
            "InsureShip",
            &[PyRep::Integer(ship_concord), PyRep::Real(1.0)],
            &kw,
            None,
        )
        .await
        .expect("InsureShip before CONCORD loss");
    spawn_ship_in_space(ship_concord);
    let _ = sys_handle
        .spawn_ball_with_combat(
            eve_destiny::Ball {
                id: ship_concord,
                type_id: rifter_type,
                position: glam::DVec3::new(1_000.0, 0.0, 0.0),
                velocity: glam::DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 0.5,
                mass: 1_000_000.0,
                radius: 30.0,
                speed_fraction: 0.0,
                mode: eve_destiny::MovementMode::Stop,
            },
            ctx.build_type_combat_state(rifter_type),
        )
        .await;
    let now_u = ctx.now_unix();
    ctx.crimewatch.write().unwrap().get_or_create(char_id).criminal_flag_until_unix = now_u + 900;
    let bal_before_concord = ctx.db.with_snapshot(|s| s.characters.get(&char_id).unwrap().balance);
    let res_concord = eve_server::combat::death_pipeline::execute_death_pipeline_sync(
        &ctx,
        sys_id,
        char_id,
        ship_concord,
        1_000_125,
        glam::DVec3::new(1_000.0, 0.0, 0.0),
        33,
    )
    .expect("CONCORD criminal execution");
    assert_eq!(
        res_concord.insurance_payout_isk, 0.0,
        "CONCORD criminal loss must suppress insurance payout to 0.0"
    );
    let bal_after_concord = ctx.db.with_snapshot(|s| s.characters.get(&char_id).unwrap().balance);
    assert_eq!(bal_after_concord, bal_before_concord, "CONCORD loss must credit 0 ISK");

    // 4. Negative variant: invalid ship ID in death pipeline returns Err cleanly
    let err_missing = eve_server::combat::death_pipeline::execute_death_pipeline_sync(
        &ctx,
        sys_id,
        char_id,
        999_999_999,
        attacker_id,
        glam::DVec3::ZERO,
        44,
    );
    assert!(err_missing.is_err(), "non-existent shipID must return Err");
}


