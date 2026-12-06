//! Integration tests covering bountyProxy leaderboard RPC parity rows.

use crate::common;
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use std::collections::HashMap;

const P1: i64 = 90_000_001;
const P2: i64 = 90_000_002;
const CORP_ID: i64 = 98_000_001;
const ALLIANCE_ID: i64 = 99_000_001;

async fn setup_pilot(
    ctx: &ServerContext,
    session_id: u64,
    username: &str,
    password: &str,
    char_id: i64,
) -> SessionState {
    let kw = HashMap::new();
    let mut sess = SessionState::new(session_id);
    common::login_pilot(ctx, &mut sess, username, password).await;
    common::borrow_wire_harness(ctx, &mut sess)
        .call_ok(
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            &[PyRep::Integer(char_id)],
            &kw,
        )
        .await;
    sess
}

fn kv_map(rep: &PyRep) -> HashMap<String, PyRep> {
    match rep {
        PyRep::KeyVal(entries) => entries.clone(),
        PyRep::Tuple(t) => t.get(1).map(kv_map).unwrap_or_default(),
        PyRep::List(l) => l.first().map(kv_map).unwrap_or_default(),
        PyRep::Dict(entries) => entries
            .iter()
            .filter_map(|(k, v)| match k {
                PyRep::String(s) | PyRep::Token(s) => Some((s.clone(), v.clone())),
                _ => None,
            })
            .collect(),
        _ => HashMap::new(),
    }
}

#[tokio::test]
async fn test_bounty_proxy_leaderboards() {
    // parity: rpc:bountyProxy.GetTopPilotBounties
    // parity: rpc:bountyProxy.GetTopCorpBounties
    // parity: rpc:bountyProxy.GetTopAllianceBounties
    // parity: rpc:bountyProxy.GetTopPilotBountyHunters
    // parity: rpc:bountyProxy.GetTopCorporationBountyHunters
    // parity: rpc:bountyProxy.GetTopAllianceBountyHunters
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);

    let empty_kw = HashMap::new();
    let mut s1 = setup_pilot(&ctx, 601, "demo", "demo-secret", P1).await;

    // Seed characters, corp, alliance
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&P1) {
            ch.corporation_id = CORP_ID;
            ch.alliance_id = Some(ALLIANCE_ID);
        }
        if let Some(ch) = snap.characters.get_mut(&P2) {
            ch.corporation_id = CORP_ID;
            ch.alliance_id = Some(ALLIANCE_ID);
        }
        snap.corporations
            .entry(CORP_ID)
            .and_modify(|c| c.alliance_id = Some(ALLIANCE_ID))
            .or_insert_with(|| { let mut __corp = eve_db::CorporationRecord::default();
                __corp.corporation_id = CORP_ID;
                __corp.name = "Leaderboard Corp".into();
                __corp.ticker = "LBC".into();
                __corp.ceo_id = P1;
                __corp.alliance_id = Some(ALLIANCE_ID);
                __corp });
        snap.alliances
            .entry(ALLIANCE_ID)
            .or_insert_with(|| eve_db::AllianceRecord {
                alliance_id: ALLIANCE_ID,
                name: "Leaderboard Alliance".into(),
                short_name: "LBA".into(),
                executor_corp_id: CORP_ID,
                member_corp_ids: [CORP_ID].into_iter().collect(),
            });
    });

    // Populate bounty pools and hunter claimed pools directly in DB
    ctx.db.with_mut_snapshot(|snap| {
        let cw = snap.combat_crimewatch_state.as_inner_mut();
        cw.player_bounty_pool.insert(P1, 10_000_000.0);
        cw.player_bounty_pool.insert(P2, 25_000_000.0);
        cw.player_bounty_pool.insert(CORP_ID, 50_000_000.0);
        cw.player_bounty_pool.insert(ALLIANCE_ID, 100_000_000.0);

        cw.bounty_hunter_claimed.insert(P1, 30_000_000.0);
        cw.bounty_hunter_claimed.insert(P2, 70_000_000.0);
    });

    // 1. GetTopPilotBounties (page=1, V24 wire: 2-tuple `(rows, lastFetchingTime)` sorted desc: P2 25M, P1 10M)
    let top_pilots = common::borrow_wire_harness(&ctx, &mut s1)
        .call_ok(
            "bountyProxy",
            None,
            "GetTopPilotBounties",
            &[PyRep::Integer(1)],
            &empty_kw,
        )
        .await;
    let PyRep::Tuple(tp_tuple) = top_pilots else {
        panic!("expected 2-tuple (rows, lastFetchingTime)")
    };
    assert_eq!(tp_tuple.len(), 2);
    assert!(tp_tuple[1].as_i64().unwrap_or(0) > 0);
    let PyRep::List(tp_list) = &tp_tuple[0] else {
        panic!("expected list in result[0]")
    };
    assert_eq!(tp_list.len(), 2);
    let tp0 = kv_map(&tp_list[0]);
    assert_eq!(tp0.get("targetID"), Some(&PyRep::Integer(P2)));
    assert_eq!(tp0.get("bounty"), Some(&PyRep::Real(25_000_000.0)));
    assert_eq!(tp0.get("bountyISK"), Some(&PyRep::Real(25_000_000.0)));
    assert_eq!(tp0.get("corporationID"), Some(&PyRep::Integer(CORP_ID)));
    assert_eq!(tp0.get("allianceID"), Some(&PyRep::Integer(ALLIANCE_ID)));
    assert_eq!(tp0.get("rowNumber"), Some(&PyRep::Integer(1)));
    let tp1 = kv_map(&tp_list[1]);
    assert_eq!(tp1.get("targetID"), Some(&PyRep::Integer(P1)));
    assert_eq!(tp1.get("bounty"), Some(&PyRep::Real(10_000_000.0)));
    assert_eq!(tp1.get("rowNumber"), Some(&PyRep::Integer(2)));

    // 2. GetTopCorpBounties (page=1, V24 wire: 2-tuple `(rows, lastFetchingTime)`)
    let top_corps = common::borrow_wire_harness(&ctx, &mut s1)
        .call_ok(
            "bountyProxy",
            None,
            "GetTopCorpBounties",
            &[PyRep::Integer(1)],
            &empty_kw,
        )
        .await;
    let PyRep::Tuple(tc_tuple) = top_corps else {
        panic!("expected 2-tuple (rows, lastFetchingTime)")
    };
    assert_eq!(tc_tuple.len(), 2);
    assert!(tc_tuple[1].as_i64().unwrap_or(0) > 0);
    let PyRep::List(tc_list) = &tc_tuple[0] else {
        panic!("expected list in result[0]")
    };
    assert!(tc_list
        .iter()
        .map(kv_map)
        .any(|k| k.get("targetID") == Some(&PyRep::Integer(CORP_ID))
            && k.get("bounty") == Some(&PyRep::Real(50_000_000.0))
            && k.get("corporationID") == Some(&PyRep::Integer(CORP_ID))
            && k.get("allianceID") == Some(&PyRep::Integer(ALLIANCE_ID))
            && k.get("rowNumber") == Some(&PyRep::Integer(1))));

    // 3. GetTopAllianceBounties (page=1, V24 wire: 2-tuple `(rows, lastFetchingTime)`)
    let top_alliances = common::borrow_wire_harness(&ctx, &mut s1)
        .call_ok(
            "bountyProxy",
            None,
            "GetTopAllianceBounties",
            &[PyRep::Integer(1)],
            &empty_kw,
        )
        .await;
    let PyRep::Tuple(ta_tuple) = top_alliances else {
        panic!("expected 2-tuple (rows, lastFetchingTime)")
    };
    assert_eq!(ta_tuple.len(), 2);
    assert!(ta_tuple[1].as_i64().unwrap_or(0) > 0);
    let PyRep::List(ta_list) = &ta_tuple[0] else {
        panic!("expected list in result[0]")
    };
    assert!(ta_list
        .iter()
        .map(kv_map)
        .any(|k| k.get("targetID") == Some(&PyRep::Integer(ALLIANCE_ID))
            && k.get("bounty") == Some(&PyRep::Real(100_000_000.0))
            && k.get("corporationID") == Some(&PyRep::None)
            && k.get("allianceID") == Some(&PyRep::Integer(ALLIANCE_ID))
            && k.get("rowNumber") == Some(&PyRep::Integer(1))));

    // 4. GetTopPilotBountyHunters (page=1, V24 wire: 2-tuple `(rows, timestamp)`, client subscripts `result[0]`)
    let top_hunters = common::borrow_wire_harness(&ctx, &mut s1)
        .call_ok(
            "bountyProxy",
            None,
            "GetTopPilotBountyHunters",
            &[PyRep::Integer(1)],
            &empty_kw,
        )
        .await;
    let PyRep::Tuple(th_tuple) = top_hunters else {
        panic!("expected 2-tuple")
    };
    assert_eq!(th_tuple.len(), 2);
    let PyRep::List(th_list) = &th_tuple[0] else {
        panic!("expected list in result[0]")
    };
    assert!(!th_list.is_empty());
    let th0 = kv_map(&th_list[0]);
    assert_eq!(th0.get("targetID"), Some(&PyRep::Integer(P2)));
    assert_eq!(th0.get("bountyHunterID"), Some(&PyRep::Integer(P2)));
    assert_eq!(th0.get("bounty"), Some(&PyRep::Real(70_000_000.0)));
    assert_eq!(th0.get("bountyISK"), Some(&PyRep::Real(70_000_000.0)));
    assert_eq!(th0.get("bountiesClaimed"), Some(&PyRep::Real(70_000_000.0)));
    assert_eq!(th0.get("numberOfKills"), Some(&PyRep::Integer(1)));
    assert_eq!(th0.get("rowNumber"), Some(&PyRep::Integer(1)));
    assert_eq!(th0.get("corporationID"), Some(&PyRep::Integer(CORP_ID)));
    assert_eq!(th0.get("allianceID"), Some(&PyRep::Integer(ALLIANCE_ID)));
    assert!(th_tuple[1].as_i64().unwrap_or(0) > 0);

    // 5. GetTopCorporationBountyHunters (page=1, V24 wire: 2-tuple `(rows, timestamp)`)
    let top_corp_hunters = common::borrow_wire_harness(&ctx, &mut s1)
        .call_ok(
            "bountyProxy",
            None,
            "GetTopCorporationBountyHunters",
            &[PyRep::Integer(1)],
            &empty_kw,
        )
        .await;
    let PyRep::Tuple(tch_tuple) = top_corp_hunters else {
        panic!("expected 2-tuple")
    };
    assert_eq!(tch_tuple.len(), 2);
    let PyRep::List(tch_list) = &tch_tuple[0] else {
        panic!("expected list in result[0]")
    };
    assert!(tch_list
        .iter()
        .map(kv_map)
        .any(|k| k.get("targetID") == Some(&PyRep::Integer(CORP_ID))
            && k.get("bountyHunterID") == Some(&PyRep::Integer(CORP_ID))
            && k.get("bountiesClaimed") == Some(&PyRep::Real(100_000_000.0))
            && k.get("rowNumber") == Some(&PyRep::Integer(1))));

    // 6. GetTopAllianceBountyHunters (page=1, V24 wire: 2-tuple `(rows, timestamp)`)
    // Strict client contract check verifies `.bountyHunterID`, `.bountiesClaimed`, `.numberOfKills`, `.rowNumber`, `.corporationID`, `.allianceID`.
    let top_alli_hunters = common::borrow_wire_harness(&ctx, &mut s1)
        .call_ok(
            "bountyProxy",
            None,
            "GetTopAllianceBountyHunters",
            &[PyRep::Integer(1)],
            &empty_kw,
        )
        .await;
    let PyRep::Tuple(tah_tuple) = top_alli_hunters else {
        panic!("expected 2-tuple")
    };
    assert_eq!(tah_tuple.len(), 2);
    let PyRep::List(tah_list) = &tah_tuple[0] else {
        panic!("expected list in result[0]")
    };
    assert!(tah_list
        .iter()
        .map(kv_map)
        .any(|k| k.get("targetID") == Some(&PyRep::Integer(ALLIANCE_ID))
            && k.get("bountyHunterID") == Some(&PyRep::Integer(ALLIANCE_ID))
            && k.get("bountiesClaimed") == Some(&PyRep::Real(100_000_000.0))
            && k.get("numberOfKills") == Some(&PyRep::Integer(1))
            && k.get("rowNumber") == Some(&PyRep::Integer(1))
            && k.get("corporationID") == Some(&PyRep::None)
            && k.get("allianceID") == Some(&PyRep::Integer(ALLIANCE_ID))));
}

#[tokio::test]
async fn test_bounty_proxy_empty_leaderboards_return_v24_two_tuple() {
    // Regression (#1785): opening Bounty Office before any bounties exist must receive `(rows, ticks)` 2-tuple
    // so V24 `bountySvc.GetTopBounties` (`newBounties, lastFetchingTime = fetcher(page)`) never unpack-crashes.
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);
    let empty_kw = HashMap::new();
    let mut s1 = setup_pilot(&ctx, 602, "demo", "demo-secret", P1).await;

    for method in [
        "GetTopPilotBounties",
        "GetTopCorpBounties",
        "GetTopAllianceBounties",
        "GetTopPilotBountyHunters",
        "GetTopCorporationBountyHunters",
        "GetTopAllianceBountyHunters",
        "GetTopBountyHunters",
    ] {
        let rep = common::borrow_wire_harness(&ctx, &mut s1)
            .call_ok("bountyProxy", None, method, &[PyRep::Integer(0)], &empty_kw)
            .await;
        let PyRep::Tuple(parts) = rep else {
            panic!("{method} on empty bounty pool must return (rows, lastFetchingTime) 2-tuple");
        };
        assert_eq!(parts.len(), 2, "{method} tuple length must be 2");
        assert!(
            matches!(&parts[0], PyRep::List(rows) if rows.is_empty()),
            "{method} empty pool must return empty list in tuple[0]"
        );
        assert!(
            parts[1].as_i64().unwrap_or(0) > 0,
            "{method} tuple[1] must be positive BlueOS filetime ticks"
        );
    }
}
