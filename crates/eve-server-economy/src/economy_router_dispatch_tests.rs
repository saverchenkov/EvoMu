//! Relocated economy-layer router dispatch, canonical wire, teardown, role-gate, and security tests (`#1682`).
//!
//! Exercises extracted `economy` MachoNet RPCs (`contractProxy`, `marketProxy`, `trademgr`,
//! `industryManager`, `facilityManager`, `blueprintManager`, `planetMgr`,
//! `planetOrbitalRegistryBroker`, `raffleProxy`, `raffleMgr`, `account` ledger/serverops,
//! `billMgr`, `LPStoreMgr`, `LPSvc`, `rewardMgr`, `RWManager`, `storeManager`,
//! `FastCheckoutService`, `activityMgr`) through [`crate::router::ServerContext`] configured
//! with [`crate::service_layer_bundle`].

#![forbid(unsafe_code)]

use crate::router::client_wire::ClientWireSession;
use crate::router::rpc_registry::{RpcCallerClass, RpcRegistry};
use crate::router::session_transition::{SessionTransitionSpec, TransitionKind};
use crate::router::ServerContext;
use crate::services::serverops_cluster::{bill_note_id, CorpBillRecord};
use crate::test_helpers::test_ctx;
use crate::world_seeder::{load_market_order_meta, save_market_order_meta, MarketOrderMeta};
use eve_db::{
    corp_roles, ContractRecord, CorporationRecord, IndustryJobRecord, InventoryFlag,
    InventoryItemRecord, IskCents, MarketOrderRecord, OwnerNoteRecord,
};
use eve_machonet::{service_roles, SessionState};
use eve_proto::{BridgeRpcError, ClientError, PyRep, RejectionFacts, UserErrorArg, UserErrorKey};
use std::collections::{HashMap, HashSet};

fn assert_rejected_wire_facts(
    service: &str,
    method: &str,
    char_id: Option<i64>,
    err: &BridgeRpcError,
    expected_code: &str,
    expected_key: UserErrorKey,
) -> (RejectionFacts, Vec<(String, PyRep)>) {
    use eve_server::flight_recorder::FlightRecorder;
    use eve_server::router::rpc_fault_policy::map_call_req_error_with_telemetry;

    assert_eq!(err.code, expected_code, "{service}.{method} code mismatch");
    let mapping = err.to_client_error_mapped(service, method);
    assert!(
        !mapping.used_unmapped_custom_info_fallback,
        "{service}.{method} ({}) must not fall back to unmapped CustomInfo",
        err.code
    );
    let fr = FlightRecorder::new();
    let (wire_err, used_fb) =
        map_call_req_error_with_telemetry(&fr, char_id, service, method, err);
    assert!(
        !used_fb,
        "{service}.{method} ({}) telemetry must not record unmapped CustomInfo fallback",
        err.code
    );
    assert_eq!(fr.unmapped_custom_info_fallback_total(), 0);
    assert_eq!(wire_err, mapping.client_error);
    match mapping.client_error {
        ClientError::Rejected { key, args, .. } => {
            assert_eq!(key, expected_key, "{service}.{method} UserErrorKey mismatch");
            let facts = err
                .rejection_facts()
                .expect("migrated error must carry RejectionFacts")
                .clone();
            (facts, args)
        }
        other => panic!(
            "{service}.{method} expected ClientError::Rejected({expected_key:?}), got {other:?}"
        ),
    }
}

fn extract_substruct_bound_id(rep: &PyRep) -> Option<u64> {
    match rep {
        PyRep::SubStruct(inner) | PyRep::SubStream(inner) => extract_substruct_bound_id(inner),
        PyRep::Tuple(parts) => {
            if let Some(s) = parts.first().and_then(PyRep::as_str) {
                s.rsplit_once(':')
                    .and_then(|(_, right)| right.parse::<u64>().ok())
            } else if let Some(PyRep::Bytes(raw)) = parts.first() {
                std::str::from_utf8(raw)
                    .ok()?
                    .rsplit(':')
                    .next()?
                    .parse::<u64>()
                    .ok()
            } else {
                parts.first().and_then(extract_substruct_bound_id)
            }
        }
        _ => None,
    }
}

fn seed_pilot(
    ctx: &ServerContext,
    char_id: i64,
    user_id: u64,
    ship_id: i64,
    ship_type_id: u32,
    solar_system_id: u32,
    station_id: Option<i64>,
) -> SessionState {
    ctx.db.with_mut_snapshot(|snap| {
        snap.accounts.entry(format!("u_{user_id}")).or_insert_with(|| eve_db::AccountRecord {
            user_id,
            username: format!("u_{user_id}"),
            password_token: "test".into(),
            role: eve_db::service_roles::ROLE_PLAYER,
            banned_until_unix: None,
            ban_reason: None,
        });
        let mut ch = snap
            .characters
            .values()
            .next()
            .expect("demo character")
            .clone();
        ch.character_id = char_id;
        ch.user_id = user_id;
        ch.name = format!("EconPilot-{char_id}");
        ch.solar_system_id = solar_system_id;
        ch.station_id = station_id;
        ch.structure_id = None;
        ch.active_ship_id = ship_id;
        ch.balance = IskCents::from_isk(1_000_000_000);
        snap.characters.insert(char_id, ch);
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: ship_type_id,
                owner_id: char_id,
                location_id: station_id.unwrap_or(i64::from(solar_system_id)),
                flag: if station_id.is_some() {
                    InventoryFlag::Hangar
                } else {
                    InventoryFlag::None
                },
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });
    let mut sess = SessionState::new(user_id);
    sess.user_id = Some(user_id);
    sess.character_id = Some(char_id);
    let ch = ctx.db.get_character(char_id).unwrap();
    crate::router::session_transition::apply_session_from_character(&mut sess, &ch, None, Some(&ctx.sde));
    ctx.db
        .acquire_online_lock(user_id, sess.session_id, Some(char_id), true, ctx.now_unix())
        .expect("acquire online lock for seeded pilot");
    sess
}

fn seed_locked_direct_trade(
    ctx: &ServerContext,
    sess_a: &SessionState,
    char_a: i64,
    char_b: i64,
    trade_station_id: i64,
    item_station_id: i64,
    trade_id: i64,
    item_id: i64,
) -> u64 {
    let note_id = -(7_300_000_000_000_i64.saturating_add(trade_id.abs()));
    let json = serde_json::to_string(&crate::router::binding::binding_helpers::TradeSessionState {
        trade_id,
        station_id: trade_station_id,
        char_a,
        char_b,
        items_a: vec![(item_id, 1)],
        items_b: Vec::new(),
        money_a_cents: 0,
        money_b_cents: 0,
        accept_a: false,
        accept_b: false,
        completed: false,
        cancelled: false,
    })
    .unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            item_id,
            InventoryItemRecord {
                item_id,
                type_id: 34,
                owner_id: char_a,
                location_id: item_station_id,
                flag: InventoryFlag::Hangar,
                quantity: 10,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.owner_notes.insert(
            note_id,
            OwnerNoteRecord {
                note_id,
                character_id: -73,
                item_id: 0,
                label: "trade".into(),
                note: json,
                timestamp_unix: ctx.now_unix(),
            },
        );
    });
    ctx.bind_object(sess_a, "trademgr", trade_id)
        .expect("bind trademgr object")
}

#[tokio::test]
async fn track_2b_2c_2d_economy_registry_and_dispatch() {
    let ctx = test_ctx();
    let registry = RpcRegistry::from_descriptors(&[crate::services::descriptors::economy::RPC_DESCRIPTOR]);

    let expected_modules = [
        ("crates/eve-server-economy/src/services/hypernet_raffle_ops.rs", 18usize),
        ("crates/eve-server-economy/src/services/industry_facilities_bps.rs", 12),
        ("crates/eve-server-economy/src/services/pi_colonies.rs", 8),
        ("crates/eve-server-economy/src/services/pi_orbital_registry.rs", 4),
        ("crates/eve-server-economy/src/services/pi_orbitals_gm.rs", 9),
        ("crates/eve-server-economy/src/services/pi_orbitals.rs", 17),
        ("crates/eve-server-economy/src/services/market_orders_escrow.rs", 5),
        ("crates/eve-server-economy/src/services/contracts_service.rs", 20),
        ("crates/eve-server-economy/src/services/market_contracts.rs", 26),
        ("crates/eve-server-economy/src/services/wallet_serverops.rs", 35),
        ("crates/eve-server-economy/src/services/market_trading.rs", 11),
        ("crates/eve-server-economy/src/services/wallet_ledger.rs", 5),
        ("crates/eve-server-economy/src/services/industry_pi.rs", 4),
        ("crates/eve-server-economy/src/services/industry_job_queries.rs", 5),
        ("crates/eve-server-economy/src/services/industry_jobs.rs", 1),
        ("crates/eve-server-economy/src/services/industry_jobs_lifecycle.rs", 3),
        ("crates/eve-server-economy/src/services/wallet_services_ext.rs", 17),
        ("crates/eve-server-economy/src/services/lp_store.rs", 13),
        ("crates/eve-server-economy/src/services/fast_checkout_and_activity.rs", 16),
    ];
    let modules = crate::compiled_rpc_modules();
    assert_eq!(modules.len(), expected_modules.len());
    for (file, min_len) in expected_modules {
        let entry = modules
            .iter()
            .find(|m| m.file == file)
            .unwrap_or_else(|| panic!("missing economy module {file}"));
        assert!(
            entry.rpcs.len() >= min_len,
            "unexpected RPC count for {file}: {} < {min_len}",
            entry.rpcs.len()
        );
    }

    for (svc, method) in [
        ("raffleProxy", "AmIBanned"),
        ("raffleProxy", "Grab"),
        ("blueprintManager", "GetLimits"),
        ("planetMgr", "GetColony"),
        ("planetOrbitalRegistryBroker", "GetSettingsInfo"),
        ("planetMgr", "GMGetCompleteResource"),
        ("planetMgr", "GetProgramResultInfo"),
        ("marketProxy", "GetOldPriceHistory"),
        ("contractProxy", "GetLoginInfo"),
        ("contractProxy", "NumOutstandingContracts"),
        ("marketProxy", "GetPlexOrders"),
        ("marketProxy", "GetMarketGroups"),
        ("account", "GiveCashFromCorpAccount"),
        ("account", "GetTransactions"),
        ("industryManager", "InstallJob"),
        ("industryManager", "CancelJob"),
        ("industryManager", "CompleteManyJobs"),
        ("trademgr", "List"),
        ("planetMgr", "GetPlanetInfo"),
    ] {
        assert!(
            registry.lookup(svc, method).is_some(),
            "missing economy registry lookup for {svc}.{method}"
        );
    }

    let corp_id = ctx
        .db
        .with_snapshot(|snap| snap.characters.get(&90_000_001).map(|c| c.corporation_id))
        .unwrap_or(98_000_001);
    let mut sess = SessionState::new(98_202);
    sess.user_id = Some(1);
    sess.character_id = Some(90_000_001);
    sess.corporation_id = Some(corp_id);
    sess.station_id = Some(60_003_760);
    sess.solar_system_id = Some(30_000_142);
    sess.role = ServerContext::ROLE_GM_CANONICAL_MASK;
    let kw = HashMap::new();

    for (svc, method, args) in [
        ("blueprintManager", "GetLimits", vec![]),
        ("planetOrbitalRegistryBroker", "GetSettingsInfo", vec![PyRep::Integer(40_009_082)]),
        ("map", "GetIndustryCostModifier", vec![PyRep::Integer(30_000_142)]),
        ("contractProxy", "GetLoginInfo", vec![]),
        ("contractProxy", "NumOutstandingContracts", vec![]),
        ("marketProxy", "GetMarketGroups", vec![]),
        ("account", "GetEntryTypes", vec![]),
        ("account", "GetTransactions", vec![]),
        ("planetMgr", "GetPlanetInfo", vec![PyRep::Integer(40_009_082)]),
    ] {
        assert!(
            ctx.dispatch_rpc(&mut sess, svc, None, method, &args, &kw, None)
                .await
                .is_ok(),
            "{svc}.{method} failed"
        );
    }

    // Preserved abyssal pocket restriction in industry_facilities_bps::dispatch_rpc
    let prev_char_loc = ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&90_000_001).unwrap();
        let prev = (ch.solar_system_id, ch.station_id, ch.structure_id);
        ch.solar_system_id = 32_000_001;
        ch.station_id = None;
        ch.structure_id = None;
        prev
    });
    let mut abyss_sess = sess.clone();
    abyss_sess.solar_system_id = Some(32_000_001);
    abyss_sess.station_id = None;
    abyss_sess.structure_id = None;
    let abyss_err = ctx
        .dispatch_rpc(
            &mut abyss_sess,
            "map",
            None,
            "GetIndustryCostModifier",
            &[PyRep::Integer(30_000_142)],
            &kw,
            None,
        )
        .await
        .expect_err("abyssal map restriction must block map.GetIndustryCostModifier");
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            (ch.solar_system_id, ch.station_id, ch.structure_id) = prev_char_loc;
        }
    });
    assert_eq!(abyss_err.code, "MapDisabledInAbyssalSpace");

    // Unregistered economy service methods fail cleanly with UnimplementedRPC
    for (svc, method) in [
        ("FastCheckoutService", "UnregisteredCheckoutMethod"), // rpc-lint: allow negative dispatch test fixture
        ("activityMgr", "UnregisteredActivityMethod"), // rpc-lint: allow negative dispatch test fixture
        ("LPStoreMgr", "UnregisteredLpMethod"), // rpc-lint: allow negative dispatch test fixture
        ("LPSvc", "UnregisteredLpSvcMethod"), // rpc-lint: allow negative dispatch test fixture
        ("rewardMgr", "UnregisteredRewardMethod"), // rpc-lint: allow negative dispatch test fixture
        ("RWManager", "unregistered_rw_method"), // rpc-lint: allow negative dispatch test fixture
        ("marketProxy", "UnregisteredMarketMethod"), // rpc-lint: allow negative dispatch test fixture
        ("planetMgr", "UnregisteredPlanetMethod"), // rpc-lint: allow negative dispatch test fixture
        ("industryMonitor", "UnregisteredIndustryMonitorMethod"), // rpc-lint: allow negative dispatch test fixture
    ] {
        let err = ctx
            .dispatch_rpc(&mut sess, svc, None, method, &[], &kw, None)
            .await
            .expect_err("unregistered economy method must fail with UnimplementedRPC");
        assert_eq!(err.code, "UnimplementedRPC"); // rpc-lint: allow MachoNet error code assertion
    }
}

#[tokio::test]
async fn give_cash_from_corp_account_dispatches_both_wallet_ledger_and_division_transfers() {
    let ctx = test_ctx();
    let ceo_id = 90_000_001_i64;
    let target_id = 90_000_002_i64;
    let corp_id = 98_000_001_i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&ceo_id) {
            ch.corporation_id = corp_id;
        }
        if let Some(corp) = snap.corporations.get_mut(&corp_id) {
            corp.ensure_wallet_divisions();
        }
    });
    let mut sess = SessionState::new(98_603);
    sess.user_id = Some(1);
    sess.character_id = Some(ceo_id);
    sess.corporation_id = Some(corp_id);
    sess.station_id = Some(60_003_760);
    sess.solar_system_id = Some(30_000_142);

    let dividend_kw = HashMap::from([(
        "reason".to_string(),
        PyRep::String("Corp dividend".into()),
    )]);
    let payout_rep = ctx
        .dispatch_rpc(
            &mut sess,
            "account",
            None,
            "GiveCashFromCorpAccount",
            &[
                PyRep::Integer(target_id),
                PyRep::Real(50_000.0),
                PyRep::Integer(1000),
            ],
            &dividend_kw,
            None,
        )
        .await
        .expect("wallet_ledger payout via GiveCashFromCorpAccount succeeds");
    assert_eq!(payout_rep, PyRep::None);

    let empty_kw = HashMap::new();
    let div_rep = ctx
        .dispatch_rpc(
            &mut sess,
            "account",
            None,
            "GiveCashFromCorpAccount",
            &[PyRep::Integer(1), PyRep::Integer(2), PyRep::Real(100.0)],
            &empty_kw,
            None,
        )
        .await
        .expect("division transfer via GiveCashFromCorpAccount succeeds");
    assert_eq!(div_rep.dict_get("fromDivisionID").and_then(PyRep::as_i64), Some(1));
    assert_eq!(div_rep.dict_get("toDivisionID").and_then(PyRep::as_i64), Some(2));
    assert_eq!(div_rep.dict_get("transferredISK").and_then(PyRep::as_f64), Some(100.0));

    let err = ctx
        .dispatch_rpc(
            &mut sess,
            "account",
            None,
            "GiveCashFromCorpAccount",
            &[
                PyRep::Integer(1),
                PyRep::Integer(target_id),
                PyRep::Real(100.0),
            ],
            &empty_kw,
            None,
        )
        .await
        .expect_err("invalid 3-arg division transfer must return InvalidTransferDivision");
    assert_eq!(err.code, "InvalidTransferDivision");

    ctx.db.with_snapshot(|snap| {
        let corp = &snap.corporations[&corp_id];
        assert_eq!(
            corp.division_balance(1),
            eve_db::IskCents::from_isk(99_949_900)
        );
        assert_eq!(
            corp.division_balance(2),
            eve_db::IskCents::from_isk(100)
        );
        assert_eq!(
            snap.characters[&target_id].balance,
            eve_db::IskCents::from_isk(50_050_000)
        );
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn canonical_wire_trademgr_industry_and_planet_dispatch() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let peer_id = 90_000_002_i64;
    let jita_station_id = 60_003_760_i64;
    let jita_planet_id = 40_009_082_i64;
    let now = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(jita_station_id);
            ch.solar_system_id = 30_000_142;
        }
        if let Some(ch) = snap.characters.get_mut(&peer_id) {
            ch.station_id = Some(jita_station_id);
            ch.solar_system_id = 30_000_142;
        }
        snap.industry_jobs.insert(
            93_311,
            IndustryJobRecord {
                job_id: 93_311,
                installer_id: char_id,
                facility_id: jita_station_id,
                blueprint_item_id: 88_101,
                blueprint_type_id: 688,
                activity_id: 1,
                runs: 1,
                product_type_id: 587,
                status: "Active".into(),
                duration_seconds: 600,
                start_unix: now,
                blueprint_location_id: jita_station_id,
                output_location_id: jita_station_id,
                ..Default::default()
            },
        );
        snap.industry_jobs.insert(
            93_312,
            IndustryJobRecord {
                job_id: 93_312,
                installer_id: char_id,
                facility_id: jita_station_id,
                blueprint_item_id: 88_102,
                blueprint_type_id: 688,
                activity_id: 8,
                runs: 2,
                product_type_id: 11372,
                status: "Failed".into(),
                duration_seconds: 600,
                start_unix: now,
                blueprint_location_id: jita_station_id,
                output_location_id: jita_station_id,
                completed_unix: Some(now + 600),
                completed_character_id: Some(char_id),
                ..Default::default()
            },
        );
    });

    let mut dir_sess = SessionState::new(98_001);
    dir_sess.user_id = Some(1);
    dir_sess.character_id = Some(char_id);
    dir_sess.station_id = Some(jita_station_id);
    dir_sess.solar_system_id = Some(30_000_142);
    dir_sess.region_id = Some(10_000_002);
    dir_sess.role = service_roles::ROLE_PLAYER_DEFAULT | service_roles::ROLE_ADMIN;
    let kw = HashMap::new();

    let mut wire = ClientWireSession::from_session(&ctx, dir_sess.clone());
    for (svc, method, args) in [
        ("planetMgr", "GetPlanetsForChar", vec![]),
        ("planetMgr", "GMGetSynchedServerState", vec![PyRep::Integer(jita_planet_id)]),
        ("industryManager", "GetJob", vec![PyRep::Integer(93_311)]),
        ("industryManager", "GetJobsByOwner", vec![PyRep::Integer(char_id)]),
    ] {
        let dir_rep = ctx
            .dispatch_rpc(&mut dir_sess, svc, None, method, &args, &kw, None)
            .await
            .unwrap_or_else(|e| panic!("direct {svc}.{method} failed: {e:?}"));
        let wire_out = wire.call_wire(svc, None, method, &args, &kw).await;
        assert!(wire_out.marshal_errors.is_empty());
        assert_eq!(dir_rep, wire_out.rpc_result.unwrap());
    }

    // Advance clock past end_unix: confirm Ready (3, successfulRuns=1) and terminal Failed invention
    // (101 Delivered, successfulRuns=0, never promoted to 3) match direct == wire for both GetJob and GetJobsByOwner.
    ctx.advance_secs(600);
    let extract_job = |rep: &PyRep, jid: i64| -> PyRep {
        match rep {
            PyRep::List(items) => items
                .iter()
                .find(|item| item.dict_get("jobID") == Some(&PyRep::Integer(jid)))
                .cloned()
                .unwrap_or_else(|| panic!("missing jobID {jid} in {items:?}")),
            _ => rep.clone(),
        }
    };
    for (method, arg, jid, expected_status, expected_ok_runs) in [
        ("GetJob", 93_311_i64, 93_311_i64, 3_i64, 1_i64),
        ("GetJob", 93_312_i64, 93_312_i64, 101_i64, 0_i64),
        ("GetJobsByOwner", char_id, 93_311_i64, 3_i64, 1_i64),
        ("GetJobsByOwner", char_id, 93_312_i64, 101_i64, 0_i64),
    ] {
        let args = [PyRep::Integer(arg)];
        let dir_rep = ctx
            .dispatch_rpc(&mut dir_sess, "industryManager", None, method, &args, &kw, None)
            .await
            .expect("direct job query");
        let wire_out = wire
            .call_wire("industryManager", None, method, &args, &kw)
            .await;
        assert!(wire_out.marshal_errors.is_empty());
        let wire_rep = wire_out.rpc_result.expect("wire job query");
        assert_eq!(dir_rep, wire_rep);
        let job_rep = extract_job(&dir_rep, jid);
        assert_eq!(job_rep.dict_get("status"), Some(&PyRep::Integer(expected_status)));
        assert_eq!(
            job_rep.dict_get("successfulRuns"),
            Some(&PyRep::Integer(expected_ok_runs))
        );
    }

    // trademgr.InitiateTrade direct == wire SubStruct shape & CachedMethodCallResult for marketProxy
    let peer_uid = ctx.db.with_mut_snapshot(|snap| {
        let peer_uid = snap.characters.get(&peer_id).map_or(2, |c| c.user_id);
        snap.accounts.entry(format!("u_{peer_uid}")).or_insert_with(|| eve_db::AccountRecord {
            user_id: peer_uid,
            username: format!("u_{peer_uid}"),
            password_token: "test".into(),
            role: eve_db::service_roles::ROLE_PLAYER,
            banned_until_unix: None,
            ban_reason: None,
        });
        peer_uid
    });
    let _ = ctx.db.acquire_online_lock(1, 98_001, Some(char_id), true, ctx.now_unix());
    let _ = ctx.db.acquire_online_lock(peer_uid, 98_002, Some(peer_id), false, ctx.now_unix());
    let direct_trade = ctx
        .dispatch_rpc(&mut dir_sess, "trademgr", None, "InitiateTrade", &[PyRep::Integer(peer_id)], &kw, None)
        .await
        .expect("direct trademgr.InitiateTrade");
    assert!(extract_substruct_bound_id(&direct_trade).is_some());

    for (method, call_args) in [
        ("GetOrders", vec![PyRep::Integer(34)]),
        ("GetPlexOrders", vec![]),
    ] {
        let rep = ctx
            .dispatch_rpc(
                &mut dir_sess,
                "marketProxy",
                None,
                method,
                &call_args,
                &kw,
                Some("machoNet:26000"),
            )
            .await
            .expect(method);
        let PyRep::Object { type_name, args } = rep else {
            panic!("expected V24 CachedMethodCallResult for marketProxy.{method}");
        };
        assert_eq!(
            type_name,
            eve_proto::marshal::V24_CACHED_METHOD_CALL_RESULT_CLASS,
            "marketProxy.{method} must wrap in V24 CachedMethodCallResult"
        );
        let PyRep::Tuple(items) = *args else {
            panic!("expected 3-tuple args in CachedMethodCallResult for marketProxy.{method}");
        };
        assert_eq!(items.len(), 3);
        let PyRep::Dict(entries) = &items[0] else {
            panic!("expected versionCheck dict in CachedMethodCallResult for marketProxy.{method}");
        };
        let vc = entries
            .iter()
            .find(|(k, _)| k.as_str() == Some("versionCheck"))
            .map(|(_, v)| v);
        assert_eq!(
            vc,
            Some(&PyRep::Tuple(vec![
                PyRep::String("always".into()),
                PyRep::None,
                PyRep::None,
            ]))
        );
        assert!(matches!(items[1], PyRep::SubStream(_)));
    }
    for (svc, method) in [
        ("marketProxy", "StartupCheck"),
        ("account", "GetEntryTypes"),
    ] {
        let rep = ctx
            .dispatch_rpc(&mut dir_sess, svc, None, method, &[], &kw, Some("machoNet:26000"))
            .await
            .expect(method);
        assert!(
            !matches!(
                &rep,
                PyRep::Object { type_name, .. }
                    if type_name == eve_proto::marshal::V24_CACHED_METHOD_CALL_RESULT_CLASS
                        || type_name == "objectCaching.CachedMethodCallResult"
            ),
            "{svc}.{method} must not be wrapped in CachedMethodCallResult"
        );
    }

    // Role gate check on economy GM/QA RPCs
    dir_sess.role = service_roles::ROLE_PLAYER;
    for (svc, method) in [
        ("contractProxy", "GM_ExpireContract"),
        ("raffleMgr", "QA_SeedRaffles"),
    ] {
        let err = ctx
            .dispatch_rpc(&mut dir_sess, svc, None, method, &[], &kw, None)
            .await
            .unwrap_err();
        assert_eq!(err.code, "InsufficientRole", "player must be denied {svc}.{method}");
    }
    dir_sess.role = service_roles::ROLE_QA;
    let qa_gm_err = ctx
        .dispatch_rpc(
            &mut dir_sess,
            "contractProxy",
            None,
            "GM_ExpireContract",
            &[],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(
        qa_gm_err.code,
        "InsufficientRole",
        "ROLE_QA without GM role must be denied contractProxy.GM_ExpireContract"
    );
}

#[tokio::test]
async fn canonical_wire_trademgr_trade_offer_notifications_shape_checked() {
    use crate::router::notify_registry::all_registered_notifications;
    use crate::router::notify_shape_check::check_notification_shape;

    let ctx = test_ctx();
    let char_a = 90_000_001_i64;
    let char_b = 90_000_002_i64;
    let corp_id = 98_933_701_i64;
    let station_id = 60_003_760_i64;
    let sys_id = 30_000_142_u32;
    let trade_item_id = 933_700_001_i64;

    let (uid_a, uid_b) = ctx.db.with_mut_snapshot(|snap| {
        let mut ca = snap.characters[&char_a].clone();
        ca.corporation_id = corp_id;
        ca.station_id = Some(station_id);
        ca.solar_system_id = sys_id;
        ca.balance = IskCents::from_isk(100_000);
        let uid_a = ca.user_id;
        snap.characters.insert(char_a, ca.clone());

        let uid_b = snap.characters.get(&char_b).map_or(502, |c| c.user_id);
        let mut cb = snap.characters.get(&char_b).cloned().unwrap_or(ca);
        cb.character_id = char_b;
        cb.user_id = uid_b;
        cb.name = "TradePartner".into();
        cb.corporation_id = corp_id;
        cb.station_id = Some(station_id);
        cb.solar_system_id = sys_id;
        cb.balance = IskCents::from_isk(100_000);
        snap.characters.insert(char_b, cb);

        snap.items.insert(
            trade_item_id,
            InventoryItemRecord {
                item_id: trade_item_id,
                type_id: 34,
                owner_id: char_a,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 10,
                singleton: false,
                ..Default::default()
            },
        );
        (uid_a, uid_b)
    });

    let now = ctx.now_unix();
    ctx.db
        .acquire_online_lock(uid_a, 93_371, Some(char_a), false, now)
        .expect("online lock A");
    ctx.db
        .acquire_online_lock(uid_b, 93_372, Some(char_b), false, now)
        .expect("online lock B");

    let mut sess_a = SessionState::new(93_371);
    sess_a.user_id = Some(uid_a);
    sess_a.character_id = Some(char_a);
    sess_a.corporation_id = Some(corp_id);
    sess_a.solar_system_id = Some(sys_id);
    sess_a.station_id = Some(station_id);
    sess_a.role = service_roles::ROLE_PLAYER_DEFAULT;

    let mut sess_b = SessionState::new(93_372);
    sess_b.user_id = Some(uid_b);
    sess_b.character_id = Some(char_b);
    sess_b.corporation_id = Some(corp_id);
    sess_b.solar_system_id = Some(sys_id);
    sess_b.station_id = Some(station_id);
    sess_b.role = service_roles::ROLE_PLAYER_DEFAULT;

    let kw = HashMap::new();
    ctx.drain_notifications_for_char(char_a);
    ctx.drain_notifications_for_char(char_b);
    let mut notifs = Vec::new();

    let init_rep = ctx
        .dispatch_rpc(
            &mut sess_a,
            "trademgr",
            None,
            "InitiateTrade",
            &[PyRep::Integer(char_b)],
            &kw,
            None,
        )
        .await
        .expect("InitiateTrade");
    assert!(matches!(init_rep, PyRep::SubStruct(_)));
    let init_bid = eve_testkit::client_harness::extract_bound_id_from_wire_rep(&init_rep)
        .expect("bound trade id") as i64;
    let trade_id = ctx
        .dispatch_rpc(
            &mut sess_a,
            "trademgr",
            None,
            "List",
            &[PyRep::Integer(init_bid)],
            &kw,
            None,
        )
        .await
        .expect("trademgr.List")
        .dict_get("tradeContainerID")
        .and_then(PyRep::as_i64)
        .expect("tradeContainerID");
    notifs.extend(ctx.drain_notifications_for_char(char_a));
    notifs.extend(ctx.drain_notifications_for_char(char_b));

    ctx.dispatch_rpc(
        &mut sess_a,
        "trademgr",
        None,
        "AddItem",
        &[
            PyRep::Integer(trade_id),
            PyRep::Integer(trade_item_id),
            PyRep::Integer(1),
        ],
        &kw,
        None,
    )
    .await
    .expect("AddItem");
    let add_a = ctx.drain_notifications_for_char(char_a);
    let add_b = ctx.drain_notifications_for_char(char_b);
    let expected_add_offer = vec![
        PyRep::Integer(trade_id),
        PyRep::List(vec![PyRep::Bool(false), PyRep::Bool(false)]),
    ];
    assert_eq!(
        add_a
            .iter()
            .filter(|n| n.event == "OnTradeOffer")
            .map(|n| &n.args)
            .collect::<Vec<_>>(),
        vec![&expected_add_offer]
    );
    assert_eq!(
        add_b
            .iter()
            .filter(|n| n.event == "OnTradeOffer")
            .map(|n| &n.args)
            .collect::<Vec<_>>(),
        vec![&expected_add_offer]
    );
    notifs.extend(add_a);
    notifs.extend(add_b);

    ctx.dispatch_rpc(
        &mut sess_b,
        "trademgr",
        None,
        "OfferMoney",
        &[PyRep::Integer(trade_id), PyRep::Real(2_500.0)],
        &kw,
        None,
    )
    .await
    .expect("OfferMoney");
    let money_a = ctx.drain_notifications_for_char(char_a);
    let money_b = ctx.drain_notifications_for_char(char_b);
    let expected_money_offer = vec![
        PyRep::Integer(trade_id),
        PyRep::List(vec![PyRep::Real(0.0), PyRep::Real(2_500.0)]),
    ];
    assert_eq!(
        money_a
            .iter()
            .filter(|n| n.event == "OnTradeMoneyOffer")
            .map(|n| &n.args)
            .collect::<Vec<_>>(),
        vec![&expected_money_offer]
    );
    assert_eq!(
        money_b
            .iter()
            .filter(|n| n.event == "OnTradeMoneyOffer")
            .map(|n| &n.args)
            .collect::<Vec<_>>(),
        vec![&expected_money_offer]
    );
    notifs.extend(money_a);
    notifs.extend(money_b);

    ctx.dispatch_rpc(
        &mut sess_b,
        "trademgr",
        None,
        "MakeOffer",
        &[PyRep::Integer(trade_id), PyRep::Bool(true)],
        &kw,
        None,
    )
    .await
    .expect("MakeOffer");
    let make_a = ctx.drain_notifications_for_char(char_a);
    let make_b = ctx.drain_notifications_for_char(char_b);
    let expected_make_offer = vec![
        PyRep::Integer(trade_id),
        PyRep::List(vec![PyRep::Bool(false), PyRep::Bool(true)]),
    ];
    assert_eq!(
        make_a
            .iter()
            .filter(|n| n.event == "OnTradeOffer")
            .map(|n| &n.args)
            .collect::<Vec<_>>(),
        vec![&expected_make_offer]
    );
    assert_eq!(
        make_b
            .iter()
            .filter(|n| n.event == "OnTradeOffer")
            .map(|n| &n.args)
            .collect::<Vec<_>>(),
        vec![&expected_make_offer]
    );
    notifs.extend(make_a);
    notifs.extend(make_b);

    let registry = all_registered_notifications();
    for ev in ["OnTradeOffer", "OnTradeMoneyOffer"] {
        let entry = registry
            .iter()
            .find(|e| e.event == ev)
            .unwrap_or_else(|| panic!("missing registry entry for {ev}"));
        let matched: Vec<_> = notifs.iter().filter(|n| n.event == ev).collect();
        assert!(
            !matched.is_empty(),
            "expected at least one handler-emitted {ev} notification"
        );
        for n in matched {
            check_notification_shape(entry, &n.args)
                .unwrap_or_else(|e| panic!("{ev} failed notify_shape_check: {e}"));
            let recipient_uid = if n.recipient_char_id == char_a {
                Some(uid_a)
            } else {
                Some(uid_b)
            };
            let (_, re_encoded) = ServerContext::build_macho_notification_packet(
                n.recipient_char_id,
                recipient_uid,
                &n.event,
                &n.id_type,
                n.args.clone(),
            );
            assert_eq!(re_encoded, n.marshaled_packet, "{ev} wire bytes mismatch");
        }
    }
}

#[tokio::test]
async fn industry_complete_job_emits_typed_wire_client_errors() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let station_id = 60_003_760_i64;
    let bp_id = 9_691_001_i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(station_id);
            ch.solar_system_id = 30_000_142;
            ch.balance = IskCents::from_isk(1_000_000_000);
        }
        {
            let char_skills = snap.skills.entry(char_id).or_default();
            for sk_tid in [3380_u32, 3402, 3406, 11445, 11448, 11452, 21791] {
                char_skills.insert(
                    sk_tid,
                    eve_db::TrainedSkillRecord {
                        type_id: sk_tid,
                        level: 5,
                        skill_points: 256_000.0,
                    },
                );
            }
            if let Some(bp) = ctx.sde.blueprints.get(&691) {
                if let Some(inv_act) = bp.activities.get("invention").or_else(|| bp.activities.get("8")) {
                    for sk in &inv_act.skills {
                        char_skills.insert(
                            sk.type_id,
                            eve_db::TrainedSkillRecord {
                                type_id: sk.type_id,
                                level: sk.level.max(1),
                                skill_points: 256_000.0,
                            },
                        );
                    }
                    for (idx, mat) in inv_act.materials.iter().enumerate() {
                        let mat_id = 9_691_200_i64 + (idx as i64);
                        snap.items.insert(
                            mat_id,
                            InventoryItemRecord {
                                item_id: mat_id,
                                type_id: mat.type_id,
                                owner_id: char_id,
                                location_id: station_id,
                                flag: InventoryFlag::Hangar,
                                quantity: (mat.quantity.max(1) as i32).saturating_mul(10),
                                version: 1,
                                ..Default::default()
                            },
                        );
                    }
                }
            }
        }
        for (idx, dc_tid) in [20424_u32, 20172].into_iter().enumerate() {
            let dc_id = 9_691_100_i64 + (idx as i64);
            snap.items.insert(
                dc_id,
                InventoryItemRecord {
                    item_id: dc_id,
                    type_id: dc_tid,
                    owner_id: char_id,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: 10,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        snap.items.insert(
            bp_id,
            InventoryItemRecord {
                item_id: bp_id,
                type_id: 691, // Rifter Blueprint BPC for Invention
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                is_blueprint_copy: true,
                blueprint_runs_remaining: Some(5),
                version: 1,
                ..Default::default()
            },
        );
    });
    let mut sess = SessionState::new(98_701);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.station_id = Some(station_id);
    sess.solar_system_id = Some(30_000_142);

    let inv_job = ctx
        .dispatch_rpc(
            &mut sess,
            "industryManager",
            None,
            "InstallJob",
            &[PyRep::Integer(691), PyRep::Integer(8), PyRep::Integer(1)],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap();
    let jid = inv_job.dict_get("jobID").and_then(PyRep::as_i64).unwrap();

    let too_early_err = ctx
        .dispatch_rpc(
            &mut sess,
            "industryManager",
            None,
            "CompleteJob",
            &[PyRep::Integer(jid)],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(too_early_err.code, "IndustryJobNotReady");
    assert!(!too_early_err.to_client_error_mapped("industryManager", "CompleteJob").used_unmapped_custom_info_fallback);

    ctx.advance_secs(500_000);
    ctx.set_invention_roll_override(Some(0.95));
    let inv_failed_err = ctx
        .dispatch_rpc(
            &mut sess,
            "industryManager",
            None,
            "CompleteJob",
            &[PyRep::Integer(jid)],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(inv_failed_err.code, "RamInventionJobFailed");
    assert_eq!(
        inv_failed_err.to_client_error("industryManager", "CompleteJob"),
        ClientError::user_with_args(
            UserErrorKey::RamInventionJobFailed,
            [(
                "info",
                UserErrorArg::Str("Invention roll failed to produce a tech II blueprint".to_owned()),
            )],
        )
    );
}

#[test]
fn trade_session_closed_on_every_transition_kind_and_disconnect() {
    let ctx = test_ctx();
    let jita_sys = 30_000_142_u32;
    let jita_st = 60_003_760_i64;
    let other_sys = 30_000_144_u32;

    // 1. Undock closes open trade and broadcasts OnTradeCancel
    let (char_a, char_b) = (819_001_i64, 819_002_i64);
    let mut sess_a = seed_pilot(&ctx, char_a, 819_001, 819_101, 587, jita_sys, Some(jita_st));
    seed_pilot(&ctx, char_b, 819_002, 819_102, 587, jita_sys, Some(jita_st));
    let trade_bid = seed_locked_direct_trade(&ctx, &sess_a, char_a, char_b, jita_st, jita_st, 819_777, 819_888);
    assert!(ctx.db.with_snapshot(|s| s.is_item_locked_excluding_trade(819_888, None)));
    ctx.drain_notifications_for_char(char_a);
    ctx.drain_notifications_for_char(char_b);

    let spec = SessionTransitionSpec::for_kind(
        char_a,
        TransitionKind::Undock { solar_system_id: jita_sys },
        "undock",
    );
    ctx.execute_session_transition_sync(Some(&mut sess_a), spec)
        .expect("undock transition succeeds");
    assert!(!ctx.db.with_snapshot(|s| s.is_item_locked_excluding_trade(819_888, None)));
    assert!(ctx.verify_bound_object(&sess_a, trade_bid).is_err());
    assert!(ctx.drain_notifications_for_char(char_a).iter().any(|n| n.event == "OnTradeCancel"));
    assert!(ctx.drain_notifications_for_char(char_b).iter().any(|n| n.event == "OnTradeCancel"));

    // 2. Disconnect closes open trade; `.with_close_active_trades(false)` preserves it
    let (char_c, char_d) = (819_010_i64, 819_011_i64);
    let mut sess_c = seed_pilot(&ctx, char_c, 819_010, 819_110, 587, jita_sys, Some(jita_st));
    seed_pilot(&ctx, char_d, 819_011, 819_111, 587, jita_sys, Some(jita_st));
    let opt_bid = seed_locked_direct_trade(&ctx, &sess_c, char_c, char_d, jita_st, jita_st, 819_779, 819_889);
    ctx.drain_notifications_for_char(char_c);
    ctx.drain_notifications_for_char(char_d);
    ctx.execute_session_transition_sync(
        Some(&mut sess_c),
        SessionTransitionSpec::for_kind(
            char_c,
            TransitionKind::JumpSystem { solar_system_id: other_sys },
            "jump_opt_out",
        )
        .with_close_active_trades(false),
    )
    .expect("jump opt-out succeeds");
    assert!(ctx.verify_bound_object(&sess_c, opt_bid).is_ok());
    assert!(!ctx.drain_notifications_for_char(char_c).iter().any(|n| n.event == "OnTradeCancel"));

    ctx.logoff_character_sync(char_c, Some(&mut sess_c));
    assert!(!ctx.db.with_snapshot(|s| s.is_item_locked_excluding_trade(819_889, None)));
    assert!(ctx.verify_bound_object(&sess_c, opt_bid).is_err());
    assert!(ctx.drain_notifications_for_char(char_d).iter().any(|n| n.event == "OnTradeCancel"));
}

#[tokio::test]
async fn raffle_mgr_qa_seed_and_character_seeding_dispatch() {
    let ctx = test_ctx();
    let mut player = SessionState::new(101);
    player.user_id = Some(2);
    player.character_id = Some(90_000_001);
    player.station_id = Some(60_003_760);
    player.solar_system_id = Some(30_000_142);
    player.role = service_roles::ROLE_PLAYER;

    let mut gm = player.clone();
    gm.user_id = Some(1);
    gm.role = ServerContext::ROLE_GM_CANONICAL_MASK;
    let mut gm_undocked = gm.clone();
    gm_undocked.station_id = None;
    let kw = HashMap::new();

    let before_calls = ctx
        .cluster_state
        .read()
        .unwrap()
        .calls_received
        .get("raffleMgr")
        .copied()
        .unwrap_or(0);
    assert_eq!(
        ctx.dispatch_rpc(&mut player, "raffleMgr", None, "QA_SeedRaffles", &[], &kw, None)
            .await
            .unwrap_err()
            .code,
        "InsufficientRole"
    );
    ctx.db.with_mut_snapshot(|s| {
        if let Some(ch) = s.characters.get_mut(&90_000_001) {
            ch.station_id = None;
        }
    });
    assert_eq!(
        ctx.dispatch_rpc(&mut gm_undocked, "raffleMgr", None, "QA_SeedRaffles", &[], &kw, None)
            .await
            .unwrap_err()
            .message,
        "CharacterNotDocked"
    );
    ctx.db.with_mut_snapshot(|s| {
        if let Some(ch) = s.characters.get_mut(&90_000_001) {
            ch.station_id = Some(60_003_760);
        }
    });
    let seeded = ctx
        .dispatch_rpc(
            &mut gm,
            "raffleMgr",
            None,
            "QA_SeedRaffles",
            &[PyRep::Integer(2), PyRep::Integer(587)],
            &kw,
            None,
        )
        .await
        .expect("QA_SeedRaffles");
    assert!(matches!(seeded, PyRep::List(ref l) if l.len() == 2));

    let raffle_svc = ["raffle", "Mgr"].concat();
    assert_eq!(
        ctx.dispatch_rpc(&mut player, &raffle_svc, None, "character_Seeding", &[], &kw, None)
            .await
            .unwrap_err()
            .message,
        "NotAuthorized"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut gm,
            &raffle_svc,
            None,
            "character_Seeding",
            &[PyRep::Integer(90_000_001), PyRep::Integer(0)],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .message,
        "InvalidArguments"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut gm,
            &raffle_svc,
            None,
            "character_Seeding",
            &[PyRep::Integer(90_000_001), PyRep::Integer(1), PyRep::Integer(999_999_999)],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .message,
        "InvalidTypeID"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut gm,
            &raffle_svc,
            None,
            "character_Seeding",
            &[PyRep::Integer(90_000_001), PyRep::Integer(1), PyRep::Integer(587), PyRep::Integer(7)],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .message,
        "InvalidTicketCount"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut gm,
            &raffle_svc,
            None,
            "character_Seeding",
            &[
                PyRep::Integer(90_000_001),
                PyRep::Integer(1),
                PyRep::Integer(587),
                PyRep::Integer(16),
                PyRep::Real(-10.0),
            ],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .message,
        "InvalidTicketPrice"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut gm,
            &raffle_svc,
            None,
            "character_Seeding",
            &[PyRep::Integer(999_888_777), PyRep::Integer(1)],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .message,
        "CharacterNotFound"
    );
    let seeded_char = ctx
        .dispatch_rpc(
            &mut gm,
            &raffle_svc,
            None,
            "character_Seeding",
            &[
                PyRep::Integer(90_000_001),
                PyRep::Integer(2),
                PyRep::Integer(587),
                PyRep::Integer(16),
                PyRep::Real(5_000.0),
            ],
            &kw,
            None,
        )
        .await
        .expect("character_Seeding");
    assert!(matches!(seeded_char, PyRep::List(ref l) if l.len() == 2));
    let after_calls = ctx
        .cluster_state
        .read()
        .unwrap()
        .calls_received
        .get("raffleMgr")
        .copied()
        .unwrap_or(0);
    assert_eq!(after_calls, before_calls + 9);
}

#[tokio::test]
async fn compute_required_hypercores_and_multi_sell_tombstones() {
    use crate::services::hypernet_raffle_ops::compute_required_hypercores;
    use crate::services::market_contracts::{JITA_STATION_ID, THE_FORGE_REGION_ID};

    for (val, tickets, exp) in [
        (1.0, 8, 1),
        (6_999_999.0, 16, 1),
        (7_000_000.0, 48, 1),
        (13_999_999.0, 512, 1),
        (14_000_000.0, 8, 2),
        (20_999_999.0, 16, 2),
        (21_000_000.0, 48, 3),
    ] {
        assert_eq!(compute_required_hypercores(val, tickets).unwrap(), exp);
    }
    for bad_tickets in [0_u32, 1, 7, 9, 32, 513] {
        assert_eq!(
            compute_required_hypercores(14_000_000.0, bad_tickets).unwrap_err().code,
            "InvalidRaffleTicketCount"
        );
    }
    for bad_val in [0.0_f64, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            compute_required_hypercores(bad_val, 8).unwrap_err().code,
            "InvalidRafflePrice"
        );
    }

    const HYPERCORE_TYPE_ID: u32 = 52_568;
    let mut ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let station_id = JITA_STATION_ID;
    let (uid, corp_id) = ctx.db.with_snapshot(|s| {
        (s.characters[&char_id].user_id, s.characters[&char_id].corporation_id)
    });
    let low_price_tid = 900_787_u32;
    std::sync::Arc::make_mut(&mut ctx.sde).types.insert(
        low_price_tid,
        eve_sde::InvType {
            type_id: low_price_tid,
            group_id: 25,
            category_id: 6,
            name: "LowPriceRaffleShip".to_string(),
            mass: 1.0,
            volume: 1.0,
            capacity: 0.0,
            radius: 1.0,
            base_price: 1.0,
            published: true,
            portion_size: 1,
            market_group_id: None,
            race_id: None,
            faction_id: None,
            variation_parent_type_id: None,
            description_id: None,
            icon_id: None,
            graphic_id: None,
            sound_id: None,
            meta_group_id: None,
            meta_level: None,
            tech_level: None,
            default_effect_id: None,
            description: String::new(),
            effect_ids: vec![],
            default_attributes: HashMap::new(),
        },
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.market_history.clear();
        snap.market_orders.clear();
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(station_id);
            ch.structure_id = None;
            ch.solar_system_id = 30_000_142;
        }
    });
    let mut gm_sess = SessionState::new(7870);
    gm_sess.user_id = Some(uid);
    gm_sess.character_id = Some(char_id);
    gm_sess.corporation_id = Some(corp_id);
    gm_sess.station_id = Some(station_id);
    gm_sess.solar_system_id = Some(30_000_142);
    gm_sess.role = ServerContext::ROLE_GM_CANONICAL_MASK;
    let kw = HashMap::new();
    for (val, tickets, exp) in [
        (1_000.0, 8_i64, 1_i64),
        (6_999_999.0, 16, 1),
        (7_000_000.0, 48, 1),
        (13_999_999.0, 512, 1),
        (14_000_000.0, 8, 2),
        (20_999_999.0, 16, 2),
        (21_000_000.0, 48, 3),
    ] {
        let ticket_price = val / (tickets as f64);
        let seeded = ctx
            .dispatch_rpc(
                &mut gm_sess,
                "raffleMgr",
                None,
                "character_Seeding",
                &[
                    PyRep::Integer(char_id),
                    PyRep::Integer(1),
                    PyRep::Integer(i64::from(low_price_tid)),
                    PyRep::Integer(tickets),
                    PyRep::Real(ticket_price),
                ],
                &kw,
                None,
            )
            .await
            .expect("character_Seeding ok");
        let PyRep::List(entries) = seeded else {
            panic!("expected List from character_Seeding");
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].dict_get("hypercores_used"),
            Some(&PyRep::Integer(exp)),
            "val={val}, tickets={tickets} must require {exp} HyperCores"
        );
    }
    let mut player_sess = gm_sess.clone();
    player_sess.role = service_roles::ROLE_PLAYER_DEFAULT;
    for (idx, (val, tickets, exp)) in [
        (13_999_999.0, 512_i64, 1_i32),
        (14_000_000.0, 8, 2),
        (20_999_999.0, 16, 2),
        (21_000_000.0, 48, 3),
    ]
    .into_iter()
    .enumerate()
    {
        let item_id = 990_787_100 + idx as i64;
        let cores_id = 990_787_200 + idx as i64;
        let ticket_price = val / (tickets as f64);
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.retain(|_, it| !(it.owner_id == char_id && it.type_id == HYPERCORE_TYPE_ID));
            snap.items.insert(
                item_id,
                InventoryItemRecord {
                    item_id,
                    type_id: low_price_tid,
                    owner_id: char_id,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            if exp > 1 {
                snap.items.insert(
                    cores_id,
                    InventoryItemRecord {
                        item_id: cores_id,
                        type_id: HYPERCORE_TYPE_ID,
                        owner_id: char_id,
                        location_id: station_id,
                        flag: InventoryFlag::Hangar,
                        quantity: exp - 1,
                        singleton: false,
                        version: 1,
                        ..Default::default()
                    },
                );
            }
        });
        let short_err = ctx
            .dispatch_rpc(
                &mut player_sess,
                "raffleProxy",
                None,
                "CreateRaffle",
                &[PyRep::Integer(item_id), PyRep::Integer(tickets), PyRep::Real(ticket_price)],
                &kw,
                None,
            )
            .await
            .expect_err("CreateRaffle with exp - 1 HyperCores must fail");
        assert_eq!(short_err.code, "InsufficientHyperCores");

        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                cores_id,
                InventoryItemRecord {
                    item_id: cores_id,
                    type_id: HYPERCORE_TYPE_ID,
                    owner_id: char_id,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: exp,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        });
        let raffle_id = ctx
            .dispatch_rpc(
                &mut player_sess,
                "raffleProxy",
                None,
                "CreateRaffle",
                &[PyRep::Integer(item_id), PyRep::Integer(tickets), PyRep::Real(ticket_price)],
                &kw,
                None,
            )
            .await
            .expect("CreateRaffle with exact exp HyperCores ok");
        let raffle_kv = ctx
            .dispatch_rpc(
                &mut player_sess,
                "raffleProxy",
                None,
                "GetRaffle",
                &[raffle_id],
                &kw,
                None,
            )
            .await
            .expect("GetRaffle ok");
        assert_eq!(raffle_kv.dict_get("hypercores_used"), Some(&PyRep::Integer(i64::from(exp))));
    }
    for bad_tickets in [0_i64, 1, 7, 9, 32, 513] {
        let err = ctx
            .dispatch_rpc(
                &mut player_sess,
                "raffleProxy",
                None,
                "CreateRaffle",
                &[
                    PyRep::Integer(990_787_999),
                    PyRep::Integer(bad_tickets),
                    PyRep::Real(1_750_000.0),
                ],
                &kw,
                None,
            )
            .await
            .expect_err("invalid ticket_count must fail");
        assert_eq!(err.code, "InvalidRaffleTicketCount");
    }
    for bad_val in [0.0_f64, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let err = ctx
            .dispatch_rpc(
                &mut player_sess,
                "raffleProxy",
                None,
                "CreateRaffle",
                &[
                    PyRep::Integer(990_787_999),
                    PyRep::Integer(8),
                    PyRep::Real(bad_val),
                ],
                &kw,
                None,
            )
            .await
            .expect_err("invalid ticket price must fail");
        assert_eq!(err.code, "InvalidTicketPrice");
    }

    let (sell_stack_id, sell_single_id, sell_part_id) = ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(station_id);
            ch.solar_system_id = 30_000_142;
            ch.balance = IskCents::from_isk(10_000_000);
        }
        for (iid, tid, qty, sgl) in [
            (990_785_001_i64, 34_u32, 50_i32, false),
            (990_785_002, 587, 1, true),
            (990_785_003, 34, 20, false),
        ] {
            snap.items.insert(
                iid,
                InventoryItemRecord {
                    item_id: iid,
                    type_id: tid,
                    owner_id: char_id,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: qty,
                    singleton: sgl,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        (990_785_001_i64, 990_785_002_i64, 990_785_003_i64)
    });

    let sell_uid = ctx.db.with_snapshot(|s| s.characters[&char_id].user_id);
    ctx.db
        .acquire_online_lock(sell_uid, 7840, Some(char_id), false, ctx.now_unix())
        .expect("online lock for multi-sell");
    let mut sess = SessionState::new(7840);
    sess.user_id = Some(sell_uid);
    sess.character_id = Some(char_id);
    sess.station_id = Some(station_id);
    sess.solar_system_id = Some(30_000_142);
    sess.region_id = Some(THE_FORGE_REGION_ID);
    sess.live_notify_listener = true;
    let _ = ctx.drain_notifications_for_char(char_id);

    let mk_sell = |iid: i64, tid: i64, price: f64, qty: i64| {
        PyRep::keyval([
            ("itemID", PyRep::Integer(iid)),
            ("typeID", PyRep::Integer(tid)),
            ("price", PyRep::Real(price)),
            ("quantity", PyRep::Integer(qty)),
            ("stationID", PyRep::Integer(station_id)),
        ])
    };
    let assembled_err = ctx
        .dispatch_rpc(
            &mut sess,
            "marketProxy",
            None,
            "PlaceMultiSellOrder",
            &[PyRep::List(vec![mk_sell(sell_single_id, 587, 250_000.0, 1)]), PyRep::Bool(false), PyRep::Integer(14)],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(assembled_err.code, "RepackageBeforeSelling");

    let sell_entries = PyRep::List(vec![
        mk_sell(sell_stack_id, 34, 10.0, 50),
        mk_sell(sell_part_id, 34, 10.0, 8),
    ]);
    ctx.dispatch_rpc(
        &mut sess,
        "marketProxy",
        None,
        "PlaceMultiSellOrder",
        &[sell_entries, PyRep::Bool(false), PyRep::Integer(14)],
        &HashMap::new(),
        None,
    )
    .await
    .expect("PlaceMultiSellOrder ok");

    let sell_notifs = ctx.drain_notifications_for_char(char_id);
    let change_get = |rep: &PyRep, k: i64| -> Option<i64> {
        let PyRep::Dict(entries) = rep else {
            return None;
        };
        entries
            .iter()
            .find(|(dk, _)| dk.as_i64() == Some(k))
            .and_then(|(_, v)| v.as_i64())
    };
    let stack_del = sell_notifs
        .iter()
        .find(|n| n.event == "OnItemChange" && n.args[0].dbrow_get("itemID") == Some(&PyRep::Integer(sell_stack_id)))
        .unwrap_or_else(|| panic!("expected OnItemChange tombstone for {sell_stack_id}, got: {sell_notifs:?}"));
    assert_eq!(stack_del.args[0].dbrow_get("locationID"), Some(&PyRep::Integer(6)));
    assert_eq!(stack_del.args[0].dbrow_get("flagID"), Some(&PyRep::Integer(0)));
    assert_eq!(stack_del.args[0].dbrow_get("quantity"), Some(&PyRep::Integer(0)));
    assert_eq!(
        (
            change_get(&stack_del.args[1], 3),
            change_get(&stack_del.args[1], 4),
            change_get(&stack_del.args[1], 9),
            change_get(&stack_del.args[1], 10),
        ),
        (Some(station_id), Some(4), Some(50), None)
    );

    let part_upd = sell_notifs
        .iter()
        .find(|n| n.event == "OnItemChange" && n.args[0].dbrow_get("itemID") == Some(&PyRep::Integer(sell_part_id)))
        .unwrap_or_else(|| panic!("expected OnItemChange partial split for {sell_part_id}, got: {sell_notifs:?}"));
    assert_eq!(part_upd.args[0].dbrow_get("locationID"), Some(&PyRep::Integer(station_id)));
    assert_eq!(part_upd.args[0].dbrow_get("quantity"), Some(&PyRep::Integer(12)));
    assert_eq!(
        (change_get(&part_upd.args[1], 9), change_get(&part_upd.args[1], 3)),
        (Some(20), None)
    );
}

#[tokio::test]
async fn contract_proxy_finish_auction_and_rpc_args_guards() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let foreign_id = 90_000_002_i64;
    let st_id = 60_003_760_i64;
    let (open_auc_id, finished_auc_id) = (77_301_i64, 77_302_i64);
    ctx.db.with_mut_snapshot(|snap| {
        snap.contracts.insert(
            open_auc_id,
            ContractRecord {
                contract_id: open_auc_id,
                contract_type: "Auction".into(),
                status: "Outstanding".into(),
                issuer_id: foreign_id,
                start_station_id: st_id,
                end_station_id: st_id,
                expiration_unix: ctx.now_unix() + 86_400,
                ..Default::default()
            },
        );
        snap.contracts.insert(
            finished_auc_id,
            ContractRecord {
                contract_id: finished_auc_id,
                contract_type: "Auction".into(),
                status: "Finished".into(),
                issuer_id: char_id,
                start_station_id: st_id,
                end_station_id: st_id,
                ..Default::default()
            },
        );
    });
    let mut sess = SessionState::new(98_777);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.station_id = Some(st_id);
    sess.solar_system_id = Some(30_000_142);
    let kw = HashMap::new();

    const CODE_CONTRACT_OWNERSHIP: &str = "ContractOwnershipViolation";
    const CODE_INVALID_CONTRACT_STATE: &str = "InvalidContractState";

    let owner_err = ctx
        .dispatch_rpc(&mut sess, "contractProxy", None, "FinishAuction", &[PyRep::Integer(open_auc_id)], &kw, None)
        .await
        .expect_err("non-owner FinishAuction must fail");
    let (facts, _) = assert_rejected_wire_facts(
        "contractProxy",
        "FinishAuction",
        Some(char_id),
        &owner_err,
        CODE_CONTRACT_OWNERSHIP,
        UserErrorKey::AccessDenied,
    );
    assert_eq!(
        facts,
        RejectionFacts::OwnershipOrLocationViolation {
            item_id: open_auc_id,
            owner_id: Some(char_id),
            location_id: None,
            required_owner_id: Some(foreign_id),
            required_location_id: None,
        }
    );

    let state_err = ctx
        .dispatch_rpc(&mut sess, "contractProxy", None, "FinishAuction", &[PyRep::Integer(finished_auc_id)], &kw, None)
        .await
        .expect_err("finished FinishAuction must fail");
    let (facts, _) = assert_rejected_wire_facts(
        "contractProxy",
        "FinishAuction",
        Some(char_id),
        &state_err,
        CODE_INVALID_CONTRACT_STATE,
        UserErrorKey::ConContractNotOutstanding,
    );
    assert_eq!(
        facts,
        RejectionFacts::InvalidContractState {
            contract_id: finished_auc_id,
            expected_state: "Outstanding".into(),
            actual_state: "Finished".into(),
        }
    );

    let payload_missing_price = PyRep::Dict(vec![
        (PyRep::String("itemID".into()), PyRep::Integer(12345)),
        (PyRep::String("ticketCount".into()), PyRep::Integer(8)),
    ]);
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "raffleProxy", None, "CreateRaffle", &[payload_missing_price], &kw, None)
            .await
            .unwrap_err()
            .code,
        "InvalidArgument"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "raffleProxy", None, "CreateRaffle", &[PyRep::Integer(12345), PyRep::Real(f64::NAN), PyRep::Integer(8)], &kw, None)
            .await
            .unwrap_err()
            .code,
        "InvalidArgument"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "contractProxy", None, "AcceptContract", &[], &kw, None)
            .await
            .unwrap_err()
            .code,
        "InvalidArgument"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "contractProxy",
            None,
            "PlaceBid",
            &[PyRep::Integer(100), PyRep::Real(f64::NAN)],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "InvalidArgument"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "account", None, "GiveCash", &[PyRep::Integer(90_000_002), PyRep::Real(f64::INFINITY)], &kw, None)
            .await
            .unwrap_err()
            .code,
        "InvalidArgument"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "LPStoreMgr", None, "TakeOfferForCharacter", &[], &kw, None)
            .await
            .unwrap_err()
            .code,
        "InvalidArgument"
    );
}

#[tokio::test]
async fn issue_489_economy_corp_role_and_sag_guards() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let ceo_id = 95_500_099_i64;
    let corp_id = 98_500_489_i64;
    let jita_station_id = 60_003_760_i64;
    let now_unix = ctx.now_unix();
    let bill_id = ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
            ch.station_id = Some(jita_station_id);
            ch.balance = IskCents::from_isk(100_000_000);
        }
        let mut corp = CorporationRecord::new(corp_id, "Audit489Corp", "A489", ceo_id);
        corp.members = HashSet::from([char_id, ceo_id]);
        corp.set_division_balance(1, IskCents::from_isk(500_000_000));
        corp.credit_division(2, IskCents::from_isk(500_000_000));
        corp.member_roles.insert(
            char_id,
            corp_roles::ROLE_JUNIOR_ACCOUNTANT
                | corp_roles::ROLE_ACCOUNT_CAN_TAKE[0]
                | corp_roles::ROLE_ACCOUNT_CAN_TAKE[1]
                | corp_roles::ROLE_HANGAR_CAN_TAKE[0]
                | corp_roles::ROLE_DELIVERIES_HANGAR_TAKE,
        );
        snap.corporations.insert(corp_id, corp);
        snap.items.insert(
            980_101,
            InventoryItemRecord {
                item_id: 980_101,
                type_id: 34,
                owner_id: corp_id,
                location_id: jita_station_id,
                flag: InventoryFlag::Deliveries,
                quantity: 50,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            980_103,
            InventoryItemRecord {
                item_id: 980_103,
                type_id: 34,
                owner_id: corp_id,
                location_id: jita_station_id,
                flag: InventoryFlag::CorpSAG1,
                quantity: 100,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.market_orders.insert(
            980_201,
            MarketOrderRecord {
                order_id: 980_201,
                owner_id: corp_id,
                station_id: jita_station_id,
                region_id: 10_000_002,
                type_id: 34,
                is_bid: true,
                price: IskCents::from_isk(50),
                vol_entered: 10,
                vol_remaining: 10,
                min_volume: 1,
                is_npc: false,
                escrow: IskCents::from_isk(500),
            },
        );
        save_market_order_meta(
            snap,
            980_201,
            MarketOrderMeta {
                range: -1,
                duration: 90,
                issue_unix: now_unix,
                order_state: None,
                account_key: Some(1001),
                final_vol_remaining: None,
                closed_unix: None,
            },
        );
        snap.next_entity_id += 1;
        let id = snap.next_entity_id;
        let rec = CorpBillRecord {
            bill_id: id,
            bill_type_id: 2,
            debtor_id: corp_id,
            creditor_id: 1_000_035,
            amount_cents: IskCents::from_isk(10_000).0,
            due_unix: now_unix + 86_400,
            interest: 0.0,
            external_id: 0,
            external_id2: 0,
            paid: false,
            paid_by_division: None,
        };
        let nid = bill_note_id(id);
        snap.owner_notes.insert(
            nid,
            OwnerNoteRecord {
                note_id: nid,
                character_id: -71,
                item_id: id,
                label: format!("bill:{id}"),
                note: serde_json::to_string(&rec).unwrap(),
                timestamp_unix: now_unix,
            },
        );
        id
    });

    let mut sess = SessionState::new(9801);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(corp_id);
    sess.station_id = Some(jita_station_id);
    sess.solar_system_id = Some(30_000_142);
    sess.region_id = Some(10_000_002);
    sess.role = service_roles::ROLE_PLAYER;
    let kw = HashMap::new();

    let sell_entry = |item_id: i64, type_id: u32, qty: i64| -> PyRep {
        PyRep::Dict(vec![
            (PyRep::String("itemID".into()), PyRep::Integer(item_id)),
            (PyRep::String("typeID".into()), PyRep::Integer(i64::from(type_id))),
            (PyRep::String("quantity".into()), PyRep::Integer(qty)),
            (PyRep::String("price".into()), PyRep::Real(100.0)),
            (PyRep::String("stationID".into()), PyRep::Integer(jita_station_id)),
            (PyRep::String("duration".into()), PyRep::Integer(90)),
        ])
    };
    let buy_args = [
        PyRep::Integer(jita_station_id),
        PyRep::Integer(34),
        PyRep::Real(50.0),
        PyRep::Integer(10),
        PyRep::Integer(-1),
        PyRep::Integer(1),
        PyRep::Integer(90),
        PyRep::Bool(true),
        PyRep::Integer(1001),
    ];
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "marketProxy", None, "PlaceBuyOrder", &buy_args, &kw, None)
            .await
            .unwrap_err()
            .code,
        "CrpAccessDenied"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "marketProxy",
            None,
            "PlaceMultiSellOrder",
            &[
                PyRep::List(vec![sell_entry(980_101, 34, 10)]),
                PyRep::Bool(true),
                PyRep::Integer(90),
                PyRep::Real(0.0),
                PyRep::Integer(1001),
            ],
            &kw,
            None,
        )
        .await
        .expect_err("JuniorAccountant cannot place corp sell order")
        .code,
        "CrpAccessDenied"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "marketProxy",
            None,
            "ModifyCharOrder",
            &[
                PyRep::Integer(980_201),
                PyRep::Real(55.0),
                PyRep::Integer(10),
                PyRep::Real(50.0),
                PyRep::Integer(10),
                PyRep::Integer(90),
                PyRep::Integer(1001),
            ],
            &kw,
            None,
        )
        .await
        .expect_err("JuniorAccountant cannot modify corp order")
        .code,
        "CorpRoleRequired"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "marketProxy",
            None,
            "CancelCharOrder",
            &[PyRep::Integer(980_201)],
            &kw,
            None,
        )
        .await
        .expect_err("JuniorAccountant cannot cancel corp order")
        .code,
        "CrpAccessDenied"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "billMgr", None, "PayCorporationBill", &[PyRep::Integer(bill_id), PyRep::Integer(1001)], &kw, None)
            .await
            .unwrap_err()
            .code,
        "CorpRoleRequired"
    );
    let autopay_args = [PyRep::Dict(vec![(
        PyRep::Integer(corp_id),
        PyRep::Dict(vec![
            (PyRep::Integer(2), PyRep::Bool(true)),
            (PyRep::String("divisionID".into()), PyRep::Integer(1001)),
        ]),
    )])];
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "billMgr", None, "SendAutomaticPaySettings", &autopay_args, &kw, None)
            .await
            .expect_err("JuniorAccountant cannot update corp autopay")
            .code,
        "CorpRoleRequired"
    );

    // 2. ROLE_TRADER + division 1001 take role succeeds on corp market orders, fails on bill payment.
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.get_mut(&corp_id).unwrap().member_roles.insert(
            char_id,
            corp_roles::ROLE_TRADER
                | corp_roles::ROLE_ACCOUNT_CAN_TAKE[0]
                | corp_roles::ROLE_ACCOUNT_CAN_TAKE[1]
                | corp_roles::ROLE_HANGAR_CAN_TAKE[0]
                | corp_roles::ROLE_DELIVERIES_HANGAR_TAKE,
        );
    });
    assert!(
        ctx.dispatch_rpc(&mut sess, "marketProxy", None, "PlaceBuyOrder", &buy_args, &kw, None)
            .await
            .is_ok()
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "billMgr", None, "PayCorporationBill", &[PyRep::Integer(bill_id), PyRep::Integer(1001)], &kw, None)
            .await
            .expect_err("Trader without Accountant cannot pay corp bill")
            .code,
        "CorpRoleRequired"
    );

    let ok = ctx
        .dispatch_rpc(
            &mut sess,
            "marketProxy",
            None,
            "PlaceMultiSellOrder",
            &[
                PyRep::List(vec![sell_entry(980_103, 34, 15)]),
                PyRep::Bool(true),
                PyRep::Integer(90),
                PyRep::Real(0.0),
                PyRep::Integer(1000),
            ],
            &kw,
            None,
        )
        .await
        .expect("permitted CorpSAG1 item must sell");
    let oid = ok.dict_get("orderID").and_then(PyRep::as_i64).unwrap();
    let (ord_rec, snap_clone) = ctx.db.with_snapshot(|s| (s.market_orders[&oid].clone(), s.clone()));
    assert_eq!(load_market_order_meta(&snap_clone, &ord_rec, 0).account_key, Some(1000));

    // 3. ROLE_ACCOUNTANT + division 1001 take role succeeds on bill 1001, wrong division 1002 fails.
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.get_mut(&corp_id).unwrap().member_roles.insert(
            char_id,
            corp_roles::ROLE_ACCOUNTANT | corp_roles::ROLE_ACCOUNT_CAN_TAKE[1],
        );
    });
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "billMgr", None, "PayCorporationBill", &[PyRep::Integer(bill_id), PyRep::Integer(1002)], &kw, None)
            .await
            .expect_err("Accountant missing division 1002 take role must be denied")
            .code,
        "CorpRoleRequired"
    );
    assert!(
        ctx.dispatch_rpc(&mut sess, "billMgr", None, "PayCorporationBill", &[PyRep::Integer(bill_id), PyRep::Integer(1001)], &kw, None)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn issue_489_place_multi_sell_order_restricts_corp_flags_and_hangar_take_roles() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let ceo_id = 95_500_098_i64;
    let corp_id = 98_500_490_i64;
    let jita_station_id = 60_003_760_i64;
    let kw = HashMap::new();

    let mk_item = |item_id: i64, type_id: u32, flag: InventoryFlag, quantity: i32| InventoryItemRecord {
        item_id,
        type_id,
        owner_id: corp_id,
        location_id: jita_station_id,
        flag,
        quantity,
        singleton: quantity == 1
            && !matches!(
                flag,
                InventoryFlag::Deliveries
                    | InventoryFlag::CorpSAG1
                    | InventoryFlag::CorpSAG2
                    | InventoryFlag::Impounded
                    | InventoryFlag::Locked
            ),
        version: 1,
        ..Default::default()
    };
    let sell_entry = |item_id: i64, type_id: u32, qty: i64| {
        PyRep::Dict(vec![
            (PyRep::String("itemID".into()), PyRep::Integer(item_id)),
            (PyRep::String("typeID".into()), PyRep::Integer(i64::from(type_id))),
            (PyRep::String("quantity".into()), PyRep::Integer(qty)),
            (PyRep::String("price".into()), PyRep::Real(100.0)),
            (PyRep::String("stationID".into()), PyRep::Integer(jita_station_id)),
            (PyRep::String("duration".into()), PyRep::Integer(90)),
        ])
    };

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
            ch.station_id = Some(jita_station_id);
        }
        let mut corp = CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.name = "FlagAuditCorp".into();
        corp.ticker = "F489".into();
        corp.ceo_id = ceo_id;
        corp.members = HashSet::from([char_id, ceo_id]);
        corp.set_division_balance(1, IskCents::from_isk(100_000_000));
        // Trader with CorpSAG1 take only — missing CorpSAG2 take and Deliveries take.
        corp.member_roles.insert(
            char_id,
            corp_roles::ROLE_TRADER
                | corp_roles::ROLE_ACCOUNT_CAN_TAKE[0]
                | corp_roles::ROLE_HANGAR_CAN_TAKE[0],
        );
        snap.corporations.insert(corp_id, corp);
        snap.items.insert(981_001, mk_item(981_001, 34, InventoryFlag::Impounded, 100));
        snap.items.insert(981_002, mk_item(981_002, 34, InventoryFlag::Locked, 100));
        snap.items.insert(981_003, mk_item(981_003, 60, InventoryFlag::Deliveries, 100));
        snap.items.insert(981_004, mk_item(981_004, 34, InventoryFlag::CorpSAG2, 100));
        snap.items.insert(981_005, mk_item(981_005, 34, InventoryFlag::Deliveries, 100));
        snap.items.insert(981_006, mk_item(981_006, 34, InventoryFlag::CorpSAG1, 100));
    });

    let mut sess = SessionState::new(9802);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(corp_id);
    sess.station_id = Some(jita_station_id);
    sess.solar_system_id = Some(30_000_142);
    sess.region_id = Some(10_000_002);
    sess.role = service_roles::ROLE_PLAYER;

    // Impounded (145), Locked (63), Asset Safety (type 60), unpermitted CorpSAG2, and unpermitted Deliveries must all fail.
    let initial_orders = ctx.db.with_snapshot(|s| s.market_orders.len());
    for bad_item in [981_001_i64, 981_002, 981_003, 981_004, 981_005] {
        let res = ctx
            .dispatch_rpc(
                &mut sess,
                "marketProxy",
                None,
                "PlaceMultiSellOrder",
                &[
                    PyRep::List(vec![sell_entry(
                        bad_item,
                        if bad_item == 981_003 { 60 } else { 34 },
                        10,
                    )]),
                    PyRep::Bool(true),
                    PyRep::Integer(90),
                    PyRep::Real(0.0),
                    PyRep::Integer(1000),
                ],
                &kw,
                None,
            )
            .await;
        let current_orders = ctx.db.with_snapshot(|s| s.market_orders.len());
        assert!(
            res.is_err() && current_orders == initial_orders,
            "item {bad_item} must not be sellable by unauthorized member: {res:?}"
        );
    }

    // Permitted CorpSAG1 succeeds immediately.
    let ok = ctx
        .dispatch_rpc(
            &mut sess,
            "marketProxy",
            None,
            "PlaceMultiSellOrder",
            &[
                PyRep::List(vec![sell_entry(981_006, 34, 15)]),
                PyRep::Bool(true),
                PyRep::Integer(90),
                PyRep::Real(0.0),
                PyRep::Integer(1000),
            ],
            &kw,
            None,
        )
        .await
        .expect("permitted CorpSAG1 item must sell");
    let oid = ok.dict_get("orderID").and_then(PyRep::as_i64).unwrap();
    let (ord_rec, snap_clone) = ctx.db.with_snapshot(|s| (s.market_orders[&oid].clone(), s.clone()));
    assert_eq!(load_market_order_meta(&snap_clone, &ord_rec, 0).account_key, Some(1000));
}

#[tokio::test]
async fn contracts_delete_multiple_edges() {
    let ctx = test_ctx();
    let (issuer_id, line_id, victim_id) = (90_000_001_i64, 90_000_002_i64, 90_000_003_i64);
    let corp_id = 98_000_001_i64;
    let station_id = 60_003_760_i64;
    let _ = ctx.db.acquire_online_lock(1, 501, Some(issuer_id), true, 10_000);
    let (cid_corp, cid_personal, cid_expired, corp_item, escrow_item, victim_item) = ctx.db.with_mut_snapshot(|snap| {
        let mut corp = CorporationRecord::new(corp_id, "Test", "TST", 90_000_009);
        corp.members.insert(issuer_id);
        corp.members.insert(line_id);
        corp.member_roles.insert(issuer_id, corp_roles::ROLE_CONTRACT_MANAGER);
        corp.member_roles.insert(line_id, 0);
        snap.corporations.insert(corp_id, corp);
        for ch_id in [issuer_id, line_id] {
            if let Some(ch) = snap.characters.get_mut(&ch_id) {
                ch.corporation_id = corp_id;
            }
        }
        let corp_item = 88_100_001_i64;
        snap.items.insert(corp_item, InventoryItemRecord { item_id: corp_item, type_id: 587, owner_id: corp_id, location_id: 77_100_001, flag: InventoryFlag::Locked, quantity: 1, singleton: true, version: 1, ..Default::default() });
        let escrow_item = 88_100_002_i64;
        snap.items.insert(escrow_item, InventoryItemRecord { item_id: escrow_item, type_id: 34, owner_id: issuer_id, location_id: station_id, flag: InventoryFlag::Locked, quantity: 50, version: 1, ..Default::default() });
        let victim_item = 88_100_003_i64;
        snap.items.insert(victim_item, InventoryItemRecord { item_id: victim_item, type_id: 587, owner_id: victim_id, location_id: station_id, flag: InventoryFlag::Hangar, quantity: 1, singleton: true, version: 1, ..Default::default() });

        let cid_corp = 77_100_001_i64;
        snap.contracts.insert(cid_corp, ContractRecord { contract_id: cid_corp, issuer_id: line_id, issuer_corp_id: corp_id, for_corp: true, contract_type: "ItemExchange".into(), status: "Outstanding".into(), start_station_id: station_id, end_station_id: station_id, item_ids: vec![corp_item], ..Default::default() });
        let cid_personal = 77_100_002_i64;
        snap.contracts.insert(cid_personal, ContractRecord { contract_id: cid_personal, issuer_id, issuer_corp_id: corp_id, for_corp: false, contract_type: "ItemExchange".into(), status: "Outstanding".into(), start_station_id: station_id, end_station_id: station_id, item_ids: vec![escrow_item, victim_item], ..Default::default() });
        let cid_expired = 77_100_003_i64;
        snap.contracts.insert(cid_expired, ContractRecord { contract_id: cid_expired, issuer_id, issuer_corp_id: corp_id, for_corp: false, contract_type: "ItemExchange".into(), status: "Expired".into(), start_station_id: station_id, end_station_id: station_id, item_ids: vec![victim_item], ..Default::default() });
        (cid_corp, cid_personal, cid_expired, corp_item, escrow_item, victim_item)
    });

    let kw = HashMap::new();
    let mut line_sess = SessionState::new(501);
    line_sess.user_id = Some(2);
    line_sess.character_id = Some(line_id);
    line_sess.corporation_id = Some(corp_id);
    line_sess.station_id = Some(station_id);
    line_sess.solar_system_id = Some(30_000_142);

    let r1 = ctx
        .dispatch_rpc(&mut line_sess, "contractProxy", None, "DeleteMultipleContracts", &[PyRep::List(vec![PyRep::Integer(cid_corp)])], &kw, None)
        .await
        .unwrap();
    let PyRep::Tuple(parts) = r1 else {
        panic!("expected Tuple from DeleteMultipleContracts (line member), got {r1:?}");
    };
    assert_eq!(parts[0].row_count(), Some(0));
    assert_eq!(parts[1].row_count(), Some(1));

    let mut mgr_sess = line_sess.clone();
    mgr_sess.user_id = Some(1);
    mgr_sess.character_id = Some(issuer_id);
    mgr_sess.corp_role = corp_roles::ROLE_CONTRACT_MANAGER;
    let r2 = ctx
        .dispatch_rpc(
            &mut mgr_sess,
            "contractProxy",
            None,
            "DeleteMultipleContracts",
            &[PyRep::List(vec![
                PyRep::Integer(cid_corp),
                PyRep::Integer(cid_personal),
                PyRep::Integer(cid_expired),
            ])],
            &kw,
            None,
        )
        .await
        .unwrap();
    let PyRep::Tuple(parts) = r2 else {
        panic!("expected Tuple from DeleteMultipleContracts (contract manager), got {r2:?}");
    };
    assert_eq!(parts[0].row_count(), Some(2));
    assert_eq!(parts[1].row_count(), Some(1));

    ctx.db.with_snapshot(|snap| {
        let ci = &snap.items[&corp_item];
        assert_eq!(ci.owner_id, corp_id);
        assert_eq!(ci.location_id, station_id);
        assert_eq!(ci.flag, InventoryFlag::CorpDeliveries);
        assert!(ci.version > 1);

        let ei = &snap.items[&escrow_item];
        assert_eq!(ei.owner_id, issuer_id);
        assert_eq!(ei.flag, InventoryFlag::Hangar);
        assert!(ei.version > 1);

        let vi = &snap.items[&victim_item];
        assert_eq!(vi.owner_id, victim_id);
        assert_eq!(vi.location_id, station_id);
        assert_eq!(vi.flag, InventoryFlag::Hangar);
    });
    assert!(
        ctx.drain_notifications_for_char(issuer_id)
            .iter()
            .any(|n| n.event == "OnItemChange"),
        "DeleteMultipleContracts must emit OnItemChange for issuer"
    );
}

#[tokio::test]
async fn contracts_and_market_order_search_plex_margin_and_expiry_edges() {
    let ctx = test_ctx();
    let issuer_id = 90_000_201_i64;
    let bidder_id = 90_000_202_i64;
    let corp_id = 98_000_201_i64;
    let station_id = 60_003_760_i64;
    let region_id = 10_000_002_u32;

    let make_session = |user_id: i64, char_id: i64, sys_id: u32, ship_id: i64| -> SessionState {
        let mut sess = SessionState::new(user_id as u64);
        sess.user_id = Some(user_id as u64);
        sess.role = service_roles::ROLE_PLAYER;
        sess.character_id = Some(char_id);
        sess.solar_system_id = Some(sys_id);
        sess.ship_id = Some(ship_id);
        sess
    };

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(mut c) = snap.characters.values().next().cloned() {
            c.character_id = issuer_id;
            c.corporation_id = corp_id;
            c.balance = IskCents::from_isk(1_000_000_000);
            snap.characters.insert(issuer_id, c.clone());
            c.character_id = bidder_id;
            c.corporation_id = corp_id;
            c.balance = IskCents::from_isk(1_000_000_000);
            snap.characters.insert(bidder_id, c);
        }
        snap.corporations.insert(corp_id, {
            let mut corp = CorporationRecord::default();
            corp.corporation_id = corp_id;
            corp.name = "Test Corp".into();
            corp.ticker = "TSTC".into();
            corp.ceo_id = issuer_id;
            corp.tax_rate = 0.05;
            corp.wallet_divisions =
                CorporationRecord::default_wallet_divisions(IskCents::from_isk(50_000_000));
            corp.set_division_balance(1, IskCents::from_isk(50_000_000));
            corp
        });
        snap.contracts.insert(
            55_001,
            ContractRecord {
                contract_id: 55_001,
                contract_type: "Auction".into(),
                status: "Outstanding".into(),
                availability: "Public".into(),
                issuer_id,
                issuer_corp_id: corp_id,
                assignee_id: 0,
                start_station_id: station_id,
                end_station_id: station_id,
                price: IskCents::from_isk(5_000_000),
                reward: IskCents(0),
                collateral: IskCents(0),
                buyout: IskCents::from_isk(20_000_000),
                expiration_unix: ctx.now_unix() + 86_400,
                current_bid: IskCents::from_isk(6_000_000),
                current_bidder_id: Some(bidder_id),
                bid_history: vec![(bidder_id, IskCents::from_isk(6_000_000), ctx.now_unix())],
                item_ids: vec![],
                requested_items: vec![(34, 100)],
                title: "Tritanium Lot".into(),
                for_corp: true,
                ..Default::default()
            },
        );
        snap.contracts.insert(
            55_002,
            ContractRecord {
                contract_id: 55_002,
                contract_type: "Courier".into(),
                status: "Expired".into(),
                availability: "Public".into(),
                issuer_id,
                issuer_corp_id: corp_id,
                start_station_id: station_id,
                end_station_id: station_id,
                expiration_unix: 100,
                ..Default::default()
            },
        );
    });

    let mut iss_sess = make_session(201, issuer_id, 30_000_142, 88_400_001);
    iss_sess.corporation_id = Some(corp_id);
    iss_sess.station_id = Some(station_id);
    let mut bid_sess = make_session(202, bidder_id, 30_000_142, 88_400_002);
    bid_sess.corporation_id = Some(corp_id);
    bid_sess.corp_role = 0;

    let mut search_kw = HashMap::new();
    search_kw.insert("regionID".into(), PyRep::Integer(i64::from(region_id)));
    search_kw.insert("itemTypeID".into(), PyRep::Integer(34));
    search_kw.insert("minPrice".into(), PyRep::Real(1_000_000.0));
    search_kw.insert("maxPrice".into(), PyRep::Real(10_000_000.0));
    search_kw.insert("stationID".into(), PyRep::Integer(station_id));
    let empty_kw = HashMap::new();
    let found = ctx
        .dispatch_rpc(
            &mut bid_sess,
            "contractProxy",
            None,
            "SearchContracts",
            &[PyRep::String("Auction".into())],
            &search_kw,
            None,
        )
        .await
        .unwrap();
    let Some(PyRep::List(rows)) = found.dict_get("contracts") else {
        panic!("expected SearchContracts KeyVal with contracts list");
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(found.dict_get("numFound"), Some(&PyRep::Integer(1)));

    // GetMyCurrentContractList (forCorp + forbidden foreign owner) & GetMyExpiredContractList
    let mut corp_kw = HashMap::new();
    corp_kw.insert("forCorp".into(), PyRep::Bool(true));
    assert!(
        ctx.dispatch_rpc(
            &mut iss_sess,
            "contractProxy",
            None,
            "GetMyCurrentContractList",
            &[],
            &corp_kw,
            None,
        )
        .await
        .is_ok()
    );
    assert!(
        ctx.dispatch_rpc(
            &mut iss_sess,
            "contractProxy",
            None,
            "GetMyCurrentContractList",
            &[PyRep::Integer(99_999_999)],
            &empty_kw,
            None,
        )
        .await
        .is_err()
    );
    assert!(
        ctx.dispatch_rpc(
            &mut iss_sess,
            "contractProxy",
            None,
            "GetMyExpiredContractList",
            &[],
            &empty_kw,
            None,
        )
        .await
        .is_ok()
    );

    // GetMyBids (personal + corp role check)
    assert!(
        ctx.dispatch_rpc(
            &mut bid_sess,
            "contractProxy",
            None,
            "GetMyBids",
            &[PyRep::Bool(false)],
            &empty_kw,
            None,
        )
        .await
        .is_ok()
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut bid_sess,
            "contractProxy",
            None,
            "GetMyBids",
            &[PyRep::Integer(corp_id)],
            &empty_kw,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "CorpRoleDenied"
    );

    // GM_ExpireContract requires GM role (both central RpcCallerClass::Gm gate and DB account check)
    for role in [service_roles::ROLE_PLAYER, service_roles::ROLE_QA] {
        iss_sess.role = role;
        assert_eq!(
            ctx.dispatch_rpc(
                &mut iss_sess,
                "contractProxy",
                None,
                "GM_ExpireContract",
                &[PyRep::Integer(55_001)],
                &empty_kw,
                None,
            )
            .await
            .unwrap_err()
            .code,
            "InsufficientRole"
        );
    }
    iss_sess.role = service_roles::ROLE_GM_MASK;
    assert_eq!(
        ctx.dispatch_rpc(
            &mut iss_sess,
            "contractProxy",
            None,
            "GM_ExpireContract",
            &[PyRep::Integer(55_001)],
            &empty_kw,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "GMRoleRequired"
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.accounts.insert(
            "gm_acct".into(),
            eve_db::AccountRecord {
                user_id: 201,
                username: "gm_acct".into(),
                password_token: String::new(),
                role: eve_db::service_roles::ROLE_GM_MASK,
                banned_until_unix: None,
                ban_reason: None,
            },
        );
    });
    assert!(
        ctx.dispatch_rpc(
            &mut iss_sess,
            "contractProxy",
            None,
            "GM_ExpireContract",
            &[PyRep::Integer(55_001)],
            &empty_kw,
            None,
        )
        .await
        .is_ok()
    );

    // marketProxy: StartupCheck, GetSystemAsks, GetHistoryForManyTypeIDs, PLEX sell vs insolvent margin buy
    let mut mkt_sess = iss_sess.clone();
    mkt_sess.region_id = Some(region_id);
    assert!(
        ctx.dispatch_rpc(
            &mut mkt_sess,
            "marketProxy",
            None,
            "StartupCheck",
            &[],
            &empty_kw,
            None,
        )
        .await
        .is_ok()
    );
    assert!(
        ctx.dispatch_rpc(
            &mut mkt_sess,
            "marketProxy",
            None,
            "GetSystemAsks",
            &[PyRep::Integer(30_000_142)],
            &empty_kw,
            None,
        )
        .await
        .is_ok()
    );
    assert!(
        ctx.dispatch_rpc(
            &mut mkt_sess,
            "marketProxy",
            None,
            "GetHistoryForManyTypeIDs",
            &[PyRep::List(vec![PyRep::Integer(34)])],
            &empty_kw,
            None,
        )
        .await
        .is_ok()
    );

    // Resting insolvent margin PLEX buy order owned by corp + PLEX sell order matching it -> cancels insolvent bid cleanly & covers remaining qty on market
    ctx.db.with_mut_snapshot(|snap| {
        snap.next_entity_id += 1;
        let bid_oid = snap.next_entity_id;
        snap.market_orders.insert(
            bid_oid,
            MarketOrderRecord {
                order_id: bid_oid,
                owner_id: corp_id,
                station_id,
                region_id,
                type_id: 44_992,
                is_bid: true,
                price: IskCents::from_isk(1_000_000_000),
                vol_entered: 10,
                vol_remaining: 10,
                min_volume: 1,
                is_npc: false,
                escrow: IskCents::from_isk(100),
            },
        );
        let _ = snap.adjust_plex_vault(issuer_id, 50);
    });
    let res_plex = ctx
        .dispatch_rpc(
            &mut mkt_sess,
            "marketProxy",
            None,
            "PlaceMultiSellOrder",
            &[PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(44_992),
                PyRep::Integer(station_id),
                PyRep::Integer(5),
                PyRep::Real(1_000_000.0),
                PyRep::Integer(1),
            ])])],
            &empty_kw,
            None,
        )
        .await;
    assert_ne!(
        res_plex.as_ref().err().map(|e| e.code.as_str()),
        Some("UnimplementedRPC") // rpc-lint: allow MachoNet error code assertion
    );
}

#[tokio::test]
async fn industry_research_copy_and_t2_invention_rolls() {
    let ctx = test_ctx();
    ctx.set_clock(std::sync::Arc::new(eve_db::VirtualServerClock::with_fixed_base(1_800_000_000)));
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.balance.0 += 10_000_000_00;
        }
        // Seed T2 Invention datacores (Datacore - Mechanical Engineering 20424,
        // Datacore - Minmatar Starship Engineering 20172) as in `fixtures::seed_test_expansion_assets`.
        for (item_id, type_id) in [(100_000_020_i64, 20_424_u32), (100_000_028, 20_172)] {
            snap.items.insert(
                item_id,
                InventoryItemRecord {
                    item_id,
                    type_id,
                    owner_id: 90_000_001,
                    location_id: 60_003_760,
                    flag: InventoryFlag::Hangar,
                    quantity: 10,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        let char_skills = snap.skills.entry(90_000_001).or_default();
        for (skill_id, level, sp) in [
            (3388, 4, 45_255.0),
            (11445, 4, 226_275.0),
            (11448, 4, 226_275.0),
            (11452, 4, 226_275.0),
            (21791, 4, 226_275.0),
            (24242, 4, 45_255.0),
            (33399, 4, 90_510.0),
            (33407, 4, 90_510.0),
        ] {
            char_skills.insert(
                skill_id,
                eve_db::TrainedSkillRecord {
                    type_id: skill_id,
                    level,
                    skill_points: sp,
                },
            );
        }
    });
    let mut session = seed_pilot(&ctx, 90_000_001, 1, 100_000_001, 587, 30_000_142, Some(60_003_760));

    // Research ME (activity 4, 10 runs) and TE (activity 3, 10 runs) on Rifter BPO (100_000_007, type 691),
    // copy 2 BPCs (activity 5), and test both failed and successful T2 Invention (activity 8) rolls.
    for (act, runs) in [
        (4_i64, 10_i64),
        (3_i64, 10_i64),
        (5_i64, 1_i64),
        (5_i64, 1_i64),
    ] {
        let jr = ctx
            .dispatch_rpc(
                &mut session,
                "industryManager",
                None,
                "InstallJob",
                &[
                    PyRep::Integer(691),
                    PyRep::Integer(act),
                    PyRep::Integer(runs),
                ],
                &HashMap::new(),
                None,
            )
            .await
            .unwrap();
        let PyRep::KeyVal(jkv) = jr else {
            panic!("Expected job KeyVal");
        };
        let jid = jkv.get("jobID").unwrap().as_i64().unwrap();
        ctx.advance_virtual_clock(10_000_000);
        ctx.dispatch_rpc(
            &mut session,
            "industryManager",
            None,
            "CompleteJob",
            &[PyRep::Integer(jid)],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap();
    }

    // First T2 Invention job: premature completion rejection, then deterministic failed roll (override 0.95 >= inv_prob).
    let inv_job_1 = ctx
        .dispatch_rpc(
            &mut session,
            "industryManager",
            None,
            "InstallJob",
            &[PyRep::Integer(691), PyRep::Integer(8), PyRep::Integer(1)],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap();
    let PyRep::KeyVal(ijkv1) = inv_job_1 else {
        panic!("Expected invention job KeyVal");
    };
    let inv_job_id_1 = ijkv1.get("jobID").unwrap().as_i64().unwrap();
    ctx.advance_virtual_clock(7_200);
    let too_early_err = ctx
        .dispatch_rpc(
            &mut session,
            "industryManager",
            None,
            "CompleteJob",
            &[PyRep::Integer(inv_job_id_1)],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(too_early_err.code, "IndustryJobNotReady");
    assert!(
        !too_early_err
            .to_client_error_mapped("industryManager", "CompleteJob")
            .used_unmapped_custom_info_fallback
    );
    ctx.advance_virtual_clock(65_000);
    ctx.set_invention_roll_override(Some(0.95));
    let inv_failed_err = ctx
        .dispatch_rpc(
            &mut session,
            "industryManager",
            None,
            "CompleteJob",
            &[PyRep::Integer(inv_job_id_1)],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(inv_failed_err.code, "RamInventionJobFailed");
    assert_eq!(
        inv_failed_err.to_client_error("industryManager", "CompleteJob"),
        ClientError::user_with_args(
            UserErrorKey::RamInventionJobFailed,
            [(
                "info",
                UserErrorArg::Str(
                    "Invention roll failed to produce a tech II blueprint".to_owned(),
                ),
            )],
        )
    );

    // Second T2 Invention job: deterministic successful roll (override 0.10 < inv_prob) yields Wolf Blueprint (11372).
    let inv_job_2 = ctx
        .dispatch_rpc(
            &mut session,
            "industryManager",
            None,
            "InstallJob",
            &[PyRep::Integer(691), PyRep::Integer(8), PyRep::Integer(1)],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap();
    let PyRep::KeyVal(ijkv2) = inv_job_2 else {
        panic!("Expected invention job 2 KeyVal");
    };
    let inv_job_id_2 = ijkv2.get("jobID").unwrap().as_i64().unwrap();
    ctx.advance_virtual_clock(70_000);
    ctx.set_invention_roll_override(Some(0.10));
    let inv_done = ctx
        .dispatch_rpc(
            &mut session,
            "industryManager",
            None,
            "CompleteJob",
            &[PyRep::Integer(inv_job_id_2)],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap();
    ctx.set_invention_roll_override(None);
    let PyRep::KeyVal(idkv) = inv_done else {
        panic!("Expected invention completion KeyVal");
    };
    assert_eq!(
        idkv.get("productTypeID"),
        Some(&PyRep::Integer(11372)),
        "Invention of Rifter Blueprint (691) must yield Wolf Blueprint (11372)"
    );
}

#[tokio::test]
async fn economy_serverops_canonical_wire_and_corp_wallet_checks() {
    let registry =
        RpcRegistry::from_descriptors(&[crate::services::descriptors::economy::RPC_DESCRIPTOR]);
    for (svc, method) in [
        ("posMgr", "SetSessionCheck"),
        ("machoNet", "GetClusterGameStatisticsForClient"),
        ("pingService", "Ping"),
    ] {
        assert!(
            registry.lookup(svc, method).is_some(),
            "missing economy registry lookup for {svc}.{method}"
        );
    }
    for (svc, method) in [
        ("localizationServer", "UpdateLocalizationQAWrap"),
        ("localizationServer", "ReloadFSDPickle"),
    ] {
        let entry = registry
            .lookup(svc, method)
            .unwrap_or_else(|| panic!("missing economy registry lookup for {svc}.{method}"));
        assert_eq!(
            entry.caller,
            RpcCallerClass::Character,
            "{svc}.{method} exclusion must remain Character"
        );
    }

    let ctx = test_ctx();
    let mut sess = SessionState::new(98_401);
    sess.user_id = Some(1);
    sess.character_id = Some(90_000_001);
    sess.station_id = Some(60_003_760);
    sess.solar_system_id = Some(30_000_142);
    sess.role = ServerContext::ROLE_GM_CANONICAL_MASK;
    let kw = HashMap::new();

    assert!(matches!(
        ctx.dispatch_rpc(&mut sess, "pingService", None, "Ping", &[], &kw, None)
            .await,
        Ok(PyRep::Integer(_))
    ));
    assert!(matches!(
        ctx.dispatch_rpc(&mut sess, "posMgr", None, "SetSessionCheck", &[], &kw, None)
            .await,
        Ok(PyRep::Bool(true))
    ));

    let before_calls = ctx
        .cluster_state
        .read()
        .expect("cluster_state rwlock")
        .calls_received
        .get("machoNet")
        .copied()
        .unwrap_or(0);
    assert!(
        ctx.dispatch_rpc(
            &mut sess,
            "machoNet",
            None,
            "GetClusterGameStatisticsForClient",
            &[],
            &kw,
            None,
        )
        .await
        .is_ok()
    );
    let after_calls = ctx
        .cluster_state
        .read()
        .expect("cluster_state rwlock")
        .calls_received
        .get("machoNet")
        .copied()
        .unwrap_or(0);
    assert_eq!(after_calls, before_calls + 1);

    // Direct == Wire roundtrip for `posMgr.GetControlTowers` (moved from canonical_wire_regression_tests)
    let mut dir_sess = sess.clone();
    let dir_rep = ctx
        .dispatch_rpc(&mut dir_sess, "posMgr", None, "GetControlTowers", &[], &kw, None)
        .await
        .expect("direct posMgr.GetControlTowers");
    let mut wire_sess = sess.clone();
    wire_sess.session_id = 98_402;
    let mut wire = ClientWireSession::from_session(&ctx, wire_sess);
    let wire_out = wire
        .call_wire("posMgr", None, "GetControlTowers", &[], &kw)
        .await;
    assert!(
        wire_out.marshal_errors.is_empty(),
        "posMgr.GetControlTowers marshal_errors: {:?}",
        wire_out.marshal_errors
    );
    let wire_rep = wire_out
        .rpc_result
        .expect("wire posMgr.GetControlTowers");
    assert_eq!(dir_rep, wire_rep);

    // #938 + #837: `account.GetCashBalance(1)` returns corp wallet balance for authorized role
    // and denies unauthorized members even if `session.corp_role` is stale `u64::MAX`.
    let corp_id = 98_000_001_i64;
    let ceo_id = 90_000_001_i64;
    let member_id = 90_000_002_i64;
    eve_testkit::legal_fixture::seed_legal_corp_member(
        &ctx.db,
        ceo_id,
        corp_id,
        "Ewar Fit Corp",
        "EFIT",
        true,
        u64::MAX,
        None,
    );
    eve_testkit::legal_fixture::seed_legal_corp_member(
        &ctx.db,
        member_id,
        corp_id,
        "Ewar Fit Corp",
        "EFIT",
        false,
        0,
        None,
    );
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&ceo_id) {
            ch.balance = IskCents::from_isk(1_234);
        }
        if let Some(ch) = snap.characters.get_mut(&member_id) {
            ch.balance = IskCents::from_isk(5_678);
        }
        if let Some(corp) = snap.corporations.get_mut(&corp_id) {
            corp.set_division_balance(1, IskCents::from_isk(77_000_000));
            corp.set_division_balance(3, IskCents::from_isk(33_000_000));
            corp.member_roles.insert(member_id, 0);
        }
    });

    let mut ceo_sess = SessionState::default();
    ceo_sess.user_id = Some(1);
    ceo_sess.character_id = Some(ceo_id);
    ceo_sess.corporation_id = Some(corp_id);
    ceo_sess.corp_role = u64::MAX;

    let personal_bal = ctx
        .dispatch_rpc(
            &mut ceo_sess,
            "account",
            None,
            "GetCashBalance",
            &[PyRep::Integer(0)],
            &kw,
            None,
        )
        .await
        .expect("personal GetCashBalance(0)");
    assert_eq!(personal_bal.as_f64(), Some(1_234.0));

    let corp_bal_div1 = ctx
        .dispatch_rpc(
            &mut ceo_sess,
            "account",
            None,
            "GetCashBalance",
            &[PyRep::Integer(1)],
            &kw,
            None,
        )
        .await
        .expect("corp GetCashBalance(1)");
    assert_eq!(corp_bal_div1.as_f64(), Some(77_000_000.0));

    let corp_bal_div3 = ctx
        .dispatch_rpc(
            &mut ceo_sess,
            "account",
            None,
            "GetCashBalance",
            &[PyRep::Bool(true), PyRep::Integer(1002)],
            &kw,
            None,
        )
        .await
        .expect("corp GetCashBalance(True, 1002)");
    assert_eq!(corp_bal_div3.as_f64(), Some(33_000_000.0));

    let mut stale_member_sess = SessionState::default();
    stale_member_sess.user_id = Some(2);
    stale_member_sess.character_id = Some(member_id);
    stale_member_sess.corporation_id = Some(corp_id);
    stale_member_sess.corp_role = u64::MAX;
    let denied_bal = ctx
        .dispatch_rpc(
            &mut stale_member_sess,
            "account",
            None,
            "GetCashBalance",
            &[PyRep::Integer(1)],
            &kw,
            None,
        )
        .await
        .expect_err("stale session.corp_role must not grant corp wallet balance access");
    assert_eq!(denied_bal.code, "CrpAccessDenied");
}

#[tokio::test]
async fn t3a_invalid_target_pos_change_provision_type_emits_typed_facts() {
    use eve_db::UpwellStructureRecord;

    const CODE_INVALID_TARGET: &str = "InvalidTarget";

    let auth_session = |uid: u64, cid: i64, corp_id: i64, sys_id: u32| -> SessionState {
        let mut s = SessionState::new(100);
        s.user_id = Some(uid);
        s.character_id = Some(cid);
        s.corporation_id = Some(corp_id);
        s.solar_system_id = Some(sys_id);
        s
    };

    let ctx = test_ctx();
    let uid = 91_501_u64;
    let char_id = 91_501_001_i64;
    let corp_id = 98_501_001_i64;
    let foreign_uid = 91_502_u64;
    let foreign_cid = 91_501_099_i64;
    let foreign_corp_id = 98_501_099_i64;
    let roleless_uid = 91_503_u64;
    let roleless_cid = 91_501_098_i64;
    let sys_id = 30_000_142_u32;
    let tower_id = 1_915_000_100_i64;
    let other_tower_id = 1_915_000_200_i64;
    let non_silo_id = 1_915_000_101_i64;
    let misplaced_silo_id = 1_915_000_102_i64;
    let foreign_item_id = 1_915_000_103_i64;
    let personal_tower_id = 1_915_000_104_i64;
    let corp_silo_in_personal_id = 1_915_000_105_i64;
    let missing_id = 1_915_000_999_i64;
    let kw = HashMap::new();

    let moon_mat_tid = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 427)
        .map(|t| t.type_id)
        .expect("canonical SDE includes a group 427 moon material type");

    ctx.db.with_mut_snapshot(|snap| {
        let seed = snap.characters.values().next().cloned().expect("seed char");
        let mut ch = seed.clone();
        ch.character_id = char_id;
        ch.user_id = uid;
        ch.corporation_id = corp_id;
        ch.solar_system_id = sys_id;
        snap.characters.insert(char_id, ch);

        let mut foreign_ch = seed.clone();
        foreign_ch.character_id = foreign_cid;
        foreign_ch.user_id = foreign_uid;
        foreign_ch.corporation_id = foreign_corp_id;
        foreign_ch.solar_system_id = sys_id;
        snap.characters.insert(foreign_cid, foreign_ch);

        let mut roleless_ch = seed;
        roleless_ch.character_id = roleless_cid;
        roleless_ch.user_id = roleless_uid;
        roleless_ch.corporation_id = corp_id;
        roleless_ch.solar_system_id = sys_id;
        snap.characters.insert(roleless_cid, roleless_ch);

        let mut corp = CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.name = "POS Provision Corp".into();
        corp.ticker = "POSP".into();
        corp.ceo_id = char_id;
        snap.corporations.insert(corp_id, corp);

        for tid in [tower_id, other_tower_id] {
            snap.structures.insert(
                tid,
                UpwellStructureRecord {
                    structure_id: tid,
                    type_id: 16_213,
                    owner_corp_id: corp_id,
                    solar_system_id: sys_id,
                    state: "Online".into(),
                    ..Default::default()
                },
            );
        }
        snap.items.insert(
            non_silo_id,
            InventoryItemRecord {
                item_id: non_silo_id,
                type_id: 34,
                owner_id: corp_id,
                location_id: tower_id,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            misplaced_silo_id,
            InventoryItemRecord {
                item_id: misplaced_silo_id,
                type_id: 14_343,
                owner_id: corp_id,
                location_id: other_tower_id,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            foreign_item_id,
            InventoryItemRecord {
                item_id: foreign_item_id,
                type_id: 34,
                owner_id: foreign_cid,
                location_id: 60_003_760,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            personal_tower_id,
            InventoryItemRecord {
                item_id: personal_tower_id,
                type_id: 34,
                owner_id: roleless_cid,
                location_id: 60_003_760,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            corp_silo_in_personal_id,
            InventoryItemRecord {
                item_id: corp_silo_in_personal_id,
                type_id: 14_343,
                owner_id: corp_id,
                location_id: personal_tower_id,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });

    let mut session = auth_session(uid, char_id, corp_id, sys_id);
    ctx.sync_session(&mut session);

    let non_silo_err = ctx
        .dispatch_rpc(
            &mut session,
            "posMgr",
            None,
            "ChangeStructureProvisionType",
            &[
                PyRep::Integer(tower_id),
                PyRep::Integer(non_silo_id),
                PyRep::Integer(i64::from(moon_mat_tid)),
            ],
            &kw,
            None,
        )
        .await
        .expect_err("non-silo item must fail with InvalidTarget");
    let (facts, args) = assert_rejected_wire_facts(
        "posMgr",
        "ChangeStructureProvisionType",
        Some(char_id),
        &non_silo_err,
        CODE_INVALID_TARGET,
        UserErrorKey::InvalidTargetGroup,
    );
    let tritanium_group = ctx
        .sde
        .types
        .get(&34)
        .and_then(|t| ctx.sde.groups.get(&t.group_id))
        .map(|g| g.name.clone())
        .expect("Tritanium SDE group exists");
    assert_eq!(tritanium_group, "Mineral");
    assert!(
        args.iter()
            .any(|(k, v)| k == "groupName" && v == &PyRep::String(tritanium_group.clone()))
    );
    assert_eq!(
        facts,
        RejectionFacts::InvalidTarget {
            target_id: Some(non_silo_id),
            module_id: None,
            reason: "not_anchored_silo".into(),
        }
    );

    let missing_err = ctx
        .dispatch_rpc(
            &mut session,
            "posMgr",
            None,
            "ChangeStructureProvisionType",
            &[
                PyRep::Integer(tower_id),
                PyRep::Integer(missing_id),
                PyRep::Integer(i64::from(moon_mat_tid)),
            ],
            &kw,
            None,
        )
        .await
        .expect_err("missing target item must fail with InvalidTarget");
    let (facts, args) = assert_rejected_wire_facts(
        "posMgr",
        "ChangeStructureProvisionType",
        Some(char_id),
        &missing_err,
        CODE_INVALID_TARGET,
        UserErrorKey::ItemNotFound,
    );
    assert!(args.is_empty(), "missing target ItemNotFound must not fabricate groupName: {args:?}");
    assert_eq!(
        facts,
        RejectionFacts::InvalidTarget {
            target_id: Some(missing_id),
            module_id: None,
            reason: "target_not_found".into(),
        }
    );

    let foreign_item_err = ctx
        .dispatch_rpc(
            &mut session,
            "posMgr",
            None,
            "ChangeStructureProvisionType",
            &[
                PyRep::Integer(tower_id),
                PyRep::Integer(foreign_item_id),
                PyRep::Integer(i64::from(moon_mat_tid)),
            ],
            &kw,
            None,
        )
        .await
        .expect_err("foreign item must fail closed without group disclosure");
    let (facts, args) = assert_rejected_wire_facts(
        "posMgr",
        "ChangeStructureProvisionType",
        Some(char_id),
        &foreign_item_err,
        CODE_INVALID_TARGET,
        UserErrorKey::ItemNotFound,
    );
    assert!(args.is_empty(), "foreign target ItemNotFound must not leak groupName: {args:?}");
    assert_eq!(
        facts,
        RejectionFacts::InvalidTarget {
            target_id: Some(foreign_item_id),
            module_id: None,
            reason: "target_not_found".into(),
        }
    );

    let misplaced_err = ctx
        .dispatch_rpc(
            &mut session,
            "posMgr",
            None,
            "ChangeStructureProvisionType",
            &[
                PyRep::Integer(tower_id),
                PyRep::Integer(misplaced_silo_id),
                PyRep::Integer(i64::from(moon_mat_tid)),
            ],
            &kw,
            None,
        )
        .await
        .expect_err("misplaced silo must fail without InvalidTargetGroup(Silo)");
    let (facts, args) = assert_rejected_wire_facts(
        "posMgr",
        "ChangeStructureProvisionType",
        Some(char_id),
        &misplaced_err,
        CODE_INVALID_TARGET,
        UserErrorKey::ItemNotFound,
    );
    assert!(args.is_empty());
    assert_eq!(
        facts,
        RejectionFacts::InvalidTarget {
            target_id: Some(misplaced_silo_id),
            module_id: None,
            reason: "not_anchored_at_tower".into(),
        }
    );

    let mut foreign_sess = auth_session(foreign_uid, foreign_cid, foreign_corp_id, sys_id);
    ctx.sync_session(&mut foreign_sess);
    let unauth_err = ctx
        .dispatch_rpc(
            &mut foreign_sess,
            "posMgr",
            None,
            "ChangeStructureProvisionType",
            &[
                PyRep::Integer(tower_id),
                PyRep::Integer(non_silo_id),
                PyRep::Integer(i64::from(moon_mat_tid)),
            ],
            &kw,
            None,
        )
        .await
        .expect_err("unauthorized caller must fail starbase auth");
    assert_eq!(unauth_err.code, "NotStarbaseOwner");

    let bogus_tower_err = ctx
        .dispatch_rpc(
            &mut foreign_sess,
            "posMgr",
            None,
            "ChangeStructureProvisionType",
            &[
                PyRep::Integer(9_999_999),
                PyRep::Integer(non_silo_id),
                PyRep::Integer(i64::from(moon_mat_tid)),
            ],
            &kw,
            None,
        )
        .await
        .expect_err("bogus tower_id must fail starbase auth before probing item_id");
    assert_eq!(bogus_tower_err.code, "StructureNotFound");

    let mut roleless_sess = auth_session(roleless_uid, roleless_cid, corp_id, sys_id);
    ctx.sync_session(&mut roleless_sess);
    for corp_item_id in [non_silo_id, misplaced_silo_id, corp_silo_in_personal_id] {
        let bypass_err = ctx
            .dispatch_rpc(
                &mut roleless_sess,
                "posMgr",
                None,
                "ChangeStructureProvisionType",
                &[
                    PyRep::Integer(personal_tower_id),
                    PyRep::Integer(corp_item_id),
                    PyRep::Integer(i64::from(moon_mat_tid)),
                ],
                &kw,
                None,
            )
            .await
            .expect_err("roleless corp member with personal towerID must fail closed on corp item");
        let (facts, args) = assert_rejected_wire_facts(
            "posMgr",
            "ChangeStructureProvisionType",
            Some(roleless_cid),
            &bypass_err,
            CODE_INVALID_TARGET,
            UserErrorKey::ItemNotFound,
        );
        assert!(args.is_empty(), "corp bypass probe must not emit groupName args: {args:?}");
        assert_eq!(
            facts,
            RejectionFacts::InvalidTarget {
                target_id: Some(corp_item_id),
                module_id: None,
                reason: "target_not_found".into(),
            }
        );
    }
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.orbital_provision_types.contains_key(&corp_silo_in_personal_id));
    });
}

#[tokio::test]
async fn industry_install_job_coalesces_single_complete_on_industry_materials() {
    use eve_db::TrainedSkillRecord;
    use std::collections::BTreeMap;

    let ctx = test_ctx();
    let station_id = 60_003_760_i64;
    let sys_id = ctx
        .sde
        .stations
        .get(&station_id)
        .map(|st| st.solar_system_id)
        .unwrap_or(30_000_142);

    let (bp_type_id, materials): (u32, Vec<(u32, i32)>) = ctx
        .sde
        .blueprints
        .iter()
        .filter(|(&tid, _)| ctx.sde.types.contains_key(&tid))
        .filter_map(|(&tid, bp)| {
            let act = bp
                .activities
                .get("manufacturing")
                .or_else(|| bp.activities.get("1"))?;
            if act.materials.len() >= 2 && act.products.iter().any(|p| p.quantity > 0) {
                Some((
                    tid,
                    act.materials
                        .iter()
                        .map(|m| (m.type_id, m.quantity as i32))
                        .collect(),
                ))
            } else {
                None
            }
        })
        .min_by_key(|(tid, _)| *tid)
        .expect("manufacturing blueprint with >=2 materials in SDE");
    let mat_set: HashSet<u32> = materials.iter().map(|(tid, _)| *tid).collect();
    let unrelated_tid = [11_399_u32, 34, 35, 36, 37, 38, 39, 40]
        .into_iter()
        .find(|tid| !mat_set.contains(tid) && ctx.sde.types.contains_key(tid))
        .expect("unrelated Hangar mineral type in SDE");

    let uid = 98_931_301_u64;
    let char_id = 98_931_301_i64;
    let corp_id = 98_000_001_i64;
    let bp_item_id = 198_931_310_i64;
    let unrelated_item_id = 198_931_399_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut acct = snap.accounts.values().next().cloned().expect("seed account");
        acct.user_id = uid;
        acct.username = format!("t3c1_u_{uid}");
        snap.accounts.insert(acct.username.clone(), acct);

        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = uid;
        ch.corporation_id = corp_id;
        ch.station_id = Some(station_id);
        ch.structure_id = None;
        ch.solar_system_id = sys_id;
        ch.balance = IskCents::from_isk(100_000_000);
        snap.characters.insert(char_id, ch);

        snap.items.insert(
            bp_item_id,
            InventoryItemRecord {
                item_id: bp_item_id,
                type_id: bp_type_id,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        for (idx, &(mtid, mqty)) in materials.iter().enumerate() {
            let iid = 198_931_320_i64 + idx as i64;
            let seeded_qty = if idx == 0 { mqty } else { mqty + 250 };
            snap.items.insert(
                iid,
                InventoryItemRecord {
                    item_id: iid,
                    type_id: mtid,
                    owner_id: char_id,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: seeded_qty,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        snap.items.insert(
            unrelated_item_id,
            InventoryItemRecord {
                item_id: unrelated_item_id,
                type_id: unrelated_tid,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 777,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );

        for sk in [3_380_u32, 3_387, 3_388] {
            snap.skills.entry(char_id).or_default().insert(
                sk,
                TrainedSkillRecord {
                    type_id: sk,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }
        if let Some(t) = ctx.sde.types.get(&bp_type_id) {
            let skills = snap.skills.entry(char_id).or_default();
            for (sk_attr, lv_attr) in [(182_u16, 277_u16), (183, 278), (184, 279)] {
                if let Some(&sk_f) = t.default_attributes.get(&sk_attr) {
                    let sk_id = sk_f.round() as u32;
                    if sk_id > 0 {
                        let req = t
                            .default_attributes
                            .get(&lv_attr)
                            .copied()
                            .unwrap_or(1.0)
                            .round()
                            .clamp(1.0, 5.0) as u8;
                        let entry = skills.entry(sk_id).or_insert(TrainedSkillRecord {
                            type_id: sk_id,
                            level: req,
                            skill_points: 256_000.0,
                        });
                        entry.level = entry.level.max(req);
                    }
                }
            }
        }
        if let Some(act) = ctx.sde.blueprints.get(&bp_type_id).and_then(|b| {
            b.activities
                .get("manufacturing")
                .or_else(|| b.activities.get("1"))
        }) {
            for rs in &act.skills {
                snap.skills.entry(char_id).or_default().insert(
                    rs.type_id,
                    TrainedSkillRecord {
                        type_id: rs.type_id,
                        level: rs.level.max(1),
                        skill_points: 256_000.0,
                    },
                );
            }
        }
    });
    let now = ctx.now_unix();
    ctx.db
        .acquire_online_lock(uid, uid, Some(char_id), true, now)
        .expect("online lock");

    let mut sess = SessionState {
        session_id: uid,
        user_id: Some(uid),
        character_id: Some(char_id),
        corporation_id: Some(corp_id),
        station_id: Some(station_id),
        solar_system_id: Some(sys_id),
        ..Default::default()
    };
    let kw = HashMap::new();

    let conn_rep = ctx
        .dispatch_rpc(
            &mut sess,
            "industryMonitor",
            None,
            "ConnectJob",
            &[PyRep::keyval([
                ("ownerID", PyRep::Integer(char_id)),
                ("locationID", PyRep::Integer(station_id)),
                ("inputFlagID", PyRep::Integer(InventoryFlag::Hangar as i64)),
            ])],
            &kw,
            None,
        )
        .await
        .expect("ConnectJob must succeed");
    let monitor_id = match conn_rep {
        PyRep::Tuple(parts) => parts[0].as_i64().expect("monitor_id int"),
        other => panic!("unexpected ConnectJob reply: {other:?}"),
    };
    let _ = ctx.drain_notifications_for_char(char_id);

    ctx.dispatch_rpc(
        &mut sess,
        "industryManager",
        None,
        "InstallJob",
        &[PyRep::keyval([
            ("blueprintID", PyRep::Integer(bp_item_id)),
            ("facilityID", PyRep::Integer(station_id)),
            ("activityID", PyRep::Integer(1)),
            ("runs", PyRep::Integer(1)),
        ])],
        &kw,
        None,
    )
    .await
    .expect("InstallJob must succeed");

    let notifs = ctx.drain_notifications_for_char(char_id);
    let mat_notifs: Vec<_> = notifs
        .iter()
        .filter(|n| n.event == "OnIndustryMaterials")
        .collect();
    assert_eq!(
        mat_notifs.len(),
        1,
        "InstallJob with multiple consumed materials must emit exactly 1 coalesced OnIndustryMaterials, got {mat_notifs:?}"
    );
    assert_eq!(
        mat_notifs[0].args.first().and_then(|v| v.as_i64()),
        Some(monitor_id),
        "expected OnIndustryMaterials monitorID={monitor_id}, got {:?}",
        mat_notifs[0].args
    );
    let Some(PyRep::Dict(mat_dict)) = mat_notifs[0].args.get(1) else {
        panic!("expected OnIndustryMaterials materials Dict at args[1], got {:?}", mat_notifs[0].args);
    };
    let mat_map: BTreeMap<i64, i64> = mat_dict
        .iter()
        .filter_map(|(k, v)| Some((k.as_i64()?, v.as_i64()?)))
        .collect();
    assert_eq!(
        mat_map.get(&(materials[0].0 as i64)).copied(),
        Some(0),
        "fully consumed material must map to 0 in coalesced OnIndustryMaterials: {mat_map:?}"
    );
    for (mtid, _) in materials.iter().skip(1) {
        assert_eq!(
            mat_map.get(&(*mtid as i64)).copied(),
            Some(250),
            "partially consumed material {mtid} must map to 250 in coalesced OnIndustryMaterials: {mat_map:?}"
        );
    }
    assert_eq!(
        mat_map.get(&(unrelated_tid as i64)).copied(),
        Some(777),
        "coalesced OnIndustryMaterials must carry complete Hangar availability including unrelated mineral: {mat_map:?}"
    );
}

#[tokio::test]
async fn contracts_and_market_order_lifecycle_mutations_edges() {
    let make_item = |item_id: i64,
                     type_id: u32,
                     owner_id: i64,
                     location_id: i64,
                     flag: InventoryFlag,
                     quantity: i32|
     -> InventoryItemRecord {
        InventoryItemRecord {
            item_id,
            type_id,
            owner_id,
            location_id,
            flag,
            quantity,
            singleton: quantity == 1 && flag != InventoryFlag::Cargo,
            version: 1,
            ..Default::default()
        }
    };
    let make_session = |user_id: i64, char_id: i64, sys_id: u32, ship_id: i64| -> SessionState {
        let mut sess = SessionState::new(user_id as u64);
        sess.user_id = Some(user_id as u64);
        sess.role = service_roles::ROLE_PLAYER;
        sess.character_id = Some(char_id);
        sess.solar_system_id = Some(sys_id);
        sess.ship_id = Some(ship_id);
        sess
    };

    let ctx = test_ctx();
    let issuer_id = 90_000_801i64;
    let other_id = 90_000_802i64;
    let corp_id = 98_000_801i64;
    let st_id = 1_030_000_801i64;
    let station_id = 60_003_760i64;
    let sys_id = 30_000_142u32;
    let region_id = 10_000_002u32;

    let item_locked_id = 88_810_001i64;
    let wrap_id = 88_810_002i64;
    let wrap_child_id = 88_810_003i64;
    let mkt_order_id = 88_820_001i64;
    let corp_mkt_order_id = 88_820_002i64;
    let exp_buy_oid = 88_820_003i64;
    let exp_sell_oid = 88_820_004i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(mut c) = snap.characters.values().next().cloned() {
            c.character_id = issuer_id;
            c.corporation_id = corp_id;
            c.solar_system_id = sys_id;
            c.station_id = Some(station_id);
            c.balance = IskCents::from_isk(500_000_000);
            snap.characters.insert(issuer_id, c.clone());
            c.character_id = other_id;
            c.corporation_id = corp_id + 1;
            c.balance = IskCents::from_isk(500_000_000);
            snap.characters.insert(other_id, c);
        }
        snap.skills.entry(issuer_id).or_default().insert(
            16595,
            eve_db::TrainedSkillRecord {
                type_id: 16595,
                level: 5,
                skill_points: 256_000.0,
            },
        );
        snap.corporations.insert(corp_id, {
            let mut corp = CorporationRecord::default();
            corp.corporation_id = corp_id;
            corp.name = "Market Corp".into();
            corp.ticker = "MKTC".into();
            corp.ceo_id = issuer_id;
            corp.tax_rate = 0.05;
            corp.wallet_divisions =
                CorporationRecord::default_wallet_divisions(IskCents::from_isk(200_000_000));
            corp.set_division_balance(1, IskCents::from_isk(200_000_000));
            corp
        });
        snap.structures.insert(
            st_id,
            eve_db::UpwellStructureRecord {
                structure_id: st_id,
                type_id: 35832,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Market Fort".into(),
                state: "ShieldVulnerable".into(),
                fuel_blocks: 100,
                quantum_core_installed: true,
                ..Default::default()
            },
        );
        snap.items
            .insert(item_locked_id, make_item(item_locked_id, 34, issuer_id, 66_001, InventoryFlag::Hangar, 100));
        snap.items
            .insert(wrap_id, make_item(wrap_id, 3468, other_id, station_id, InventoryFlag::Hangar, 1));
        snap.items
            .insert(wrap_child_id, make_item(wrap_child_id, 34, other_id, wrap_id, InventoryFlag::Cargo, 50));

        snap.contracts.insert(
            66_001,
            ContractRecord {
                contract_id: 66_001,
                contract_type: "ItemExchange".into(),
                status: "Outstanding".into(),
                availability: "Personal".into(),
                issuer_id,
                issuer_corp_id: corp_id,
                assignee_id: other_id,
                start_station_id: station_id,
                end_station_id: station_id,
                reward: IskCents::from_isk(1_000_000),
                expiration_unix: ctx.now_unix() + 86_400,
                item_ids: vec![item_locked_id],
                ..Default::default()
            },
        );
        snap.fleet_and_social_ops.contract_deposits.insert(66_001, 5_000_000);

        snap.contracts.insert(
            66_002,
            ContractRecord {
                contract_id: 66_002,
                contract_type: "ItemExchange".into(),
                status: "Outstanding".into(),
                availability: "Personal".into(),
                issuer_id,
                issuer_corp_id: corp_id,
                assignee_id: other_id,
                start_station_id: station_id,
                end_station_id: station_id,
                expiration_unix: ctx.now_unix() + 86_400,
                ..Default::default()
            },
        );
        snap.contracts.insert(
            66_003,
            ContractRecord {
                contract_id: 66_003,
                contract_type: "Courier".into(),
                status: "InProgress".into(),
                availability: "Public".into(),
                issuer_id,
                issuer_corp_id: corp_id,
                acceptor_id: Some(other_id),
                start_station_id: station_id,
                end_station_id: station_id,
                collateral: IskCents::from_isk(10_000_000),
                expiration_unix: ctx.now_unix() + 86_400,
                item_ids: vec![wrap_id, wrap_child_id],
                ..Default::default()
            },
        );
        snap.contracts.insert(
            66_004,
            ContractRecord {
                contract_id: 66_004,
                contract_type: "Courier".into(),
                status: "InProgress".into(),
                availability: "Public".into(),
                issuer_id,
                issuer_corp_id: corp_id,
                acceptor_id: Some(other_id),
                start_station_id: station_id,
                end_station_id: station_id,
                collateral: IskCents::from_isk(5_000_000),
                expiration_unix: ctx.now_unix() + 86_400,
                ..Default::default()
            },
        );

        snap.market_orders.insert(
            mkt_order_id,
            MarketOrderRecord {
                order_id: mkt_order_id,
                owner_id: issuer_id,
                station_id,
                region_id,
                type_id: 34,
                is_bid: true,
                price: IskCents::from_isk(5),
                vol_entered: 100,
                vol_remaining: 100,
                min_volume: 1,
                is_npc: false,
                escrow: IskCents::from_isk(500),
            },
        );
        snap.market_orders.insert(
            corp_mkt_order_id,
            MarketOrderRecord {
                order_id: corp_mkt_order_id,
                owner_id: corp_id,
                station_id,
                region_id,
                type_id: 44_992,
                is_bid: true,
                price: IskCents::from_isk(3_000_000),
                vol_entered: 2,
                vol_remaining: 2,
                min_volume: 1,
                is_npc: false,
                escrow: IskCents::from_isk(6_000_000),
            },
        );
        snap.market_order_meta.insert(
            corp_mkt_order_id,
            eve_db::MarketOrderMeta {
                issued_unix: ctx.now_unix().saturating_sub(600),
                duration_days: 90,
                range: "station".into(),
                issued_by: Some(issuer_id),
                wallet_division: Some(1),
                is_corporation: true,
                state: None,
            },
        );
        snap.market_orders.insert(
            exp_buy_oid,
            MarketOrderRecord {
                order_id: exp_buy_oid,
                owner_id: corp_id,
                station_id,
                region_id,
                type_id: 34,
                is_bid: true,
                price: IskCents::from_isk(5),
                vol_entered: 50,
                vol_remaining: 50,
                min_volume: 1,
                is_npc: false,
                escrow: IskCents::from_isk(250),
            },
        );
        snap.market_order_meta.insert(
            exp_buy_oid,
            eve_db::MarketOrderMeta {
                issued_unix: 100,
                duration_days: 1,
                range: "station".into(),
                issued_by: Some(issuer_id),
                wallet_division: Some(1),
                is_corporation: true,
                state: None,
            },
        );
        snap.market_orders.insert(
            exp_sell_oid,
            MarketOrderRecord {
                order_id: exp_sell_oid,
                owner_id: corp_id,
                station_id,
                region_id,
                type_id: 34,
                is_bid: false,
                price: IskCents::from_isk(6),
                vol_entered: 75,
                vol_remaining: 75,
                min_volume: 1,
                is_npc: false,
                escrow: IskCents(0),
            },
        );
        snap.market_order_meta.insert(
            exp_sell_oid,
            eve_db::MarketOrderMeta {
                issued_unix: 100,
                duration_days: 1,
                range: "station".into(),
                issued_by: Some(issuer_id),
                wallet_division: Some(1),
                is_corporation: true,
                state: None,
            },
        );
    });

    let mut iss_sess = make_session(801, issuer_id, sys_id, 88_800_901);
    iss_sess.corporation_id = Some(corp_id);
    iss_sess.corp_role = corp_roles::ROLE_DIRECTOR | corp_roles::ROLE_TRADER;
    iss_sess.station_id = Some(station_id);
    iss_sess.region_id = Some(region_id);

    let mut oth_sess = make_session(802, other_id, sys_id, 88_800_902);
    oth_sess.corporation_id = Some(corp_id + 1);
    oth_sess.station_id = Some(station_id);
    let kw = HashMap::new();

    for (method, args, as_other) in [
        ("GetContract", vec![PyRep::Integer(66_002)], true),
        ("RejectContract", vec![PyRep::Integer(66_002)], true),
        ("GetCourierContractFromItemID", vec![PyRep::Integer(wrap_id)], true),
        ("GetItemsInContainer", vec![PyRep::Integer(0), PyRep::Integer(wrap_id)], true),
        (
            "GetNumItemsInContainers",
            vec![PyRep::Integer(0), PyRep::List(vec![PyRep::Integer(wrap_id)])],
            true,
        ),
        ("GetMyContractEscrow", vec![], false),
        ("BreakPlasticWrap", vec![PyRep::Integer(wrap_id)], true),
        ("FailContract", vec![PyRep::Integer(66_004)], true),
        ("DeleteContract", vec![PyRep::Integer(66_001)], false),
    ] {
        let s = if as_other { &mut oth_sess } else { &mut iss_sess };
        assert!(
            ctx.dispatch_rpc(s, "contractProxy", None, method, &args, &kw, None)
                .await
                .is_ok(),
            "contractProxy.{method} failed"
        );
    }
    assert_eq!(
        ctx.db.with_snapshot(|s| s.items[&item_locked_id].location_id),
        station_id
    );

    assert!(
        ctx.dispatch_rpc(
            &mut iss_sess,
            "marketProxy",
            None,
            "ModifyCharOrder",
            &[PyRep::Integer(mkt_order_id), PyRep::Real(6.0)],
            &kw,
            None,
        )
        .await
        .is_ok()
    );
    let plex_res = ctx
        .dispatch_rpc(
            &mut iss_sess,
            "marketProxy",
            None,
            "ModifyPlexCharOrder",
            &[PyRep::Integer(corp_mkt_order_id), PyRep::Real(3_100_000.0)],
            &kw,
            None,
        )
        .await;
    assert!(plex_res.is_ok(), "ModifyPlexCharOrder err: {:?}", plex_res);
    assert_eq!(
        ctx.dispatch_rpc(
            &mut iss_sess,
            "marketProxy",
            None,
            "ModifyPlexCharOrder",
            &[PyRep::Integer(mkt_order_id), PyRep::Real(7.0)],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "InvalidPlexOrder"
    );
    assert!(ctx.db.with_snapshot(|s| {
        s.items
            .values()
            .any(|i| i.owner_id == corp_id && i.type_id == 34 && i.quantity == 75)
    }));
}

#[tokio::test]
async fn r7_tb_04_repair_in_space_blocked_and_station_repair_charges_isk_and_clears_ship_combat_hp() {
    use crate::test_helpers::{
        make_fighter_ctx_and_session, make_fighter_sde_registry, make_fighter_type,
    };
    use eve_db::PersistedCombatHp;
    use std::sync::Arc;

    let mut sde = make_fighter_sde_registry();
    let mut rifter = make_fighter_type(
        587,
        25,
        6,
        27_289.0,
        vec![
            (eve_sde::attr_ids::HP_STRUCT, 400.0),
            (eve_sde::attr_ids::ARMOR_HP, 350.0),
            (eve_sde::attr_ids::SHIELD_CAPACITY, 450.0),
        ],
    );
    rifter.base_price = 500_000.0;
    sde.types.insert(587, rifter);
    let (base_ctx, mut sess, char_id, ship_id, sys_id) = make_fighter_ctx_and_session();
    let ctx = ServerContext::with_sde_and_repository(Arc::new(sde), base_ctx.db.clone())
        .with_service_layer_bundle(crate::service_layer_bundle());
    let station_id = 60_003_760_i64;
    let initial_isk = 5_000_000_i64;
    let kw = HashMap::new();

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(sh) = snap.items.get_mut(&ship_id) {
            sh.type_id = 587;
            sh.location_id = sys_id as i64;
            sh.flag = InventoryFlag::None;
        }
        if let Some(c) = snap.characters.get_mut(&char_id) {
            c.balance = IskCents::from_isk(initial_isk);
            c.station_id = None;
            c.structure_id = None;
            c.solar_system_id = sys_id;
            c.active_ship_id = ship_id;
        }
        snap.sp6_lifecycle.ship_combat_hp.insert(
            ship_id,
            PersistedCombatHp {
                shield_hp: 50.0,
                armor_hp: 50.0,
                hull_hp: 50.0,
            },
        );
    });
    sess.station_id = None;
    sess.structure_id = None;
    sess.ship_id = Some(ship_id);
    sess.solar_system_id = Some(sys_id);

    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "repairSvc",
            None,
            "GetRepairQuotes",
            &[PyRep::Integer(ship_id)],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "NotInStation"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "repairSvc",
            None,
            "RepairItemsInStation",
            &[PyRep::Integer(ship_id)],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "NotInStation"
    );

    sess.station_id = Some(station_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.characters.get_mut(&char_id) {
            c.station_id = Some(station_id);
        }
        if let Some(sh) = snap.items.get_mut(&ship_id) {
            sh.location_id = station_id;
            sh.flag = InventoryFlag::Hangar;
        }
    });

    let quotes = ctx
        .dispatch_rpc(
            &mut sess,
            "repairSvc",
            None,
            "GetRepairQuotes",
            &[PyRep::Integer(ship_id)],
            &kw,
            None,
        )
        .await
        .unwrap();
    let PyRep::Dict(q_map) = quotes else { panic!("expected Dict") };
    let PyRep::List(rows) = &q_map[0].1 else { panic!("expected List") };
    assert!(rows[0].dict_get("damage").and_then(|v| v.as_f64()).unwrap_or(0.0) > 0.0);
    assert!(rows[0].dict_get("totalRepairCost").and_then(|v| v.as_f64()).unwrap_or(0.0) > 0.0);

    let rep = ctx
        .dispatch_rpc(
            &mut sess,
            "repairSvc",
            None,
            "RepairItemsInStation",
            &[PyRep::Integer(ship_id)],
            &kw,
            None,
        )
        .await
        .unwrap();
    let paid = rep.dict_get("totalCostISK").and_then(|v| v.as_f64()).unwrap_or(0.0);
    assert!(paid > 0.0, "Station repair of combat-damaged ship must charge positive ISK");
    let bal_after = ctx.db.with_snapshot(|s| s.characters[&char_id].balance);
    assert!(bal_after < IskCents::from_isk(initial_isk));
    ctx.db.with_snapshot(|s| {
        assert!(
            !s.sp6_lifecycle.ship_combat_hp.contains_key(&ship_id),
            "ship_combat_hp must be cleared on repair so undock does not restore stale damage"
        );
    });

    eve_server::services::space_destiny::record_session_change_timer(&ctx, char_id, 1, sys_id, 0, "dock");
    ctx.advance_secs(20);
    let _ = eve_server::services::station_structure::handle(&ctx, &mut sess, "stationSvc", "Undock", &[], &kw)
        .await
        .unwrap()
        .unwrap();
    let cs_undock = ctx
        .systems
        .get_or_spawn(sys_id)
        .get_combat_state(ship_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cs_undock.shield_hp, cs_undock.max_shield_hp);
    assert_eq!(cs_undock.armor_hp, cs_undock.max_armor_hp);
    assert_eq!(cs_undock.structure_hp, cs_undock.max_structure_hp);
}

#[tokio::test]
async fn pi_import_export_transfer_and_error_branches() {
    use eve_server::services::station_structure_handlers::{
        save_orbital_settings, OrbitalCustomsSettings,
    };
    use std::sync::Arc;

    let pi_note_id = |cid: i64, pid: i64| -> i64 {
        let mixed = ((cid.unsigned_abs() & 0xFFFF_FFFF) << 24)
            ^ (pid.unsigned_abs() & 0xFFFF_FFFF);
        -((mixed as i64).max(1) + 3_000_000_000_000)
    };
    let read_pin_qty = |snap: &eve_db::WorldStateSnapshot,
                        cid: i64,
                        pid: i64,
                        pin_id: i64,
                        tid: u32|
     -> Option<u64> {
        let note = snap.owner_notes.get(&pi_note_id(cid, pid))?;
        let val: serde_json::Value = serde_json::from_str(&note.note).ok()?;
        let pin = val
            .get("pins")?
            .as_array()?
            .iter()
            .find(|p| p.get("pin_id").and_then(|v| v.as_i64()) == Some(pin_id))?;
        pin.get("contents")?
            .get(tid.to_string())?
            .as_u64()
    };
    let mk_item = |item_id: i64,
                   type_id: u32,
                   owner_id: i64,
                   location_id: i64,
                   flag: InventoryFlag,
                   quantity: i32,
                   singleton: bool|
     -> InventoryItemRecord {
        InventoryItemRecord {
            item_id,
            type_id,
            owner_id,
            location_id,
            flag,
            quantity,
            singleton,
            version: 1,
            ..Default::default()
        }
    };

    let db = Arc::new(eve_db::WorldRepository::with_demo_seed());
    let mut sde = eve_testkit::TestSde::with_canonical_seed();
    let base_tpl = sde.types.get(&587).unwrap().clone();
    let ensure_t = |sde: &mut eve_sde::SdeRegistry, tid: u32, grp: u32, cat: u32, vol: f64, cap: f64| {
        if !sde.types.contains_key(&tid) {
            let mut t = base_tpl.clone();
            t.type_id = tid;
            t.group_id = grp;
            t.category_id = cat;
            t.volume = vol;
            t.capacity = cap;
            sde.types.insert(tid, t);
        }
    };
    ensure_t(&mut sde, 2256, 1030, 41, 100.0, 10_000.0);
    ensure_t(&mut sde, 2257, 1029, 41, 100.0, 10_000.0);
    ensure_t(&mut sde, 996_001, 1042, 43, 0.38, 0.0);
    ensure_t(&mut sde, 997_005, 1042, 43, 0.38, 0.0);
    ensure_t(&mut sde, 997_006, 340, 2, 10.0, 100.0);
    if let Some(ss) = sde.solar_systems.get_mut(&30_000_144) {
        ss.security_status = 0.9;
    }

    let ctx = Arc::new(
        ServerContext::with_sde_and_repository(Arc::new(sde), db)
            .with_service_layer_bundle(crate::service_layer_bundle())
            .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED),
    );
    let char_id = 90_000_001_i64;
    let corp_id = 98_000_001_i64;
    let station_id = 60_003_760_i64;
    let ship_id = 100_000_001_i64;
    let sys_id = 30_000_142_u32;
    let planet_id = 40_000_001_i64;
    let launchpad_pin_id = 7_000_001_i64;
    let storage_pin_id = 7_000_002_i64;
    let orbital_id = 1_000_000_700_001_i64;

    let mut sess = SessionState::new(91_602);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(corp_id);
    sess.station_id = Some(station_id);
    sess.ship_id = Some(ship_id);
    sess.solar_system_id = Some(sys_id);
    ctx.sync_session(&mut sess);
    let kw = HashMap::new();

    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(0)], &kw, None)
            .await.unwrap_err().code,
        "PinNotFound"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(launchpad_pin_id), PyRep::None, PyRep::None], &kw, None)
            .await.unwrap_err().code,
        "InvalidTransferArguments"
    );

    let imp_by_item_id = 890_010_i64;
    let imp_stack_a = 890_011_i64;
    let imp_stack_b = 890_012_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(orbital_id, eve_db::UpwellStructureRecord {
            structure_id: orbital_id,
            type_id: 2233,
            owner_corp_id: corp_id,
            solar_system_id: sys_id,
            name: format!("Orbital:{planet_id}"),
            ..Default::default()
        });
        snap.planetary_colonies.insert((char_id, planet_id), eve_db::PlanetaryColonyRecord {
            planet_id,
            owner_id: char_id,
            solar_system_id: sys_id,
            command_center_level: 4,
            pins_count: 2,
            extracted_commodities: HashMap::new(),
            last_extracted_unix: 0,
        });
        let nid = pi_note_id(char_id, planet_id);
        let net_json = serde_json::json!({
            "pins": [
                {
                    "pin_id": launchpad_pin_id,
                    "type_id": 2256u32,
                    "latitude": 0.0_f64,
                    "longitude": 0.0_f64,
                    "schematic_id": null,
                    "cpu_usage": 0.0_f64,
                    "pg_usage": 0.0_f64,
                    "contents": { "996001": 50u64 }
                },
                {
                    "pin_id": storage_pin_id,
                    "type_id": 2257u32,
                    "latitude": 0.0_f64,
                    "longitude": 0.0_f64,
                    "schematic_id": null,
                    "cpu_usage": 0.0_f64,
                    "pg_usage": 0.0_f64,
                    "contents": {}
                }
            ],
            "links": [],
            "routes": [],
            "cpu_used": 0.0_f64,
            "cpu_max": 0.0_f64,
            "pg_used": 0.0_f64,
            "pg_max": 0.0_f64
        })
        .to_string();
        snap.owner_notes.insert(
            nid,
            OwnerNoteRecord {
                note_id: nid,
                character_id: -1,
                item_id: planet_id,
                label: format!("pi_net:{char_id}:{planet_id}"),
                note: net_json,
                timestamp_unix: 0,
            },
        );
        snap.planetary_colony_layouts.insert(
            (char_id, planet_id),
            eve_db::PlanetaryColonyLayoutRecord {
                pins: vec![
                    eve_db::PlanetaryPinRecord {
                        pin_id: launchpad_pin_id,
                        type_id: 2256,
                        latitude: 0.0,
                        longitude: 0.0,
                        schematic_id: None,
                        install_time_unix: None,
                        expiry_time_unix: None,
                        last_cycle_start_unix: None,
                        contents: vec![eve_db::PlanetaryPinContentRecord {
                            type_id: 996_001,
                            amount: 50,
                        }],
                    },
                    eve_db::PlanetaryPinRecord {
                        pin_id: storage_pin_id,
                        type_id: 2257,
                        latitude: 0.0,
                        longitude: 0.0,
                        schematic_id: None,
                        install_time_unix: None,
                        expiry_time_unix: None,
                        last_cycle_start_unix: None,
                        contents: Vec::new(),
                    },
                ],
                links: Vec::new(),
                routes: Vec::new(),
            },
        );
        save_orbital_settings(snap, planet_id, &OrbitalCustomsSettings {
            planet_id,
            orbital_type_id: 2233,
            owner_corp_id: corp_id,
            corporation_tax_rate: 0.05,
            alliance_tax_rate: 0.05,
            standing_high_tax_rate: 0.05,
            standing_good_tax_rate: 0.05,
            standing_neutral_tax_rate: 0.05,
            standing_bad_tax_rate: 0.05,
            standing_horrible_tax_rate: 0.05,
            allow_alliance: true,
            allow_standings: true,
            minimum_standing: -10.0,
        });
        snap.items.insert(imp_by_item_id, mk_item(imp_by_item_id, 996_001, char_id, orbital_id, InventoryFlag::Hangar, 10, false));
        snap.items.insert(imp_stack_a, mk_item(imp_stack_a, 996_001, char_id, orbital_id, InventoryFlag::Hangar, 5, false));
        snap.items.insert(imp_stack_b, mk_item(imp_stack_b, 996_001, char_id, orbital_id, InventoryFlag::Hangar, 10, false));
        snap.characters.get_mut(&char_id).unwrap().balance = IskCents(100_000_000_00);
    });

    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess, "invbroker", None, "ImportExportWithPlanet",
            &[PyRep::Integer(orbital_id), PyRep::Integer(storage_pin_id), PyRep::Dict(vec![(PyRep::Integer(imp_by_item_id), PyRep::Integer(1))]), PyRep::None],
            &kw, None,
        ).await.unwrap_err().code,
        "InvalidPinTypeForLaunch"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess, "invbroker", None, "ImportExportWithPlanet",
            &[PyRep::Integer(orbital_id), PyRep::Integer(launchpad_pin_id), PyRep::Dict(vec![(PyRep::Integer(996_001), PyRep::Integer(1))]), PyRep::None],
            &kw, None,
        ).await.unwrap(),
        PyRep::None
    );
    let huge_stack = 890_099_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(huge_stack, mk_item(huge_stack, 996_001, char_id, orbital_id, InventoryFlag::Hangar, 30_000, false));
    });
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess, "invbroker", None, "ImportExportWithPlanet",
            &[PyRep::Integer(orbital_id), PyRep::Integer(launchpad_pin_id), PyRep::Dict(vec![(PyRep::Integer(huge_stack), PyRep::Integer(30_000))]), PyRep::None],
            &kw, None,
        ).await.unwrap_err().code,
        "LaunchpadCapacityExceeded"
    );
    ctx.db.with_mut_snapshot(|snap| { snap.items.remove(&huge_stack); });

    let journal_before = ctx.db.with_snapshot(|s| s.wallet_journal.len());
    let corp_bal_before = ctx.db.with_snapshot(|s| s.corporations[&corp_id].division_balance(1).0);
    let total_before: i32 = ctx.db.with_snapshot(|snap| {
        snap.items.values()
            .filter(|i| i.owner_id == char_id && i.location_id == orbital_id && i.type_id == 996_001)
            .map(|i| i.quantity)
            .sum()
    });
    let pi_ok = ctx.dispatch_rpc(
        &mut sess, "invbroker", None, "ImportExportWithPlanet",
        &[
            PyRep::Integer(orbital_id),
            PyRep::Integer(launchpad_pin_id),
            PyRep::Dict(vec![(PyRep::Integer(imp_by_item_id), PyRep::Integer(5))]),
            PyRep::Dict(vec![(PyRep::Integer(996_001), PyRep::Integer(20))]),
        ],
        &kw, None,
    ).await.unwrap();
    assert_eq!(pi_ok, PyRep::None);

    ctx.db.with_snapshot(|snap| {
        let total_after: i32 = snap.items.values()
            .filter(|i| i.owner_id == char_id && i.location_id == orbital_id && i.type_id == 996_001)
            .map(|i| i.quantity)
            .sum();
        assert_eq!(total_after, total_before - 5 + 20);
        assert_eq!(read_pin_qty(snap, char_id, planet_id, launchpad_pin_id, 996_001), Some(36));
        assert!(snap.wallet_journal.len() > journal_before);
        assert!(snap.corporations[&corp_id].division_balance(1).0 >= corp_bal_before);
    });

    ctx.dispatch_rpc(
        &mut sess, "invbroker", None, "ImportExportWithPlanet",
        &[PyRep::Integer(orbital_id), PyRep::Integer(launchpad_pin_id), PyRep::Dict(vec![(PyRep::Integer(996_001), PyRep::Integer(16))]), PyRep::None],
        &kw, None,
    ).await.unwrap();
    ctx.db.with_snapshot(|snap| {
        assert_eq!(read_pin_qty(snap, char_id, planet_id, launchpad_pin_id, 996_001), Some(52));
    });

    // Additional error branches across systems / collocation / overflow / zero balance
    let planet_b = 40_000_002_i64;
    let pin_b = 7_100_001_i64;
    let other_sys_orb = 1_000_000_710_002_i64;
    let pi_remote_item = 895_010_i64;
    let pi_small_item = 895_011_i64;
    let pw_cont_id = 895_004_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(pw_cont_id, mk_item(pw_cont_id, 997_006, corp_id, station_id, InventoryFlag::CorpSAG2, 1, true));
        snap.planetary_colonies.insert((char_id, planet_b), eve_db::PlanetaryColonyRecord {
            planet_id: planet_b,
            owner_id: char_id,
            solar_system_id: 30_000_144,
            command_center_level: 3,
            pins_count: 1,
            extracted_commodities: HashMap::new(),
            last_extracted_unix: 0,
        });
        let nid = pi_note_id(char_id, planet_b);
        let net_json = serde_json::json!({
            "pins": [{
                "pin_id": pin_b,
                "type_id": 2256u32,
                "latitude": 0.0_f64,
                "longitude": 0.0_f64,
                "schematic_id": null,
                "cpu_usage": 0.0_f64,
                "pg_usage": 0.0_f64,
                "contents": { "997005": 5u64 }
            }],
            "links": [],
            "routes": [],
            "cpu_used": 0.0_f64,
            "cpu_max": 0.0_f64,
            "pg_used": 0.0_f64,
            "pg_max": 0.0_f64
        })
        .to_string();
        snap.owner_notes.insert(
            nid,
            OwnerNoteRecord {
                note_id: nid,
                character_id: -1,
                item_id: planet_b,
                label: format!("pi_net:{char_id}:{planet_b}"),
                note: net_json,
                timestamp_unix: 0,
            },
        );
        snap.planetary_colony_layouts.insert(
            (char_id, planet_b),
            eve_db::PlanetaryColonyLayoutRecord {
                pins: vec![eve_db::PlanetaryPinRecord {
                    pin_id: pin_b,
                    type_id: 2256,
                    latitude: 0.0,
                    longitude: 0.0,
                    schematic_id: None,
                    install_time_unix: None,
                    expiry_time_unix: None,
                    last_cycle_start_unix: None,
                    contents: vec![eve_db::PlanetaryPinContentRecord {
                        type_id: 997_005,
                        amount: 5,
                    }],
                }],
                links: Vec::new(),
                routes: Vec::new(),
            },
        );
        snap.structures.insert(other_sys_orb, eve_db::UpwellStructureRecord {
            structure_id: other_sys_orb,
            type_id: 2233,
            owner_corp_id: corp_id,
            solar_system_id: 30_000_144,
            name: "OrbitalOther".into(),
            ..Default::default()
        });
        snap.items.insert(pi_remote_item, mk_item(pi_remote_item, 997_005, char_id, station_id, InventoryFlag::Hangar, 5, false));
        snap.items.insert(pi_small_item, mk_item(pi_small_item, 997_005, char_id, ship_id, InventoryFlag::Cargo, 2, false));
    });
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(other_sys_orb), PyRep::Integer(pin_b), PyRep::String("bad".into()), PyRep::None], &kw, None)
            .await.unwrap_err().code,
        "InvalidTransferArguments"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(other_sys_orb), PyRep::Integer(pin_b), PyRep::keyval([("bad", PyRep::Integer(1))]), PyRep::None], &kw, None)
            .await.unwrap_err().code,
        "InvalidCommodity"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(other_sys_orb), PyRep::Integer(pin_b), PyRep::keyval([("997005", PyRep::Integer(0))]), PyRep::None], &kw, None)
            .await.unwrap_err().code,
        "InvalidCommodityQuantity"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(other_sys_orb), PyRep::Integer(999_999), PyRep::Dict(vec![(PyRep::Integer(997_005), PyRep::Integer(1))]), PyRep::None], &kw, None)
            .await.unwrap_err().code,
        "ColonyNotFound"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(0), PyRep::Integer(999_999), PyRep::Dict(vec![(PyRep::Integer(997_005), PyRep::Integer(1))]), PyRep::None], &kw, None)
            .await.unwrap_err().code,
        "ColonyNotFound"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(other_sys_orb), PyRep::Integer(pin_b), PyRep::Dict(vec![(PyRep::Integer(997_005), PyRep::Integer(1))]), PyRep::None], &kw, None)
            .await.unwrap_err().code,
        "ColonyNotInCurrentSystem"
    );
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = 30_000_144;
            ch.station_id = None;
        }
    });
    sess.station_id = None;
    sess.solar_system_id = Some(30_000_144);
    ctx.sync_session(&mut sess);
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(other_sys_orb), PyRep::Integer(pin_b), PyRep::Dict(vec![(PyRep::Integer(pi_remote_item), PyRep::Integer(1))]), PyRep::None], &kw, None)
            .await.unwrap_err().code,
        "ColocationRequired"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(other_sys_orb), PyRep::Integer(pin_b), PyRep::Dict(vec![(PyRep::Integer(pi_small_item), PyRep::Integer(10))]), PyRep::None], &kw, None)
            .await.unwrap_err().code,
        "InsufficientCommodityQuantity"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(other_sys_orb), PyRep::Integer(pin_b), PyRep::Dict(vec![(PyRep::Integer(997_005), PyRep::Integer(10))]), PyRep::None], &kw, None)
            .await.unwrap_err().code,
        "InsufficientCommodityQuantity"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(other_sys_orb), PyRep::Integer(pin_b), PyRep::None, PyRep::Dict(vec![(PyRep::Integer(999_999), PyRep::Integer(1))])], &kw, None)
            .await.unwrap_err().code,
        "InvalidCommodity"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(other_sys_orb), PyRep::Integer(pin_b), PyRep::None, PyRep::Dict(vec![(PyRep::Integer(997_005), PyRep::Integer(50))])], &kw, None)
            .await.unwrap_err().code,
        "InsufficientCommoditiesForRouting"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(pin_b), PyRep::Dict(vec![(PyRep::Integer(1_000_000_999), PyRep::Integer(1))]), PyRep::None], &kw, None)
            .await.unwrap_err().code,
        "ItemNotFound"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(pin_b), PyRep::Dict(vec![(PyRep::Integer(997_006), PyRep::Integer(1))]), PyRep::None], &kw, None)
            .await.unwrap_err().code,
        "InvalidCommodity"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(pin_b), PyRep::Dict(vec![(PyRep::Integer(3645), PyRep::Integer(1))]), PyRep::None], &kw, None)
            .await.unwrap_err().code,
        "ItemNotFound"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(other_sys_orb), PyRep::Integer(pin_b), PyRep::None, PyRep::Dict(vec![(PyRep::Integer(997_005), PyRep::Integer(i64::from(i32::MAX) + 1))])], &kw, None)
            .await.unwrap_err().code,
        "InvalidCommodityQuantity"
    );
    ctx.db.with_mut_snapshot(|snap| {
        let nid = pi_note_id(char_id, planet_b);
        let net_json = serde_json::json!({
            "pins": [{
                "pin_id": pin_b,
                "type_id": 2256u32,
                "latitude": 0.0_f64,
                "longitude": 0.0_f64,
                "schematic_id": null,
                "cpu_usage": 0.0_f64,
                "pg_usage": 0.0_f64,
                "contents": { "997005": 120_000u64 }
            }],
            "links": [],
            "routes": [],
            "cpu_used": 0.0_f64,
            "cpu_max": 0.0_f64,
            "pg_used": 0.0_f64,
            "pg_max": 0.0_f64
        })
        .to_string();
        snap.owner_notes.insert(
            nid,
            OwnerNoteRecord {
                note_id: nid,
                character_id: -1,
                item_id: planet_b,
                label: format!("pi_net:{char_id}:{planet_b}"),
                note: net_json,
                timestamp_unix: 0,
            },
        );
        snap.planetary_colony_layouts.insert(
            (char_id, planet_b),
            eve_db::PlanetaryColonyLayoutRecord {
                pins: vec![eve_db::PlanetaryPinRecord {
                    pin_id: pin_b,
                    type_id: 2256,
                    latitude: 0.0,
                    longitude: 0.0,
                    schematic_id: None,
                    install_time_unix: None,
                    expiry_time_unix: None,
                    last_cycle_start_unix: None,
                    contents: vec![eve_db::PlanetaryPinContentRecord {
                        type_id: 997_005,
                        amount: 120_000,
                    }],
                }],
                links: Vec::new(),
                routes: Vec::new(),
            },
        );
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.balance = IskCents(0);
        }
    });
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(other_sys_orb), PyRep::Integer(pin_b), PyRep::None, PyRep::Dict(vec![(PyRep::Integer(997_005), PyRep::Integer(100_000))])], &kw, None)
            .await.unwrap_err().code,
        "CustomsOfficeCapacityExceeded"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "invbroker", None, "ImportExportWithPlanet", &[PyRep::Integer(other_sys_orb), PyRep::Integer(pin_b), PyRep::None, PyRep::Dict(vec![(PyRep::Integer(997_005), PyRep::Integer(5_000))])], &kw, None)
            .await.unwrap_err().code,
        "InsufficientFunds"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn insurance_payout_persists_journal_meta_and_emits_get_transactions_crowset() {
    use eve_destiny::{Ball, MovementMode};
    use eve_server::combat::execute_death_pipeline_sync;
    use glam::DVec3;

    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let victim = 90_000_001_i64;
    let attacker = 90_000_002_i64;
    let ship_id = 100_240_001_i64;
    let pos = DVec3::new(5_000.0, 0.0, 0.0);

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: victim,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                insured_payout_isk: 150_000.0,
                ..Default::default()
            },
        );
        snap.item_positions.insert(ship_id, [pos.x, pos.y, pos.z]);
        if let Some(ch) = snap.characters.get_mut(&victim) {
            ch.active_ship_id = ship_id;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
        }
    });
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let cs = ctx.build_ship_combat_state(victim, ship_id, 587);
    sys_handle.try_spawn_ball_with_combat(
        Ball {
            id: ship_id,
            type_id: 587,
            position: pos,
            velocity: DVec3::ZERO,
            max_velocity: 350.0,
            inertia: 2.0,
            mass: 1_100_000.0,
            radius: 40.0,
            speed_fraction: 1.0,
            mode: MovementMode::Stop,
        },
        cs,
    );
    ctx.db
        .acquire_online_lock(1, 9_770, Some(victim), true, ctx.now_unix())
        .expect("acquire online lock for victim");
    let _ = ctx.drain_notifications_for_char(victim);

    let res = execute_death_pipeline_sync(&ctx, sys_id, victim, ship_id, attacker, pos, 1)
        .expect("death pipeline succeeds");
    assert!(res.insurance_payout_isk > 0.0);

    // #731 / #770: Insurance payout records ref_types::INSURANCE with ship typeID as context_id
    // (V24 walletEntryFormat passes referenceID for entryTypeID=19 to evetypes.GetName)
    let has_insurance_journal = ctx.db.with_snapshot(|snap| {
        snap.wallet_journal.iter().any(|entry| {
            entry.character_id == victim
                && entry.amount == IskCents::from_f64_isk(res.insurance_payout_isk)
                && snap
                    .wallet_journal_meta
                    .get(&entry.entry_id)
                    .map(|m| {
                        m.ref_type_id == eve_db::ledger::ref_types::INSURANCE
                            && m.context == eve_db::ledger::JournalContext::Type
                            && m.context_id == 587
                    })
                    .unwrap_or(false)
        })
    });
    assert!(
        has_insurance_journal,
        "insurance payout must persist wallet_journal_meta with ref_types::INSURANCE and ship type_id context (#731, #770)"
    );

    let mut victim_sess = SessionState::new(9_770);
    victim_sess.character_id = Some(victim);
    victim_sess.user_id = Some(victim as u64);
    let tx_res = ctx
        .dispatch_rpc(
            &mut victim_sess,
            "account",
            None,
            "GetTransactions",
            &[],
            &HashMap::new(),
            None,
        )
        .await
        .expect("account.GetTransactions ok");
    let tx_rows = tx_res
        .crowset_rows()
        .expect("expected CRowset from account.GetTransactions");
    assert!(
        tx_rows.iter().any(|r| {
            r.dbrow_get("entryTypeID").and_then(PyRep::as_i64)
                == Some(i64::from(eve_db::ledger::ref_types::INSURANCE))
                && r.dbrow_get("referenceID").and_then(PyRep::as_i64) == Some(587)
        }),
        "account.GetTransactions must emit destroyed ship typeID (587) as referenceID for insurance entryTypeID=19 (#770)"
    );

    let notifs = ctx.drain_notifications_for_char(victim);
    assert!(
        notifs.iter().any(|n| n.event == "OnAccountChange"),
        "insurance payout must emit OnAccountChange (#731)"
    );
    assert!(
        notifs.iter().any(|n| n.event == "OnMailSent"),
        "insurance payout must emit OnMailSent mail notification (#731)"
    );
}
