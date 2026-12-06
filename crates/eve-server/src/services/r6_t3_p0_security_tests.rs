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
