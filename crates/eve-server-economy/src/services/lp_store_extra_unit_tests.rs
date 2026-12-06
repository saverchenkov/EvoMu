//! Extra unit and mutation-killing tests for `services::lp_store`.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::lp_store::*;
use crate::services::pve_special_sites::{with_pve_special_reg, IncursionLPLogEntry};
use eve_db::{
    corp_roles, CorpMemberRoleAssignment, CorporationRecord, InventoryFlag, InventoryItemRecord,
    IskCents, WalletJournalEntry, WorldRepository,
};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::{NpcCorporationInfo, SdeRegistry};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn make_ctx() -> ServerContext {
    let db = Arc::new(WorldRepository::with_demo_seed());
    let _ = db.acquire_online_lock(1, 501, Some(90_000_001), true, 1_775_400_000);
    ServerContext::with_sde_and_repository(shared_sde(), db)
}

fn make_session(char_id: i64, corp_id: i64, station_id: Option<i64>) -> SessionState {
    let mut s = SessionState::new(9401);
    s.user_id = Some(1);
    s.character_id = Some(char_id);
    s.corporation_id = Some(corp_id);
    s.station_id = station_id;
    s.solar_system_id = Some(30_000_142);
    s
}

fn call_lp(
    ctx: &ServerContext,
    sess: &mut SessionState,
    svc: &str,
    method: &str,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    handle(ctx, sess, svc, method, args, &HashMap::new()).unwrap()
}

#[test]
fn mission_reward_corp_tax_player_vs_npc_and_station_hosted_corps() {
    let mut ctx = make_ctx();
    let char_id = 90_000_001_i64;
    let player_corp = 98_700_001_i64;
    let npc_corp = 1_000_035_i64;
    let fw_militia_corp = 1_000_180_i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = player_corp;
            ch.balance = IskCents::from_isk(500_000);
        }
        let mut corp = { let mut __corp = CorporationRecord::default();
            __corp.corporation_id = player_corp;
            __corp.name = "Tax Corp".into();
            __corp.ticker = "TAXC".into();
            __corp.ceo_id = char_id;
            __corp.tax_rate = 0.10;
            __corp };
        corp.ensure_wallet_divisions();
        snap.corporations.insert(player_corp, corp);
        for (eid, etype, amt, bal) in [
            (7001, "agent_mission_reward", 50_000, 450_000),
            (7002, "agent_mission_time_bonus_reward", 30_000, 480_000),
        ] {
            snap.wallet_journal.push(WalletJournalEntry {
                entry_id: eid, character_id: char_id, entry_type: etype.into(),
                amount: IskCents::from_isk(amt), balance_after: IskCents::from_isk(bal),
                reason: "Mission reward".into(),
            });
        }
        record_lp_reward_log(snap, char_id, npc_corp, 500, "Mission Completed".into(), 1000);
        record_lp_reward_log(snap, char_id, npc_corp, 500, "Mission Completed".into(), 1001);

        assert_eq!(snap.characters[&char_id].balance, IskCents::from_isk(492_000));
        assert_eq!(snap.corporations[&player_corp].division_balance(1), IskCents::from_isk(8_000));
        assert!(snap.wallet_journal.iter().any(|e| e.entry_type == "agent_mission_reward_corporation_tax"));
        assert!(snap.wallet_journal.iter().any(|e| e.entry_type == "agent_mission_time_bonus_reward_corporation_tax"));

        // NPC corp (11% tax) ignores < 100k ISK rewards and taxes >= 100k ISK rewards
        snap.characters.get_mut(&char_id).unwrap().corporation_id = npc_corp;
        for (eid, amt) in [(7003, 90_000), (7004, 200_000)] {
            snap.wallet_journal.push(WalletJournalEntry {
                entry_id: eid, character_id: char_id, entry_type: "agent_mission_reward".into(),
                amount: IskCents::from_isk(amt), balance_after: IskCents::from_isk(600_000),
                reason: "NPC mission".into(),
            });
        }
        record_lp_reward_log(snap, char_id, npc_corp, 100, "Mission Big".into(), 1002);
        assert_eq!(snap.characters[&char_id].balance, IskCents::from_isk(470_000));

        // FW militia NPC corp has 0% tax
        snap.characters.get_mut(&char_id).unwrap().corporation_id = fw_militia_corp;
        snap.wallet_journal.push(WalletJournalEntry {
            entry_id: 7005, character_id: char_id, entry_type: "agent_mission_reward".into(),
            amount: IskCents::from_isk(300_000), balance_after: IskCents::from_isk(770_000),
            reason: "FW mission".into(),
        });
        record_lp_reward_log(snap, char_id, fw_militia_corp, 100, "Mission FW".into(), 1003);
        assert_eq!(snap.characters[&char_id].balance, IskCents::from_isk(470_000));
    });

    assert!(station_hosted_lp_corps(&ctx.sde, 1_040_000_000_001).is_empty());
    assert!(station_hosted_lp_corps(&ctx.sde, 60_003_760).contains(&1_000_035));
    let sde_mut = Arc::make_mut(&mut ctx.sde);
    if let Some(jita) = sde_mut.stations.get(&60_003_760).cloned() {
        let mut fulcrum = jita;
        fulcrum.station_id = 60_015_187;
        sde_mut.stations.insert(60_015_187, fulcrum);
        let hosted = station_hosted_lp_corps(&ctx.sde, 60_015_187);
        for pirate_cid in [1_000_138, 1_000_436, 1_000_127, 1_000_437] {
            assert!(hosted.contains(&pirate_cid));
        }
    }
}

#[test]
fn take_offer_emits_item_wallet_and_lp_notifications_char_corp_and_zero_isk() {
    let ctx = make_ctx();
    let char_id = 90_000_001_i64;
    let player_corp = 98_700_099_i64;
    let station_id = 60_003_760_i64;
    let npc_corp = 1_000_035_i64;
    let bp_type_id = ctx.sde.blueprints.keys().next().copied();

    let mut sess = make_session(char_id, player_corp, Some(station_id));
    sess.corp_role = corp_roles::ROLE_DIRECTOR;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = player_corp;
            ch.station_id = Some(station_id);
            ch.balance = IskCents::from_isk(10_000_000);
            ch.loyalty_points.insert(npc_corp, 50_000);
            ch.standings.insert(npc_corp, 5.0);
        }
        let mut corp = CorporationRecord::default();
        corp.corporation_id = player_corp;
        corp.name = "Notify Unit Corp".into();
        corp.ticker = "NUC".into();
        corp.ceo_id = char_id;
        corp.members = [char_id].into_iter().collect();
        corp.member_roles = [(char_id, corp_roles::ROLE_DIRECTOR)].into_iter().collect();
        corp.hq_station_id = Some(station_id);
        corp.set_division_balance(1, IskCents::from_isk(25_000_000));
        corp.ensure_wallet_divisions();
        snap.corporations.insert(player_corp, corp);
        save_corp_lp_balances(snap, player_corp, &[(npc_corp, 50_000)].into_iter().collect());

        // Offer 1: trade-in + ISK + LP -> item reward
        register_lp_store_offer(
            snap,
            LPOffer {
                offer_id: 779_001,
                corp_id: npc_corp,
                type_id: 34,
                quantity: 50,
                lp_cost: 200,
                isk_cost: IskCents::from_isk(500),
                ak_cost: 0,
                req_items: vec![(35, 20)],
                min_standing: None,
            },
        );
        // Offer 2: 0 ISK -> must emit OnItemChange + OnLPChange without OnAccountChange
        register_lp_store_offer(
            snap,
            LPOffer {
                offer_id: 779_002,
                corp_id: npc_corp,
                type_id: 34,
                quantity: 25,
                lp_cost: 100,
                isk_cost: IskCents(0),
                ak_cost: 0,
                req_items: Vec::new(),
                min_standing: None,
            },
        );
        if let Some(bp_tid) = bp_type_id {
            register_lp_store_offer(
                snap,
                LPOffer {
                    offer_id: 779_003,
                    corp_id: npc_corp,
                    type_id: bp_tid,
                    quantity: 1,
                    lp_cost: 300,
                    isk_cost: IskCents::from_isk(1_000),
                    ak_cost: 0,
                    req_items: Vec::new(),
                    min_standing: None,
                },
            );
        }

        // Clear any demo-seed Pyerite stacks so trade-in consumption hits exactly 910_501 -> 910_502 / 910_601.
        snap.items
            .retain(|_, it| !(it.type_id == 35 && (it.owner_id == char_id || it.owner_id == player_corp)));

        // Personal trade-in stacks: 910_501 (10 -> tombstone) + 910_502 (25 -> 15)
        snap.items.insert(
            910_501,
            InventoryItemRecord {
                item_id: 910_501,
                type_id: 35,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 10,
                ..Default::default()
            },
        );
        snap.items.insert(
            910_502,
            InventoryItemRecord {
                item_id: 910_502,
                type_id: 35,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 25,
                ..Default::default()
            },
        );
        // Corp trade-in stack in CorpSAG1
        snap.items.insert(
            910_601,
            InventoryItemRecord {
                item_id: 910_601,
                type_id: 35,
                owner_id: player_corp,
                location_id: station_id,
                flag: InventoryFlag::CorpSAG1,
                quantity: 30,
                ..Default::default()
            },
        );
    });
    let _ = ctx.drain_notifications_for_char(char_id);

    // 0. Failed TakeOfferForCharacter must emit zero notifications.
    let fail = call_lp(
        &ctx,
        &mut sess,
        "LPStoreMgr",
        "TakeOfferForCharacter",
        &[PyRep::Integer(npc_corp), PyRep::Integer(779_001), PyRep::Integer(100)],
    );
    assert!(fail.is_err());
    assert!(ctx.drain_notifications_for_char(char_id).is_empty());

    // 1. Personal TakeOfferForCharacter with trade-in + ISK + LP
    let ok1 = call_lp(
        &ctx,
        &mut sess,
        "LPStoreMgr",
        "TakeOfferForCharacter",
        &[PyRep::Integer(npc_corp), PyRep::Integer(779_001), PyRep::Integer(1)],
    )
    .expect("TakeOfferForCharacter 779_001");
    let deliv1 = ok1.dict_get("deliveredItemID").and_then(|v| v.as_i64()).unwrap();
    let n1 = ctx.drain_notifications_for_char(char_id);
    assert!(n1.iter().any(|n| {
        n.event == "OnItemChange"
            && n.args.first().and_then(|a| a.dbrow_get("itemID")).and_then(|v| v.as_i64()) == Some(910_501)
            && n.args.first().and_then(|a| a.dbrow_get("locationID")).and_then(|v| v.as_i64()) == Some(6)
            && n.args.first().and_then(|a| a.dbrow_get("quantity")).and_then(|v| v.as_i64()) == Some(0)
            && matches!(n.args.get(1), Some(PyRep::Dict(d)) if d.contains(&(PyRep::Integer(9), PyRep::Integer(10))))
    }));
    assert!(n1.iter().any(|n| {
        n.event == "OnItemChange"
            && n.args.first().and_then(|a| a.dbrow_get("itemID")).and_then(|v| v.as_i64()) == Some(910_502)
            && n.args.first().and_then(|a| a.dbrow_get("quantity")).and_then(|v| v.as_i64()) == Some(15)
            && matches!(n.args.get(1), Some(PyRep::Dict(d)) if d.contains(&(PyRep::Integer(9), PyRep::Integer(25))))
    }));
    assert!(n1.iter().any(|n| {
        n.event == "OnItemChange"
            && n.args.first().and_then(|a| a.dbrow_get("itemID")).and_then(|v| v.as_i64()) == Some(deliv1)
            && n.args.first().and_then(|a| a.dbrow_get("quantity")).and_then(|v| v.as_i64()) == Some(50)
            && matches!(n.args.get(1), Some(PyRep::Dict(d)) if d.contains(&(PyRep::Integer(3), PyRep::Integer(0))))
    }));
    assert!(n1.iter().any(|n| {
        n.event == "OnAccountChange"
            && n.args.first().and_then(|a| a.as_str()) == Some("cash")
            && n.args.get(1).and_then(|a| a.as_i64()) == Some(char_id)
            && n.args.get(2).and_then(|a| a.as_f64()) == Some(9_999_500.0)
    }));
    assert!(n1.iter().any(|n| {
        n.event == "OnLPChange"
            && n.args.first().and_then(|a| a.as_str()) == Some("take_offer")
            && n.args.get(1).and_then(|a| a.as_i64()) == Some(npc_corp)
            && n.args.get(2).and_then(|a| a.as_i64()) == Some(50_000)
            && n.args.get(3).and_then(|a| a.as_i64()) == Some(49_800)
    }));

    // 2. Zero-ISK offer emits OnItemChange + OnLPChange without OnAccountChange
    let ok2 = call_lp(
        &ctx,
        &mut sess,
        "LPStoreMgr",
        "TakeOfferForCharacter",
        &[PyRep::Integer(npc_corp), PyRep::Integer(779_002), PyRep::Integer(1)],
    )
    .expect("TakeOfferForCharacter 779_002");
    let deliv2 = ok2.dict_get("deliveredItemID").and_then(|v| v.as_i64()).unwrap();
    let n2 = ctx.drain_notifications_for_char(char_id);
    assert!(n2.iter().any(|n| {
        n.event == "OnItemChange"
            && n.args.first().and_then(|a| a.dbrow_get("itemID")).and_then(|v| v.as_i64()) == Some(deliv2)
    }));
    assert!(n2.iter().any(|n| n.event == "OnLPChange"));
    assert!(!n2.iter().any(|n| n.event == "OnAccountChange"));

    // 3. BPC offer (if blueprints present in SDE) emits per-copy OnItemChange + OnBlueprintsUpdated
    if bp_type_id.is_some() {
        let _ok_bp = call_lp(
            &ctx,
            &mut sess,
            "LPStoreMgr",
            "TakeOfferForCharacter",
            &[PyRep::Integer(npc_corp), PyRep::Integer(779_003), PyRep::Integer(2)],
        )
        .expect("TakeOfferForCharacter BPC 2x");
        let n_bp = ctx.drain_notifications_for_char(char_id);
        assert_eq!(n_bp.iter().filter(|n| n.event == "OnItemChange").count(), 2);
        assert!(n_bp.iter().any(|n| n.event == "OnBlueprintsUpdated"));
        assert!(n_bp.iter().any(|n| n.event == "OnAccountChange"));
        assert!(n_bp.iter().any(|n| n.event == "OnLPChange"));
    }

    // 4. Corporate TakeOfferForCorporation emits corpid OnItemChange + CorpDeliveries + corp OnAccountChange + OnCorpLPChange
    let ok_corp = call_lp(
        &ctx,
        &mut sess,
        "LPStoreMgr",
        "TakeOfferForCorporation",
        &[PyRep::Integer(npc_corp), PyRep::Integer(779_001), PyRep::Integer(1)],
    )
    .expect("TakeOfferForCorporation 779_001");
    let corp_deliv = ok_corp.dict_get("deliveredItemID").and_then(|v| v.as_i64()).unwrap();
    let n_corp = ctx.drain_notifications_for_char(char_id);
    assert!(n_corp.iter().any(|n| {
        n.event == "OnItemChange"
            && n.id_type == "corpid"
            && n.args.first().and_then(|a| a.dbrow_get("itemID")).and_then(|v| v.as_i64()) == Some(910_601)
            && n.args.first().and_then(|a| a.dbrow_get("quantity")).and_then(|v| v.as_i64()) == Some(10)
    }));
    assert!(n_corp.iter().any(|n| {
        n.event == "OnItemChange"
            && n.id_type == "corpid"
            && n.args.first().and_then(|a| a.dbrow_get("itemID")).and_then(|v| v.as_i64()) == Some(corp_deliv)
            && n.args.first().and_then(|a| a.dbrow_get("flagID")).and_then(|v| v.as_i64()) == Some(InventoryFlag::CorpDeliveries as i64)
            && n.args.first().and_then(|a| a.dbrow_get("quantity")).and_then(|v| v.as_i64()) == Some(50)
    }));
    assert!(n_corp.iter().any(|n| {
        n.event == "OnAccountChange"
            && n.id_type == "corpid"
            && n.args.first().and_then(|a| a.as_str()) == Some("cash")
            && n.args.get(1).and_then(|a| a.as_i64()) == Some(player_corp)
            && n.args.get(2).and_then(|a| a.as_f64()) == Some(24_999_500.0)
    }));
    assert!(n_corp.iter().any(|n| {
        n.event == "OnCorpLPChange"
            && n.id_type == "corpid"
            && n.args.first().and_then(|a| a.as_str()) == Some("take_offer")
            && n.args.get(1).and_then(|a| a.as_i64()) == Some(npc_corp)
    }));
}

#[test]
fn take_offer_standing_militia_locked_tradein_and_corp_role_guards() {
    let ctx = make_ctx();
    let char_id = 90_000_001_i64;
    let player_corp = 98_700_002_i64;
    let station_id = 60_003_760_i64;
    let npc_corp = 1_000_035_i64;
    let mut sess = make_session(char_id, player_corp, Some(station_id));

    for bad_q in [0, i64::from(i32::MAX) + 1] {
        assert_eq!(
            call_lp(&ctx, &mut sess, "LPStoreMgr", "TakeOfferForCharacter", &[PyRep::Integer(npc_corp), PyRep::Integer(1), PyRep::Integer(bad_q)]).unwrap_err().code,
            "InvalidQuantity"
        );
    }
    sess.station_id = None;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
        }
    });
    assert_eq!(
        call_lp(&ctx, &mut sess, "LPStoreMgr", "TakeOfferForCharacter", &[PyRep::Integer(npc_corp), PyRep::Integer(1), PyRep::Integer(1)]).unwrap_err().code,
        "UserError"
    );
    sess.structure_id = Some(1_040_000_000_001);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.structure_id = Some(1_040_000_000_001);
        }
    });
    assert_eq!(
        call_lp(&ctx, &mut sess, "LPStoreMgr", "TakeOfferForCharacter", &[PyRep::Integer(npc_corp), PyRep::Integer(1), PyRep::Integer(1)]).unwrap_err().code,
        "StationServiceUnavailable"
    );
    sess.structure_id = None;
    sess.station_id = Some(station_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.structure_id = None;
            ch.station_id = Some(station_id);
        }
    });

    assert_eq!(
        call_lp(&ctx, &mut sess, "LPStoreMgr", "TakeOfferForCharacter", &[PyRep::Integer(1_000_125), PyRep::Integer(1), PyRep::Integer(1)]).unwrap_err().code,
        "InvalidStationCorpForLPStore"
    );
    assert_eq!(
        call_lp(&ctx, &mut sess, "LPStoreMgr", "TakeOfferForCharacter", &[PyRep::Integer(npc_corp), PyRep::Integer(999_999_999), PyRep::Integer(1)]).unwrap_err().code,
        "OfferNotFound"
    );

    ctx.db.with_mut_snapshot(|snap| {
        register_lp_store_offer(snap, LPOffer {
            offer_id: 778_001, corp_id: npc_corp, type_id: 34, quantity: 50,
            lp_cost: 200, isk_cost: IskCents::from_isk(500), ak_cost: 0,
            req_items: vec![(35, 10)], min_standing: Some(2.0),
        });
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = player_corp;
            ch.balance = IskCents::from_isk(100_000);
            ch.loyalty_points.insert(npc_corp, 1_000);
            ch.standings.insert(npc_corp, 0.5);
        }
        snap.corporations.insert(player_corp, { let mut __corp = CorporationRecord::default();
            __corp.corporation_id = player_corp;
            __corp.name = "Player Corp".into();
            __corp.ticker = "PLRC".into();
            __corp.ceo_id = 90_000_099;
            __corp });
    });

    assert_eq!(
        call_lp(&ctx, &mut sess, "LPStoreMgr", "TakeOfferForCharacter", &[PyRep::Integer(778_001), PyRep::Integer(1)]).unwrap_err().code,
        "InsufficientStanding"
    );

    // Raise standing to 3.0, clear any demo-seed type 35 items, and seed only damaged/locked/BPC/courier_cargo items -> MissingRequiredItems
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.retain(|_, it| !(it.owner_id == char_id && it.type_id == 35));
        snap.characters.get_mut(&char_id).unwrap().standings.insert(npc_corp, 3.0);
        snap.items.insert(910_001, InventoryItemRecord {
            item_id: 910_001, type_id: 35, owner_id: char_id, location_id: station_id,
            flag: InventoryFlag::Hangar, quantity: 20, is_blueprint_copy: true, ..Default::default()
        });
        snap.items.insert(910_002, InventoryItemRecord {
            item_id: 910_002, type_id: 35, owner_id: char_id, location_id: station_id,
            flag: InventoryFlag::Hangar, quantity: 20,
            dynamic_attributes: HashMap::from([(3, 5.0)]), ..Default::default()
        });
        snap.items.insert(910_003, InventoryItemRecord {
            item_id: 910_003, type_id: 35, owner_id: char_id, location_id: station_id,
            flag: InventoryFlag::Hangar, quantity: 20, ..Default::default()
        });
        snap.item_custom_names.insert(910_003, "courier_cargo:999".into());
    });
    assert_eq!(
        call_lp(&ctx, &mut sess, "LPStoreMgr", "TakeOfferForCharacter", &[PyRep::Integer(778_001), PyRep::Integer(1)]).unwrap_err().code,
        "MissingRequiredItems"
    );

    let ship_id = 910_010_i64;
    sess.ship_id = Some(ship_id);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(ship_id, InventoryItemRecord {
            item_id: ship_id, type_id: 587, owner_id: char_id, location_id: station_id,
            flag: InventoryFlag::Hangar, quantity: 1, singleton: true, ..Default::default()
        });
        snap.items.insert(910_011, InventoryItemRecord {
            item_id: 910_011, type_id: 35, owner_id: char_id, location_id: ship_id,
            flag: InventoryFlag::Cargo, quantity: 25, ..Default::default()
        });
        snap.items.insert(910_012, InventoryItemRecord {
            item_id: 910_012, type_id: 35, owner_id: player_corp, location_id: station_id,
            flag: InventoryFlag::CorpSAG1, quantity: 25, ..Default::default()
        });
    });
    assert_eq!(
        call_lp(&ctx, &mut sess, "LPStoreMgr", "TakeOfferForCorporation", &[PyRep::Integer(778_001), PyRep::Integer(1)]).unwrap_err().code,
        "InsufficientCorporationRole"
    );

    let ok_take = call_lp(&ctx, &mut sess, "LPStoreMgr", "TakeOfferForCharacter", &[PyRep::Integer(778_001), PyRep::Integer(1)])
        .expect("TakeOfferForCharacter from ship cargo");
    assert_eq!(ok_take.dict_get("remainingLP").and_then(|v| v.as_i64()), Some(800));
    assert_eq!(ctx.db.with_snapshot(|s| s.items[&910_011].quantity), 15);
}

#[test]
fn concord_lp_exchange_transfers_corp_balances_and_delayed_rewards() {
    let mut ctx = make_ctx();
    let char_id = 90_000_001_i64;
    let player_corp = 98_700_003_i64;
    let other_corp = 98_700_004_i64;
    let station_id = 60_003_760_i64;
    let soe_corp = 1_000_130_i64;
    let pirate_corp = 1_000_135_i64;

    let sde_mut = Arc::make_mut(&mut ctx.sde);
    for (cid, name, ticker, fid) in [
        (soe_corp, "Sisters of EVE", "SOE", 500_016),
        (pirate_corp, "Mordu's Legion", "MRDU", 500_018),
    ] {
        sde_mut.npc_corporations.insert(cid, NpcCorporationInfo {
            corporation_id: cid, name: name.into(), ticker_name: ticker.into(),
            faction_id: Some(fid), solar_system_id: Some(30_000_142),
            station_id: Some(station_id), tax_rate: 0.0, ceo_id: None,
        });
    }

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = player_corp;
            ch.station_id = Some(station_id);
            ch.loyalty_points.insert(CONCORD_CORP_ID, 1_000);
        }
        snap.corporations.insert(player_corp, { let mut __corp = CorporationRecord::default();
            __corp.corporation_id = player_corp;
            __corp.name = "Player Corp".into();
            __corp.ticker = "PLRC".into();
            __corp.ceo_id = 90_000_099;
            __corp });
    });

    let mut sess = make_session(char_id, player_corp, Some(station_id));
    assert_eq!(
        call_lp(&ctx, &mut sess, "LPSvc", "GetAllMyCorporationWalletLPBalances", &[PyRep::Integer(other_corp)]).unwrap_err().message,
        "CrpAccessDenied"
    );
    assert_eq!(
        call_lp(&ctx, &mut sess, "LPSvc", "GetAllMyCorporationWalletLPBalances", &[]).unwrap_err().message,
        "CrpAccessDenied"
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.corp_role_assignments.insert(
            (player_corp, char_id),
            CorpMemberRoleAssignment {
                character_id: char_id,
                roles: corp_roles::ROLE_JUNIOR_ACCOUNTANT,
                ..Default::default()
            },
        );
    });
    assert!(call_lp(&ctx, &mut sess, "LPSvc", "GetAllMyCorporationWalletLPBalances", &[]).is_ok());

    assert_eq!(
        call_lp(&ctx, &mut sess, "LPSvc", "TransferLPFromMyWalletToOtherCorp", &[]).unwrap_err().code,
        "InvalidTargetCorp"
    );
    assert_eq!(
        call_lp(&ctx, &mut sess, "LPSvc", "TransferLPFromMyWalletToOtherCorp", &[PyRep::Integer(player_corp), PyRep::Integer(0), PyRep::Integer(10)]).unwrap_err().code,
        "InvalidCorpID"
    );
    assert_eq!(
        call_lp(&ctx, &mut sess, "LPSvc", "TransferLPFromMyWalletToOtherCorp", &[PyRep::Integer(player_corp), PyRep::Integer(soe_corp), PyRep::Integer(0)]).unwrap_err().code,
        "InvalidLPAmount"
    );
    assert_eq!(
        call_lp(&ctx, &mut sess, "LPSvc", "TransferLPFromMyWalletToOtherCorp", &[PyRep::Integer(99_999_999), PyRep::Integer(soe_corp), PyRep::Integer(10)]).unwrap_err().code,
        "CorporationNotFound"
    );
    assert_eq!(
        call_lp(&ctx, &mut sess, "LPSvc", "TransferLPFromMyCorpWalletToOtherCorp", &[PyRep::Integer(player_corp), PyRep::Integer(soe_corp), PyRep::Integer(10)]).unwrap_err().code,
        "InvalidTargetCorp"
    );

    for bad_corp in [0, CONCORD_CORP_ID, 1_000_180, 1_000_139, 99_999_999, pirate_corp] {
        assert_eq!(
            call_lp(&ctx, &mut sess, "LPStoreMgr", "ExchangeConcordLP", &[PyRep::Integer(bad_corp), PyRep::Integer(100)]).unwrap_err().code,
            "InvalidTargetCorp"
        );
    }
    assert_eq!(
        call_lp(&ctx, &mut sess, "LPStoreMgr", "ExchangeConcordLP", &[PyRep::Integer(soe_corp), PyRep::Integer(1)]).unwrap_err().code,
        "InvalidLPAmount"
    );
    assert_eq!(
        call_lp(&ctx, &mut sess, "LPStoreMgr", "ExchangeConcordLP", &[PyRep::Integer(soe_corp), PyRep::Integer(100)]).unwrap_err().code,
        "NoExistingTargetCorpLP"
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().loyalty_points.insert(soe_corp, 50);
    });
    let ex_soe = call_lp(&ctx, &mut sess, "LPStoreMgr", "ExchangeConcordLP", &[PyRep::Integer(soe_corp), PyRep::Integer(100)])
        .expect("0.4 rate CONCORD LP exchange");
    assert_eq!(ex_soe.dict_get("convertedLP").and_then(|v| v.as_i64()), Some(40));
    assert_eq!(ex_soe.dict_get("newTargetCorpLP").and_then(|v| v.as_i64()), Some(90));

    assert_eq!(
        call_lp(&ctx, &mut sess, "rewardMgr", "GetDelayedRewardsByGroupIDs", &[]).unwrap_err().code,
        "InvalidArguments"
    );
    with_pve_special_reg(&ctx, |reg| {
        reg.incursion_lp_logs.entry(char_id).or_default().push(IncursionLPLogEntry {
            log_id: 555, character_id: char_id, constellation_id: 20_000_020, solar_system_id: 30_000_142,
            site_id: "site-1".into(), tier: "Vanguard".into(), isk_earned: 10_000_000,
            concord_lp_earned: 1_400, fleet_size: 10, fleet_scale_factor: 1.0, timestamp_filetime: 123_456,
        });
    });
    ctx.db.with_mut_snapshot(|snap| {
        snap.fleet_and_social_ops.delayed_rewards.insert(
            char_id,
            HashMap::from([(
                "555".to_string(),
                vec![serde_json::json!({"isk": 5000, "lp": 250})],
            )]),
        );
    });
    let delayed = call_lp(&ctx, &mut sess, "rewardMgr", "GetDelayedRewardsByGroupIDs", &[PyRep::Integer(555)]).unwrap();
    if let PyRep::Dict(entries) = delayed {
        assert_eq!(entries.len(), 1);
        assert!(matches!(entries[0].1, PyRep::List(ref r) if r.len() == 2));
    } else {
        panic!("expected Dict");
    }
}

#[test]
fn rw_manager_returns_empty_site_queries() {
    let ctx = make_ctx();
    let mut unauth = SessionState::new(9402);
    assert!(call_lp(&ctx, &mut unauth, "RWManager", "solarsystem_contains_rw_instances", &[]).is_err());
    assert!(call_lp(&ctx, &mut unauth, "RWManager", "get_closest_rw_stations", &[PyRep::Integer(30_000_142)]).is_err());

    let mut sess = make_session(90_000_001, 98_700_001, Some(60_003_760));
    assert_eq!(
        call_lp(&ctx, &mut sess, "RWManager", "solarsystem_contains_rw_instances", &[]).unwrap(),
        PyRep::Bool(false)
    );
    assert_eq!(
        call_lp(
            &ctx,
            &mut sess,
            "RWManager",
            "solarsystem_contains_rw_instances",
            &[PyRep::Integer(30_000_142)],
        )
        .unwrap(),
        PyRep::Bool(false)
    );
    assert_eq!(
        call_lp(
            &ctx,
            &mut sess,
            "RWManager",
            "get_closest_rw_stations",
            &[PyRep::Integer(30_000_142)],
        )
        .unwrap(),
        PyRep::Dict(Vec::new())
    );
}

#[test]
fn lp_store_isk_underflow_and_missing_records_fail_closed() {
    use super::super::{debit_take_offer_isk_and_journal, TakeOfferCosts, TakeOfferPlan};

    let ctx = make_ctx();
    let char_id = 90_000_001_i64;
    let player_corp = 98_710_001_i64;
    let missing_corp = 98_710_999_i64;
    let station_id = 60_003_760_i64;
    let npc_corp = 1_000_035_i64;
    let now_unix = ctx.now_unix();

    let offer = LPOffer {
        offer_id: 781_001,
        corp_id: npc_corp,
        type_id: 34,
        quantity: 10,
        lp_cost: 100,
        isk_cost: IskCents::from_isk(5_000),
        ak_cost: 0,
        req_items: Vec::new(),
        min_standing: None,
    };

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = player_corp;
            ch.station_id = Some(station_id);
            ch.balance = IskCents::from_isk(1_200);
            ch.loyalty_points.insert(npc_corp, 1_000);
        }
        let mut corp = CorporationRecord::default();
        corp.corporation_id = player_corp;
        corp.name = "Underflow Guard Corp".into();
        corp.ticker = "UFGC".into();
        corp.ceo_id = char_id;
        corp.members = [char_id].into_iter().collect();
        corp.set_division_balance(1, IskCents::from_isk(1_500));
        corp.ensure_wallet_divisions();
        snap.corporations.insert(player_corp, corp);
        save_corp_lp_balances(snap, player_corp, &[(npc_corp, 1_000)].into_iter().collect());
        register_lp_store_offer(snap, offer.clone());
    });

    let base_costs = TakeOfferCosts {
        total_lp_cost: 100,
        total_isk_cost: IskCents::from_isk(5_000),
        total_items_qty: 10,
        total_ak_cost: 0,
        is_blueprint: false,
    };

    ctx.db.with_mut_snapshot(|snap| {
        let journal_before = snap.wallet_journal.len();

        // 1. Personal debit underflow must return InsufficientFunds and preserve balance (never clamp to 0)
        let char_plan = TakeOfferPlan {
            char_id,
            player_corp_id: player_corp,
            active_ship_id: 0,
            session_ship_id: None,
            delivery_loc_id: station_id,
            delivery_flag: InventoryFlag::Hangar,
            offer: &offer,
            qty_i32: 1,
            costs: base_costs,
            is_corp_take: false,
            corp_access: None,
            now_unix,
        };
        let char_err = debit_take_offer_isk_and_journal(snap, &char_plan).unwrap_err();
        assert_eq!(char_err.code, "InsufficientFunds");
        assert_eq!(snap.characters[&char_id].balance, IskCents::from_isk(1_200));

        // 2. Corporation debit underflow must return InsufficientFunds and preserve corp division-1 balance
        let corp_plan = TakeOfferPlan {
            is_corp_take: true,
            ..char_plan
        };
        let corp_err = debit_take_offer_isk_and_journal(snap, &corp_plan).unwrap_err();
        assert_eq!(corp_err.code, "InsufficientFunds");
        assert_eq!(
            snap.corporations[&player_corp].division_balance(1),
            IskCents::from_isk(1_500)
        );

        // 3. Missing corporation record must fail with CorporationNotFound (even for 0-ISK offers)
        let missing_corp_plan = TakeOfferPlan {
            player_corp_id: missing_corp,
            is_corp_take: true,
            ..char_plan
        };
        assert_eq!(
            debit_take_offer_isk_and_journal(snap, &missing_corp_plan)
                .unwrap_err()
                .code,
            "CorporationNotFound"
        );
        let missing_corp_zero_isk = TakeOfferPlan {
            player_corp_id: missing_corp,
            is_corp_take: true,
            costs: TakeOfferCosts {
                total_isk_cost: IskCents::ZERO,
                ..base_costs
            },
            ..char_plan
        };
        assert_eq!(
            debit_take_offer_isk_and_journal(snap, &missing_corp_zero_isk)
                .unwrap_err()
                .code,
            "CorporationNotFound"
        );

        // 4. Missing character record must fail with CharacterNotFound
        let missing_char_plan = TakeOfferPlan {
            char_id: 90_999_999,
            is_corp_take: false,
            ..char_plan
        };
        assert_eq!(
            debit_take_offer_isk_and_journal(snap, &missing_char_plan)
                .unwrap_err()
                .code,
            "CharacterNotFound"
        );
        assert_eq!(snap.wallet_journal.len(), journal_before);
    });

    // 5. Full RPC InsufficientFunds rolls back LP, wallet, and LP logs atomically for char and corp
    let mut sess = make_session(char_id, player_corp, Some(station_id));
    sess.corp_role = corp_roles::ROLE_DIRECTOR;
    assert_eq!(
        call_lp(
            &ctx,
            &mut sess,
            "LPStoreMgr",
            "TakeOfferForCharacter",
            &[PyRep::Integer(npc_corp), PyRep::Integer(781_001), PyRep::Integer(1)],
        )
        .unwrap_err()
        .code,
        "InsufficientFunds"
    );
    assert_eq!(
        call_lp(
            &ctx,
            &mut sess,
            "LPStoreMgr",
            "TakeOfferForCorporation",
            &[PyRep::Integer(npc_corp), PyRep::Integer(781_001), PyRep::Integer(1)],
        )
        .unwrap_err()
        .code,
        "InsufficientFunds"
    );
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.characters[&char_id].balance, IskCents::from_isk(1_200));
        assert_eq!(snap.characters[&char_id].loyalty_points[&npc_corp], 1_000);
        assert_eq!(
            snap.corporations[&player_corp].division_balance(1),
            IskCents::from_isk(1_500)
        );
        assert_eq!(
            load_corp_lp_balances(snap, player_corp).get(&npc_corp).copied(),
            Some(1_000)
        );
    });
}

#[test]
fn lp_store_typed_negative_journal_meta_and_corp_lp_spend_log() {
    use eve_db::ledger::{ref_types, JournalContext, ACCOUNTING_KEY_CASH};

    let ctx = make_ctx();
    let char_id = 90_000_001_i64;
    let player_corp = 98_710_002_i64;
    let station_id = 60_003_760_i64;
    let npc_corp = 1_000_035_i64;
    let mut sess = make_session(char_id, player_corp, Some(station_id));
    sess.corp_role = corp_roles::ROLE_DIRECTOR;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = player_corp;
            ch.station_id = Some(station_id);
            ch.balance = IskCents::from_isk(100_000);
            ch.loyalty_points.insert(npc_corp, 5_000);
        }
        let mut corp = CorporationRecord::default();
        corp.corporation_id = player_corp;
        corp.name = "Typed Journal Corp".into();
        corp.ticker = "TJC".into();
        corp.ceo_id = char_id;
        corp.members = [char_id].into_iter().collect();
        corp.set_division_balance(1, IskCents::from_isk(200_000));
        corp.ensure_wallet_divisions();
        snap.corporations.insert(player_corp, corp);
        save_corp_lp_balances(snap, player_corp, &[(npc_corp, 6_000)].into_iter().collect());
        snap.char_lp_logs.remove(&char_id);
        snap.char_lp_logs.remove(&player_corp);

        register_lp_store_offer(
            snap,
            LPOffer {
                offer_id: 781_010,
                corp_id: npc_corp,
                type_id: 34,
                quantity: 20,
                lp_cost: 300,
                isk_cost: IskCents::from_isk(2_500),
                ak_cost: 0,
                req_items: Vec::new(),
                min_standing: None,
            },
        );
        register_lp_store_offer(
            snap,
            LPOffer {
                offer_id: 781_011,
                corp_id: npc_corp,
                type_id: 34,
                quantity: 5,
                lp_cost: 50,
                isk_cost: IskCents::ZERO,
                ak_cost: 0,
                req_items: Vec::new(),
                min_standing: None,
            },
        );
    });

    // 1. Personal purchase writes negative debit + JournalMeta + timestamp + char LP spend log
    call_lp(
        &ctx,
        &mut sess,
        "LPStoreMgr",
        "TakeOfferForCharacter",
        &[PyRep::Integer(npc_corp), PyRep::Integer(781_010), PyRep::Integer(2)],
    )
    .expect("TakeOfferForCharacter 781_010 2x");

    ctx.db.with_snapshot(|snap| {
        let entry = snap
            .wallet_journal
            .iter()
            .rev()
            .find(|j| j.character_id == char_id && j.entry_type == "LPStorePurchase")
            .expect("char LPStorePurchase journal row");
        assert_eq!(entry.amount, IskCents::from_isk(-5_000));
        assert_eq!(entry.balance_after, IskCents::from_isk(95_000));
        let meta = snap
            .wallet_journal_meta
            .get(&entry.entry_id)
            .expect("char LPStorePurchase JournalMeta");
        assert_eq!(meta.ref_type_id, ref_types::MARKET_TRANSACTION);
        assert_eq!(meta.first_party_id, char_id);
        assert_eq!(meta.second_party_id, npc_corp);
        assert_eq!(meta.context, JournalContext::Type);
        assert_eq!(meta.context_id, 34);
        assert_eq!(meta.account_key, ACCOUNTING_KEY_CASH);
        assert!(snap.wallet_journal_timestamps.contains_key(&entry.entry_id));
    });

    // 2. Zero-ISK offer must not write a spurious 0-ISK wallet journal entry
    let journal_count_before_zero_isk = ctx.db.with_snapshot(|snap| snap.wallet_journal.len());
    call_lp(
        &ctx,
        &mut sess,
        "LPStoreMgr",
        "TakeOfferForCharacter",
        &[PyRep::Integer(npc_corp), PyRep::Integer(781_011), PyRep::Integer(1)],
    )
    .expect("TakeOfferForCharacter zero-ISK 781_011");
    assert_eq!(
        ctx.db.with_snapshot(|snap| snap.wallet_journal.len()),
        journal_count_before_zero_isk
    );

    // 3. Corp purchase writes negative debit + JournalMeta + corp_wallet_journals + corp LP spend log (not on char)
    let char_lp_logs_before_corp = ctx
        .db
        .with_snapshot(|snap| snap.char_lp_logs.get(&char_id).map_or(0, Vec::len));
    call_lp(
        &ctx,
        &mut sess,
        "LPStoreMgr",
        "TakeOfferForCorporation",
        &[PyRep::Integer(npc_corp), PyRep::Integer(781_010), PyRep::Integer(3)],
    )
    .expect("TakeOfferForCorporation 781_010 3x");

    ctx.db.with_snapshot(|snap| {
        let entry = snap
            .wallet_journal
            .iter()
            .rev()
            .find(|j| j.character_id == player_corp && j.entry_type == "LPStorePurchase")
            .expect("corp LPStorePurchase journal row");
        assert_eq!(entry.amount, IskCents::from_isk(-7_500));
        assert_eq!(entry.balance_after, IskCents::from_isk(192_500));
        let meta = snap
            .wallet_journal_meta
            .get(&entry.entry_id)
            .expect("corp LPStorePurchase JournalMeta");
        assert_eq!(meta.ref_type_id, ref_types::MARKET_TRANSACTION);
        assert_eq!(meta.first_party_id, player_corp);
        assert_eq!(meta.second_party_id, npc_corp);
        assert_eq!(meta.context, JournalContext::Type);
        assert_eq!(meta.context_id, 34);
        assert_eq!(meta.account_key, ACCOUNTING_KEY_CASH);

        let corp_j = snap
            .corp_wallet_journals
            .get(&(player_corp, 1))
            .expect("corp division-1 wallet journal");
        assert!(corp_j.iter().any(|r| {
            r.id == entry.entry_id
                && r.ref_type == "LPStorePurchase"
                && (r.amount - (-7_500.0)).abs() < 0.001
                && r.first_party_id == Some(player_corp)
                && r.second_party_id == Some(npc_corp)
        }));

        let corp_lp_logs = snap
            .char_lp_logs
            .get(&player_corp)
            .expect("corporation LP spend log recorded");
        assert!(corp_lp_logs
            .iter()
            .any(|l| l.corp_id == npc_corp && l.amount == -900));
        assert_eq!(
            snap.char_lp_logs.get(&char_id).map_or(0, Vec::len),
            char_lp_logs_before_corp,
            "corporation LP store purchase must not write LP spend log against acting character"
        );
    });
}

#[test]
fn lp_store_corp_take_notifies_other_online_corp_members() {
    let ctx = make_ctx();
    let actor_id = 90_000_001_i64;
    let watcher_id = 90_000_002_i64;
    let player_corp = 98_710_003_i64;
    let station_id = 60_003_760_i64;
    let npc_corp = 1_000_035_i64;

    let _ = ctx
        .db
        .acquire_online_lock(2, 502, Some(watcher_id), true, 1_775_400_000);
    let mut sess = make_session(actor_id, player_corp, Some(station_id));
    sess.corp_role = corp_roles::ROLE_DIRECTOR;

    ctx.db.with_mut_snapshot(|snap| {
        for cid in [actor_id, watcher_id] {
            if let Some(ch) = snap.characters.get_mut(&cid) {
                ch.corporation_id = player_corp;
                ch.station_id = Some(station_id);
                ch.structure_id = None;
            }
        }
        let mut corp = CorporationRecord::default();
        corp.corporation_id = player_corp;
        corp.name = "Corp Hangar Watchers".into();
        corp.ticker = "CHW".into();
        corp.ceo_id = actor_id;
        corp.members = [actor_id, watcher_id].into_iter().collect();
        corp.member_roles = [(actor_id, corp_roles::ROLE_DIRECTOR)].into_iter().collect();
        corp.set_division_balance(1, IskCents::from_isk(500_000));
        corp.ensure_wallet_divisions();
        snap.corporations.insert(player_corp, corp);
        save_corp_lp_balances(snap, player_corp, &[(npc_corp, 10_000)].into_iter().collect());

        register_lp_store_offer(
            snap,
            LPOffer {
                offer_id: 781_020,
                corp_id: npc_corp,
                type_id: 34,
                quantity: 40,
                lp_cost: 250,
                isk_cost: IskCents::from_isk(1_000),
                ak_cost: 0,
                req_items: vec![(35, 10)],
                min_standing: None,
            },
        );
        snap.items
            .retain(|_, it| !(it.owner_id == player_corp && it.type_id == 35));
        snap.items.insert(
            911_201,
            InventoryItemRecord {
                item_id: 911_201,
                type_id: 35,
                owner_id: player_corp,
                location_id: station_id,
                flag: InventoryFlag::CorpSAG1,
                quantity: 25,
                ..Default::default()
            },
        );
    });
    let _ = ctx.drain_notifications_for_char(actor_id);
    let _ = ctx.drain_notifications_for_char(watcher_id);

    let rep = call_lp(
        &ctx,
        &mut sess,
        "LPStoreMgr",
        "TakeOfferForCorporation",
        &[PyRep::Integer(npc_corp), PyRep::Integer(781_020), PyRep::Integer(1)],
    )
    .expect("TakeOfferForCorporation multi-member notify");
    let delivered_id = rep
        .dict_get("deliveredItemID")
        .and_then(|v| v.as_i64())
        .expect("deliveredItemID");

    let watcher_notifs = ctx.drain_notifications_for_char(watcher_id);
    assert!(
        watcher_notifs.iter().any(|n| {
            n.event == "OnItemChange"
                && n.id_type == "corpid"
                && n.args.first().and_then(|a| a.dbrow_get("itemID")).and_then(|v| v.as_i64())
                    == Some(911_201)
                && n.args.first().and_then(|a| a.dbrow_get("quantity")).and_then(|v| v.as_i64())
                    == Some(15)
        }),
        "online corp member must receive OnItemChange for consumed corp trade-in stack"
    );
    assert!(
        watcher_notifs.iter().any(|n| {
            n.event == "OnItemChange"
                && n.id_type == "corpid"
                && n.args.first().and_then(|a| a.dbrow_get("itemID")).and_then(|v| v.as_i64())
                    == Some(delivered_id)
                && n.args.first().and_then(|a| a.dbrow_get("flagID")).and_then(|v| v.as_i64())
                    == Some(InventoryFlag::CorpDeliveries as i64)
        }),
        "online corp member must receive OnItemChange for granted CorpDeliveries reward"
    );
    assert!(watcher_notifs.iter().any(|n| n.event == "OnCorpLPChange"));
}

#[test]
fn lp_store_sde_militia_fallback_and_transfer_strict_args_and_corp_log() {
    use super::super::fw_militia_faction_for_corp;

    let ctx = make_ctx();
    let char_id = 90_000_001_i64;
    let sender_corp = 98_710_004_i64;
    let target_corp = 98_710_005_i64;
    let npc_corp = 1_000_035_i64;
    let state_prot = 1_000_180_i64;
    let state_prot_station = 60_015_067_i64;

    // 1. SDE-driven militia corp -> faction resolution (no hardcoded fallback table)
    for (cid, expected_fid) in [
        (1_000_179, 500_003),
        (1_000_180, 500_001),
        (1_000_181, 500_004),
        (1_000_182, 500_002),
        (1_000_127, 500_010),
        (1_000_437, 500_010),
        (1_000_138, 500_011),
        (1_000_436, 500_011),
    ] {
        assert_eq!(
            fw_militia_faction_for_corp(&ctx.sde, cid),
            Some(expected_fid),
            "expected SDE militia faction {expected_fid} for corp {cid}"
        );
    }
    assert_eq!(fw_militia_faction_for_corp(&ctx.sde, npc_corp), None);
    assert_eq!(fw_militia_faction_for_corp(&ctx.sde, CONCORD_CORP_ID), None);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = sender_corp;
            ch.station_id = Some(state_prot_station);
            ch.structure_id = None;
            ch.war_faction_id = Some(500_001);
            ch.balance = IskCents::from_isk(100_000);
            ch.loyalty_points.clear();
            ch.loyalty_points.insert(500_001, 2_000);
            ch.loyalty_points.insert(npc_corp, 4_000);
        }
        for (cid, name, ticker) in [
            (sender_corp, "Sender LP Corp", "SLPC"),
            (target_corp, "Target LP Corp", "TLPC"),
        ] {
            let mut corp = CorporationRecord::default();
            corp.corporation_id = cid;
            corp.name = name.into();
            corp.ticker = ticker.into();
            corp.ceo_id = char_id;
            corp.members = [char_id].into_iter().collect();
            corp.ensure_wallet_divisions();
            snap.corporations.insert(cid, corp);
        }
        save_corp_lp_balances(snap, sender_corp, &[(npc_corp, 3_000)].into_iter().collect());
        snap.char_lp_logs.remove(&char_id);
        snap.char_lp_logs.remove(&sender_corp);
        // Remove demo corp 98_000_001 to verify special-case target bypass is gone
        snap.corporations.remove(&98_000_001);

        register_lp_store_offer(
            snap,
            LPOffer {
                offer_id: 781_030,
                corp_id: state_prot,
                type_id: 34,
                quantity: 10,
                lp_cost: 600,
                isk_cost: IskCents::ZERO,
                ak_cost: 0,
                req_items: Vec::new(),
                min_standing: None,
            },
        );
    });

    let mut sess = make_session(char_id, sender_corp, Some(state_prot_station));
    sess.corp_role = corp_roles::ROLE_DIRECTOR;

    // 2. Character holding faction-keyed FW LP (500_001) redeems State Protectorate (1_000_180) offer
    let fw_take = call_lp(
        &ctx,
        &mut sess,
        "LPStoreMgr",
        "TakeOfferForCharacter",
        &[PyRep::Integer(state_prot), PyRep::Integer(781_030), PyRep::Integer(1)],
    )
    .expect("FW militia SDE faction LP fallback");
    assert_eq!(fw_take.dict_get("remainingLP").and_then(|v| v.as_i64()), Some(1_400));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.characters[&char_id].loyalty_points.get(&500_001), Some(&1_400));
        assert!(!snap.characters[&char_id].loyalty_points.contains_key(&0));
    });

    // 3. TransferLP requires explicit positive npcCorpID (missing/None must NOT default to 1_000_035)
    for bad_args in [
        vec![PyRep::Integer(target_corp), PyRep::None, PyRep::Integer(500)],
        vec![PyRep::Integer(target_corp)],
    ] {
        assert_eq!(
            call_lp(
                &ctx,
                &mut sess,
                "LPSvc",
                "TransferLPFromMyWalletToOtherCorp",
                &bad_args,
            )
            .unwrap_err()
            .code,
            "InvalidCorpID"
        );
    }
    assert_eq!(
        ctx.db.with_snapshot(|snap| snap.characters[&char_id].loyalty_points[&npc_corp]),
        4_000,
        "missing npcCorpID must not silently move Caldari Navy LP"
    );

    // 4. Special-case target 98_000_001 fails with CorporationNotFound when absent from DB
    assert_eq!(
        call_lp(
            &ctx,
            &mut sess,
            "LPSvc",
            "TransferLPFromMyWalletToOtherCorp",
            &[
                PyRep::Integer(98_000_001),
                PyRep::Integer(npc_corp),
                PyRep::Integer(100),
            ],
        )
        .unwrap_err()
        .code,
        "CorporationNotFound"
    );

    // 5. Corp-to-corp LP transfer logs against sender_corp, NOT acting character
    let char_logs_before = ctx
        .db
        .with_snapshot(|snap| snap.char_lp_logs.get(&char_id).map_or(0, Vec::len));
    let xfer_ok = call_lp(
        &ctx,
        &mut sess,
        "LPSvc",
        "TransferLPFromMyCorpWalletToOtherCorp",
        &[
            PyRep::Integer(target_corp),
            PyRep::Integer(npc_corp),
            PyRep::Integer(750),
        ],
    )
    .expect("corp-to-corp LP transfer");
    assert_eq!(
        xfer_ok.dict_get("senderRemainingLP").and_then(|v| v.as_i64()),
        Some(2_250)
    );
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            snap.char_lp_logs.get(&char_id).map_or(0, Vec::len),
            char_logs_before,
            "corp-to-corp LP transfer must not write debit log against acting character"
        );
        let corp_logs = snap
            .char_lp_logs
            .get(&sender_corp)
            .expect("corp LP transfer log recorded against sender corp");
        assert!(corp_logs
            .iter()
            .any(|l| l.corp_id == npc_corp && l.amount == -750));
    });
}

#[test]
fn lp_store_db_dock_authoritative_nonempty_container_excluded_and_zero_lp_no_key_zero() {
    let ctx = make_ctx();
    let char_id = 90_000_001_i64;
    let player_corp = 98_710_006_i64;
    let jita_station = 60_003_760_i64;
    let dodixie_station = 60_011_866_i64;
    let caldari_navy = 1_000_035_i64;
    let fed_navy = 1_000_120_i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = player_corp;
            ch.station_id = None;
            ch.structure_id = None;
            ch.balance = IskCents::from_isk(50_000);
            ch.loyalty_points.clear();
        }
        register_lp_store_offer(
            snap,
            LPOffer {
                offer_id: 781_040,
                corp_id: caldari_navy,
                type_id: 34,
                quantity: 10,
                lp_cost: 0,
                isk_cost: IskCents::ZERO,
                ak_cost: 0,
                req_items: vec![(17_366, 1)],
                min_standing: None,
            },
        );
        register_lp_store_offer(
            snap,
            LPOffer {
                offer_id: 781_041,
                corp_id: fed_navy,
                type_id: 34,
                quantity: 5,
                lp_cost: 0,
                isk_cost: IskCents::ZERO,
                ak_cost: 0,
                req_items: Vec::new(),
                min_standing: None,
            },
        );
    });

    // 1. Stale session claiming docked at Jita while DB character is undocked must fail MustBeDocked
    let mut stale_sess = make_session(char_id, player_corp, Some(jita_station));
    let undocked_err = call_lp(
        &ctx,
        &mut stale_sess,
        "LPStoreMgr",
        "TakeOfferForCharacter",
        &[PyRep::Integer(caldari_navy), PyRep::Integer(781_040), PyRep::Integer(1)],
    )
    .unwrap_err();
    assert_eq!(undocked_err.code, "UserError");
    assert_eq!(undocked_err.message, "MustBeDocked");

    // 2. Stale session pointing to Jita while DB character is docked at Dodixie uses Dodixie (DB)
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(dodixie_station);
        }
    });
    assert_eq!(
        call_lp(
            &ctx,
            &mut stale_sess,
            "LPStoreMgr",
            "TakeOfferForCharacter",
            &[PyRep::Integer(caldari_navy), PyRep::Integer(781_040), PyRep::Integer(1)],
        )
        .unwrap_err()
        .code,
        "InvalidStationCorpForLPStore"
    );
    let dodixie_ok = call_lp(
        &ctx,
        &mut stale_sess,
        "LPStoreMgr",
        "TakeOfferForCharacter",
        &[PyRep::Integer(fed_navy), PyRep::Integer(781_041), PyRep::Integer(1)],
    )
    .expect("DB-authoritative Dodixie redemption");
    let dodixie_item_id = dodixie_ok
        .dict_get("deliveredItemID")
        .and_then(|v| v.as_i64())
        .expect("deliveredItemID");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&dodixie_item_id].location_id, dodixie_station);
        assert!(
            !snap.characters[&char_id].loyalty_points.contains_key(&0),
            "zero-LP offer for non-militia corp must never insert junk loyalty_points[0] = 0"
        );
    });

    // 3. Non-empty container trade-in is rejected via indexed child check; empty container succeeds
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(jita_station);
        }
        snap.items
            .retain(|_, it| !(it.owner_id == char_id && it.type_id == 17_366));
        // Non-empty station container (911_401) holding child item (911_402)
        snap.items.insert(
            911_401,
            InventoryItemRecord {
                item_id: 911_401,
                type_id: 17_366,
                owner_id: char_id,
                location_id: jita_station,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            911_402,
            InventoryItemRecord {
                item_id: 911_402,
                type_id: 34,
                owner_id: char_id,
                location_id: 911_401,
                flag: InventoryFlag::Hangar,
                quantity: 5,
                ..Default::default()
            },
        );
    });
    assert_eq!(
        call_lp(
            &ctx,
            &mut stale_sess,
            "LPStoreMgr",
            "TakeOfferForCharacter",
            &[PyRep::Integer(caldari_navy), PyRep::Integer(781_040), PyRep::Integer(1)],
        )
        .unwrap_err()
        .code,
        "MissingRequiredItems"
    );

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            911_403,
            InventoryItemRecord {
                item_id: 911_403,
                type_id: 17_366,
                owner_id: char_id,
                location_id: jita_station,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                ..Default::default()
            },
        );
    });
    call_lp(
        &ctx,
        &mut stale_sess,
        "LPStoreMgr",
        "TakeOfferForCharacter",
        &[PyRep::Integer(caldari_navy), PyRep::Integer(781_040), PyRep::Integer(1)],
    )
    .expect("empty trade-in container fulfills zero-LP offer");
    ctx.db.with_snapshot(|snap| {
        assert!(snap.items.contains_key(&911_401), "non-empty container untouched");
        assert!(snap.items.contains_key(&911_402), "child item untouched");
        assert!(!snap.items.contains_key(&911_403), "empty stack consumed");
        assert!(!snap.characters[&char_id].loyalty_points.contains_key(&0));
    });
}

#[test]
fn corp_lp_balances_reject_foreign_target_corp_even_when_session_matches_target() {
    let ctx = make_ctx();
    let char_id = 90_000_001_i64;
    let char_corp = 98_888_101_i64;
    let foreign_corp = 98_888_102_i64;
    let station_id = 60_003_760_i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = char_corp;
            ch.station_id = Some(station_id);
        }
        for (cid, ceo) in [(char_corp, char_id), (foreign_corp, char_id)] {
            let mut corp = CorporationRecord::default();
            corp.corporation_id = cid;
            corp.ceo_id = ceo;
            corp.members.insert(char_id);
            corp.member_roles.insert(char_id, corp_roles::ROLE_DIRECTOR);
            snap.corporations.insert(cid, corp);
        }
    });

    // Session spoofs foreign_corp, but DB character.corporation_id is char_corp.
    let mut spoofed_sess = make_session(char_id, foreign_corp, Some(station_id));
    spoofed_sess.corp_role = corp_roles::ROLE_DIRECTOR | corp_roles::ROLE_JUNIOR_ACCOUNTANT;
    let denied = call_lp(
        &ctx,
        &mut spoofed_sess,
        "LPSvc",
        "GetAllMyCorporationWalletLPBalances",
        &[PyRep::Integer(foreign_corp)],
    )
    .unwrap_err();
    assert_eq!(denied.code, "CrpAccessDenied");
    assert_eq!(denied.message, "CrpAccessDenied");

    // Empty-arg query reads DB char_corp (ignoring spoofed session.corporation_id).
    let own = call_lp(
        &ctx,
        &mut spoofed_sess,
        "LPSvc",
        "GetAllMyCorporationWalletLPBalances",
        &[],
    )
    .expect("empty arg resolves DB character corp cleanly");
    assert!(matches!(own, PyRep::List(_)));
}
