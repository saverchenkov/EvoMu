//! Round-6 Track 3 P0 Security & Exploit Regression Tests (`#384`–`#389`).

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use eve_db::*;
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn new_ctx(now_unix: u64) -> ServerContext {
    let db = Arc::new(WorldRepository::with_demo_seed());
    let ctx = ServerContext::with_sde_and_repository(shared_sde(), db);
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(now_unix)));
    ctx
}

fn mk_char(snap: &WorldStateSnapshot, id: i64, uid: u64, corp: i64, st: i64, ship: i64) -> CharacterRecord {
    let mut ch = snap.characters.values().next().unwrap().clone();
    ch.character_id = id;
    ch.user_id = uid;
    ch.name = format!("Pilot_{id}");
    ch.corporation_id = corp;
    ch.station_id = Some(st);
    ch.home_station_id = st;
    ch.active_ship_id = ship;
    ch.clone_grade = 2;
    ch.balance = IskCents(1_000_000_000_00);
    ch
}

fn sess(uid: i64, cid: i64, corp: i64, roles: u64, st: i64, ship: i64) -> SessionState {
    let mut s = SessionState::default();
    s.user_id = Some(uid as u64);
    s.character_id = Some(cid);
    s.corporation_id = Some(corp);
    s.corp_role = roles;
    s.station_id = Some(st);
    s.solar_system_id = Some(30000142);
    s.ship_id = Some(ship);
    s
}

#[tokio::test]
async fn r6_t3_01_biomass_destroys_ephemeral_implants_boosters_clones_and_protects_contracts() {
    let now = 1_700_000_000;
    let ctx = new_ctx(now);
    let (st, corp, ceo, ch) = (60003760, 98_500_001, 90_500_001, 90_500_002);
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.insert(corp, { let mut __corp = CorporationRecord::default();
            __corp.corporation_id = corp;
            __corp.name = "BioCorp".into();
            __corp.ticker = "BIO".into();
            __corp.ceo_id = ceo;
            __corp.hq_station_id = Some(st);
            __corp.members = [ceo, ch].into();
            __corp.member_roles = [(ceo, u64::MAX), (ch, 0)].into();
            __corp });
        let c_rec = mk_char(snap, ch, 7001, corp, st, 77_000_002);
        snap.characters.insert(ch, c_rec);
        for (id, tid, oid, loc, flag) in [
            (77_000_001, 27, corp, st, InventoryFlag::CorpSAG1),
            (77_000_002, 670, ch, st, InventoryFlag::Hangar),
            (77_000_003, 9899, ch, ch, InventoryFlag::Implant),
            (77_000_004, 28674, ch, ch, InventoryFlag::Booster),
            (77_000_005, 3468, ch, st, InventoryFlag::Hangar),
            (77_000_006, 27, ch, st, InventoryFlag::Locked),
        ] {
            snap.items.insert(id, InventoryItemRecord {
                item_id: id, type_id: tid, owner_id: oid, location_id: loc, flag, quantity: 1, singleton: true, ..Default::default()
            });
        }
        snap.active_implants.insert(ch, vec![9899]);
        snap.jump_clones.insert(ch, vec![JumpCloneRecord { jump_clone_id: 1, location_id: st, character_id: ch, implants: vec![20499] }]);
        snap.contracts.insert(88_000_001, ContractRecord {
            contract_id: 88_000_001, issuer_id: ceo, acceptor_id: Some(ch), contract_type: "ItemExchange".into(),
            status: "InProgress".into(), title: "Locked".into(), start_station_id: st, end_station_id: st,
            item_ids: vec![77_000_006], expiration_unix: now + 86_400, ..Default::default()
        });
    });

    let mut s = sess(7001, ch, corp, 0, st, 77_000_002);
    let kw = HashMap::new();
    ctx.dispatch_rpc(&mut s, "charUnboundMgr", None, "PrepareCharacterForDelete", &[PyRep::Integer(ch)], &kw, None).await.unwrap();
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(now + 36_001)));
    ctx.dispatch_rpc(&mut s, "charUnboundMgr", None, "DeleteCharacter", &[PyRep::Integer(ch)], &kw, None).await.unwrap();
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&77_000_003));
        assert!(!snap.items.contains_key(&77_000_004));
        assert!(!snap.items.contains_key(&77_000_005));
        assert!(!snap.active_implants.contains_key(&ch));
        assert!(!snap.jump_clones.contains_key(&ch));
        assert_ne!(snap.items[&77_000_006].flag, InventoryFlag::CorpSAG1);
        assert_eq!(snap.items[&77_000_002].flag, InventoryFlag::CorpSAG1);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r6_t3_02_non_division_corp_assets_and_corp_containers_protected_on_add_and_multiadd() {
    let ctx = new_ctx(1_700_000_000);
    let (st, corp, ceo, thief) = (60003760, 98_500_010, 90_500_010, 90_500_011);
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.insert(corp, { let mut __corp = CorporationRecord::default();
            __corp.corporation_id = corp;
            __corp.name = "VaultCorp".into();
            __corp.ticker = "VALT".into();
            __corp.ceo_id = ceo;
            __corp.hq_station_id = Some(st);
            __corp.members = [ceo, thief].into();
            __corp.member_roles = [(ceo, u64::MAX), (thief, 1u64 << 13)].into();
            __corp });
        let t_rec = mk_char(snap, thief, 7010, corp, st, 0);
        snap.characters.insert(thief, t_rec);
        for (id, tid, loc, flag, single) in [
            (77_100_001, 3293, st, InventoryFlag::CorpSAG2, true),
            (77_100_002, 2048, 77_100_001, InventoryFlag::Cargo, true),
            (77_100_003, 34, st, InventoryFlag::CorpDeliveries, false),
            (77_100_004, 34, st, InventoryFlag::CorpSAG1, false),
        ] {
            snap.items.insert(id, InventoryItemRecord {
                item_id: id, type_id: tid, owner_id: corp, location_id: loc, flag, quantity: 100, singleton: single, ..Default::default()
            });
        }
    });

    let mut s = sess(7010, thief, corp, 1u64 << 13, st, 0);
    s.session_id = 1;
    let bound_id = ctx.bind_object(&s, "invbroker", st).expect("bind invbroker");
    let kw = HashMap::new();
    let hflag = PyRep::Integer(InventoryFlag::Hangar as i64);

    assert_eq!(ctx.dispatch_rpc(&mut s, "invbroker", Some(bound_id), "MultiAdd", &[PyRep::List(vec![PyRep::Integer(77_100_002)]), PyRep::Integer(77_100_001)], &kw, None).await.unwrap_err().code, "CorpRoleDenied");
    assert_eq!(ctx.dispatch_rpc(&mut s, "invbroker", Some(bound_id), "Add", &[PyRep::Integer(77_100_003), PyRep::Integer(st), hflag.clone()], &kw, None).await.unwrap_err().code, "CorpRoleDenied");
    ctx.dispatch_rpc(&mut s, "invbroker", Some(bound_id), "Add", &[PyRep::Integer(77_100_004), PyRep::Integer(st), hflag], &kw, None).await.unwrap();
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&77_100_002].owner_id, corp);
        assert_eq!(snap.items[&77_100_003].owner_id, corp);
        assert_eq!(snap.items[&77_100_004].owner_id, thief);
    });
}

#[tokio::test]
async fn r6_t3_03_personnel_manager_escalation_title_delay_and_role_drop_stasis_enforced() {
    let ctx = new_ctx(1_700_000_000);
    let (st, corp, ceo, pm, target) = (60003760, 98_500_020, 90_500_020, 90_500_021, 90_500_022);
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.insert(corp, { let mut __corp = CorporationRecord::default();
            __corp.corporation_id = corp;
            __corp.name = "GovCorp".into();
            __corp.ticker = "GOVC".into();
            __corp.ceo_id = ceo;
            __corp.hq_station_id = Some(st);
            __corp.members = [ceo, pm, target].into();
            __corp.member_roles = [(ceo, u64::MAX), (pm, corp_roles::ROLE_PERSONNEL_MANAGER), (target, 0)].into();
            __corp });
        snap.corp_governance.entry(corp).or_default().titles.insert(1, ("Treasury".into(), 1u64 << 13));
        for (cid, r) in [(ceo, u64::MAX), (pm, corp_roles::ROLE_PERSONNEL_MANAGER), (target, 0)] {
            let c_rec = mk_char(snap, cid, cid as u64, corp, st, 0);
            snap.characters.insert(cid, c_rec);
            snap.corp_role_assignments.insert((corp, cid), CorpMemberRoleAssignment { character_id: cid, roles: r, ..Default::default() });
        }
    });

    let mut pm_s = sess(pm, pm, corp, corp_roles::ROLE_PERSONNEL_MANAGER, st, 0);
    let kw = HashMap::new();
    for (prop, val) in [("grantableRoles", (1i64 << 13) | (1i64 << 32)), ("titleMask", 1)] {
        assert_eq!(ctx.dispatch_rpc(&mut pm_s, "corpRegistry", None, "ExecuteActions", &[
            PyRep::List(vec![PyRep::Integer(pm)]),
            PyRep::List(vec![PyRep::Tuple(vec![PyRep::String("set".into()), PyRep::String(prop.into()), PyRep::Integer(val)])]),
        ], &kw, None).await.unwrap_err().code, "CrpAccessDenied");
    }

    let mut ceo_s = sess(ceo, ceo, corp, u64::MAX, st, 0);
    ctx.dispatch_rpc(&mut ceo_s, "corpRegistry", None, "ExecuteActions", &[PyRep::List(vec![PyRep::Tuple(vec![
        PyRep::String("SetTitle".into()), PyRep::Integer(target), PyRep::Integer(1),
    ])])], &kw, None).await.unwrap();
    ctx.db.with_snapshot(|snap| {
        assert!(snap.corp_governance[&corp].pending_title_role_grants.contains_key(&target));
        assert!(!snap.corp_governance[&corp].role_drop_timestamps.contains_key(&target));
    });

    ctx.dispatch_rpc(&mut ceo_s, "corpRegistry", None, "ExecuteActions", &[PyRep::List(vec![PyRep::Tuple(vec![
        PyRep::String("SetTitle".into()), PyRep::Integer(target), PyRep::Integer(0),
    ])])], &kw, None).await.unwrap();
    ctx.db.with_snapshot(|snap| {
        assert!(snap.corp_governance[&corp].role_drop_timestamps.contains_key(&target));
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r6_t3_05_war_surrender_cannot_be_reaccepted_to_drain_corp_wallet() {
    let now = 1_700_000_000;
    let ctx = new_ctx(now);
    let (loser, winner, l_ceo, w_ceo, war_id) = (98_500_040, 98_500_041, 90_500_040, 90_500_041, 55_001i64);
    ctx.db.with_mut_snapshot(|snap| {
        for (cid, ceo, bal) in [(loser, l_ceo, 5_000_000_000i64), (winner, w_ceo, 100_000_000i64)] {
            let mut corp_rec = { let mut __corp = CorporationRecord::default();
                __corp.corporation_id = cid;
                __corp.name = "WarCorp".into();
                __corp.ticker = "WAR".into();
                __corp.ceo_id = ceo;
                __corp.members = [ceo].into();
                __corp.member_roles = [(ceo, u64::MAX)].into();
                __corp.set_division_balance(1, IskCents(bal * 100));
                __corp };
            corp_rec.ensure_wallet_divisions();
            corp_rec.wallet_divisions[0].balance = IskCents(bal * 100);
            snap.corporations.insert(cid, corp_rec);
            let c_rec = mk_char(snap, ceo, ceo as u64, cid, 60003760, 0);
            snap.characters.insert(ceo, c_rec);
        }
        snap.structures.insert(
            1_000_000_999_001,
            UpwellStructureRecord {
                structure_id: 1_000_000_999_001,
                owner_corp_id: loser,
                state: "Online".into(),
                ..Default::default()
            },
        );
        snap.wars.insert(war_id, WarRecord {
            war_id, aggressor_corp_id: winner, defender_corp_id: loser, mutual: false, started_unix: now - 3600, active: true,
        });
        for nid in [1i64, 2i64] {
            snap.war_state.negotiations.push(PersistedWarNegotiation {
                id: nid, war_id, kind: PersistedNegKind::Surrender, from_corp: loser,
                isk: IskCents(1_000_000_000 * 100), message: "Surrender".into(), status: eve_db::PersistedNegStatus::Offered, effective_unix: None, expires_unix: None,
            });
        }
        snap.war_state.next_negotiation_id = 2;
    });

    let mut w_s = sess(w_ceo, w_ceo, winner, u64::MAX, 60003760, 0);
    let kw = HashMap::new();
    ctx.dispatch_rpc(&mut w_s, "warRegistry", None, "AcceptSurrender", &[PyRep::Integer(1)], &kw, None).await.unwrap();
    let err2 = ctx.dispatch_rpc(&mut w_s, "warRegistry", None, "AcceptSurrender", &[PyRep::Integer(2)], &kw, None).await.unwrap_err();
    assert_eq!(err2.code, "NegotiationNotFound");
    let err_replay = ctx.dispatch_rpc(&mut w_s, "warRegistry", None, "AcceptSurrender", &[PyRep::Integer(1)], &kw, None).await.unwrap_err();
    assert_eq!(err_replay.code, "NegotiationNotFound");

    let mut l_s = sess(l_ceo, l_ceo, loser, u64::MAX, 60003760, 0);
    assert_eq!(ctx.dispatch_rpc(&mut l_s, "warRegistry", None, "CreateSurrenderNegotiation", &[
        PyRep::Integer(war_id), PyRep::Real(1_000_000_000.0), PyRep::String("Retry".into()),
    ], &kw, None).await.unwrap_err().code, "WarAlreadyEnding");

    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.corporations[&loser].wallet_divisions[0].balance, IskCents(4_000_000_000 * 100));
        assert_eq!(snap.corporations[&winner].wallet_divisions[0].balance, IskCents(1_100_000_000 * 100));
    });
}
