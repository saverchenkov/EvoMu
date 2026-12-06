//! Authentic Live EVE Client Journey Test Drivers (`journey:*` rows)
//! - `journey:launch_login`: launcher login, SSO token exchange, gateway handshake, character select.
//! - `journey:station_ui`: station hangar view, fitting window, item drag-drop, repair shop.
//! - `journey:undock_navigate`: station undock sequence, space ball creation, navigation alignment, subwarp propulsion, stop command.
//! - `journey:market_trade`: station market orders browse, buy order execution, ISK balance update, item delivered to station hangar.
//! - `journey:pve_combat`: target locking, turret activation, damage application, shield/armor reduction, wreck spawning.
//! - `journey:daily_goals_events`: AIR daily goals display, progress contribution update, claim reward.
//! - `journey:cosmetics_store`: SKINR studio design preview, pattern application, sequencing initiation.

#![forbid(unsafe_code)]

use eve_db::{base64url_encode_no_pad, InventoryFlag, InventoryItemRecord, IskCents, MarketOrderRecord};
use eve_destiny::{Ball, MovementMode};
use eve_dogma::attr_ids;
use eve_machonet::{
    CryptoChallengePacket, CryptoHandshakeResult, CryptoRequestPacket, CryptoServerHandshake,
    HandshakeCommand, HandshakeIdentity, HandshakeStepOutput, MachoHandshakeStateMachine,
    SessionState, VersionExchange,
};
use eve_proto::quasar::{
    encode_bytes_field, encode_varint_field, sha256_bytes, EvePublicRequest, EvePublicResponse,
    GoogleAny, GoogleTimestamp, QuasarMessage, TYPE_GOOGLEAPIS_PREFIX, WireMessage,
};
use eve_proto::PyRep;
use eve_server::quasar_gateway::STATUS_OK;
use eve_server::router::ServerContext;
use eve_server::services::combat_crimewatch::dispatch_combat_rpc;
use eve_server::services::quasar_daily_goals::DailyGoalTemplate;
use glam::DVec3;
use std::collections::HashMap;
use std::sync::Arc;

pub(crate) fn dict_get<'a>(rep: &'a PyRep, key: &str) -> Option<&'a PyRep> {
    match rep {
        PyRep::KeyVal(m) => m.get(key),
        PyRep::Dict(entries) => entries.iter().find_map(|(k, v)| (k.as_str() == Some(key)).then_some(v)),
        PyRep::DBRow { columns, .. } => columns.iter().find_map(|(k, v)| (k == key).then_some(v)),
        _ => None,
    }
}

fn bound_id_of(rep: &PyRep) -> u64 {
    eve_testkit::client_harness::extract_bound_id_from_wire_rep(rep)
        .expect("bound ID moniker")
}

fn listed_item_ids(rep: &PyRep) -> Vec<i64> {
    if let PyRep::ObjectEx { list, .. } = rep {
        let mut ids: Vec<i64> = list
            .iter()
            .filter_map(|row| match row {
                PyRep::DBRow { columns, .. } => columns.iter().find(|(n, _)| n == "itemID").and_then(|(_, v)| v.as_i64()),
                _ => None,
            })
            .collect();
        ids.sort_unstable();
        ids
    } else {
        Vec::new()
    }
}

pub(crate) async fn call_rpc(ctx: &ServerContext, sess: &mut SessionState, service: &str, method: &str, args: &[PyRep]) -> Result<PyRep, eve_proto::BridgeRpcError> {
    ctx.dispatch_rpc(sess, service, None, method, args, &HashMap::new(), None).await
}

fn extract_response_proto(rep: &PyRep) -> EvePublicResponse {
    if let PyRep::KeyVal(entries) = rep {
        for (k, v) in entries {
            if k == "response_proto" {
                if let PyRep::Bytes(b) = v {
                    return EvePublicResponse::decode_proto(b).expect("decode EvePublicResponse");
                }
            }
        }
    }
    panic!("Expected KeyVal containing response_proto, got {rep:?}");
}

async fn quasar_rpc(ctx: &ServerContext, sess: &mut SessionState, type_url: &str, payload_value: Vec<u8>) -> EvePublicResponse {
    let req = EvePublicRequest {
        issued: Some(GoogleTimestamp { seconds: ctx.now_unix() as i64, nanos: 0 }),
        correlation_uuid: b"jrn-test-corr-01".to_vec(),
        payload: Some(GoogleAny {
            type_url: if type_url.starts_with(TYPE_GOOGLEAPIS_PREFIX) { type_url.to_string() } else { format!("{TYPE_GOOGLEAPIS_PREFIX}{type_url}") },
            value: payload_value,
        }),
        external_origin: "eve-client".into(),
        application_instance_uuid: b"app-jrn-test-001".to_vec(),
        authoritative_context: None,
        trace_context: None,
    };
    let rep = ctx
        .dispatch_rpc(sess, "publicGatewaySvc", None, "SendRequest", &[PyRep::Bytes(req.encode_proto())], &HashMap::new(), None)
        .await
        .expect("SendRequest");
    extract_response_proto(&rep)
}

fn make_uuid_request(uuid: [u8; 16]) -> Vec<u8> {
    let (mut out, mut id_bytes) = (Vec::new(), Vec::new());
    encode_bytes_field(1, &uuid, &mut id_bytes);
    encode_bytes_field(1, &id_bytes, &mut out);
    out
}

fn make_admin_progress(uuid: [u8; 16], delta: u64) -> Vec<u8> {
    let (mut out, mut id_bytes) = (Vec::new(), Vec::new());
    encode_bytes_field(1, &uuid, &mut id_bytes);
    encode_bytes_field(1, &id_bytes, &mut out);
    encode_varint_field(3, delta, &mut out);
    out
}

#[tokio::test]
async fn test_journey_launch_login() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    crate::common::pin_clock(&ctx);
    ctx.seed_demo_world_fixtures();

    let (sso_user, sso_pass) = ("demo", "demo-secret");
    let code_verifier = "0123456789abcdef0123456789abcdef0123456789abcdef";
    let code_challenge = base64url_encode_no_pad(&sha256_bytes(code_verifier.as_bytes()));
    let auth_code = ctx
        .db
        .authorize_pkce(
            sso_user, sso_pass, 90_000_001, "evomu-launcher",
            "http://localhost:8080/callback", vec!["esi-skills.read_skills.v1".into()],
            &code_challenge, "S256", ctx.now_unix(),
        )
        .expect("authorize_pkce must succeed");

    let bundle = ctx
        .db
        .exchange_pkce_code(&auth_code, "evomu-launcher", code_verifier, ctx.now_unix())
        .expect("exchange_pkce_code must succeed");
    assert!(!bundle.access_token.is_empty(), "SSO access token must be non-empty");
    assert!(bundle.expires_in > 0, "SSO token must have positive expiry");

    let mut sess = SessionState::new(31_001);
    let sso_login = call_rpc(
        &ctx, &mut sess, "authentication", "Login",
        &[PyRep::String("__sso__".into()), PyRep::String(bundle.access_token.clone())],
    ).await.expect("SSO Login must succeed");
    assert!(matches!(sso_login, PyRep::KeyVal(_)), "Login must return KeyVal context");
    assert!(sess.is_authenticated(), "Session must be authenticated after SSO Login");
    assert_eq!(sess.user_id, Some(1), "Demo user ID 1 must be set in session");

    let user_token = call_rpc(&ctx, &mut sess, "userSvc", "GetUserToken", &[]).await.expect("GetUserToken");
    let PyRep::String(user_token_str) = user_token else {
        panic!("GetUserToken must return a String JWT");
    };
    let verified = ctx
        .db
        .verify_quasar_bearer_jwt(&user_token_str, ctx.now_unix())
        .expect("GetUserToken must return valid signed JWT");
    assert_eq!(verified.user_id, 1, "GetUserToken JWT must bind to user_id 1");

    let mut hm = MachoHandshakeStateMachine::new(VersionExchange::default(), 1, 5001, 7001);
    assert!(!hm.is_authenticated(), "Handshake starts unauthenticated");
    let step1 = hm.step(&VersionExchange::default().to_pyrep()).expect("step version exchange");
    assert!(matches!(step1, HandshakeStepOutput::SendFramesAndContinue(_)));

    let crypto_req = HandshakeCommand::CryptoRequest(CryptoRequestPacket::placebo());
    let step2 = hm.step(&crypto_req.to_pyrep()).expect("step crypto request");
    assert!(matches!(step2, HandshakeStepOutput::SendFramesAndContinue(_)));

    let chal = CryptoChallengePacket::new_password_login("demo", "demo-secret");
    let step3 = hm.step(&chal.to_pyrep()).expect("step challenge packet");
    assert!(matches!(step3, HandshakeStepOutput::NeedsAuthentication(_)));

    let identity = HandshakeIdentity {
        user_id: 1, role: 1, language_id: "EN".into(), user_type: 30,
        address: "127.0.0.1".into(), access_token: Some(bundle.access_token), computer_hash: None,
    };
    let frames = hm.complete_challenge(&chal, Ok(identity), 1).expect("complete challenge");
    let srv_hs = CryptoServerHandshake::from_pyrep(&frames[1]).expect("parse server handshake");
    let res_pkt = CryptoHandshakeResult::for_server_challenge(&srv_hs.server_challenge);
    let final_step = hm.step(&res_pkt.to_pyrep()).expect("step final result");
    assert!(matches!(final_step, HandshakeStepOutput::Authenticated { .. }));
    assert!(hm.is_authenticated(), "Macho handshake machine is complete");

    let sub_rep = call_rpc(&ctx, &mut sess, "publicGatewaySvc", "Subscribe", &[]).await.expect("publicGatewaySvc.Subscribe");
    assert_eq!(dict_get(&sub_rep, "subscribed"), Some(&PyRep::Bool(true)), "Quasar subscription must be active");
    let app_uuid = dict_get(&sub_rep, "application_instance_uuid");
    assert!(matches!(app_uuid, Some(PyRep::Bytes(b)) if b.len() == 16), "Must provide 16-byte application uuid");

    let chars_rep = call_rpc(&ctx, &mut sess, "charUnboundMgr", "GetCharactersToSelect", &[]).await.expect("GetCharactersToSelect");
    assert!(chars_rep.is_crowset(), "GetCharactersToSelect must return CRowset");
    let char_rows = chars_rep.crowset_rows().expect("GetCharactersToSelect CRowset rows");
    assert!(!char_rows.is_empty(), "Demo account must have at least 1 character");
    let char_id = 90_000_001i64;
    let found = char_rows.iter().any(|r| r.dbrow_get("characterID") == Some(&PyRep::Integer(char_id)));
    assert!(found, "Character 90000001 must be present in GetCharactersToSelect");
    let sel_rep = call_rpc(&ctx, &mut sess, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(char_id)]).await.expect("SelectCharacterID");
    assert!(matches!(sel_rep, PyRep::KeyVal(_) | PyRep::Dict(_)), "SelectCharacterID must return character context");
    assert_eq!(sess.character_id, Some(char_id), "Character ID must be bound to session");
    assert_eq!(sess.station_id, Some(60_003_760), "Character must be located docked in Jita IV-4");
    assert_eq!(sess.solar_system_id, Some(30_000_142), "Session must be bound to Jita solar system");
    assert_eq!(sess.ship_id, Some(100_000_001), "Active ship must be 100000001 (Rifter)");
}

#[tokio::test]
async fn test_journey_station_ui() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    crate::common::pin_clock(&ctx);
    let mut sess = SessionState::new(31_002);
    crate::common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    call_rpc(&ctx, &mut sess, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(90_000_001)]).await.expect("SelectCharacterID");

    let (station_id, ship_id) = (60_003_760i64, 100_000_001i64);
    let kw = HashMap::new();

    let hangar_bind = ctx.dispatch_rpc(
        &mut sess, "invbroker", None, "MachoBindObject",
        &[PyRep::Tuple(vec![PyRep::Integer(station_id), PyRep::Integer(15)]), PyRep::None], &kw, None,
    ).await.expect("invbroker MachoBindObject station");
    let PyRep::Tuple(hangar_tuple) = hangar_bind else { panic!("MachoBindObject must return 2-tuple"); };
    let mgr_bid = bound_id_of(&hangar_tuple[0]);
    let hangar = ctx.dispatch_rpc(&mut sess, "invbroker", Some(mgr_bid), "GetInventory", &[PyRep::Integer(10_004), PyRep::None], &kw, None).await.expect("GetInventory(containerHangar)");
    let hangar_bid = bound_id_of(&hangar);
    let hangar_list = ctx.dispatch_rpc(&mut sess, "invbroker", Some(hangar_bid), "List", &[], &kw, None).await.expect("hangar List");
    let hangar_ids = listed_item_ids(&hangar_list);
    assert!(!hangar_ids.is_empty(), "Station hangar must contain seeded items");
    assert!(hangar_ids.contains(&ship_id), "Station hangar must contain active ship");
    assert!(hangar_ids.contains(&100_000_008), "Station hangar must contain Tritanium");

    let ship_dogma_bind = ctx.dispatch_rpc(
        &mut sess, "dogmaIM", None, "MachoBindObject",
        &[PyRep::Integer(ship_id), PyRep::Tuple(vec![PyRep::String("GetShipAttributes".into()), PyRep::Tuple(vec![]), PyRep::Dict(vec![])])],
        &kw, None,
    ).await.expect("dogmaIM MachoBindObject ship");
    let PyRep::Tuple(dogma_tuple) = ship_dogma_bind else { panic!("dogmaIM MachoBindObject must return 2-tuple"); };
    let PyRep::Dict(attrs) = &dogma_tuple[1] else { panic!("GetShipAttributes must return Dict"); };
    assert!(!attrs.is_empty(), "Ship attributes dictionary must not be empty");
    let has_cpu = attrs.iter().any(|(k, _)| k.as_str() == Some("cpuOutput") || k.as_i64() == Some(attr_ids::CPU_OUTPUT as i64));
    let has_pg = attrs.iter().any(|(k, _)| k.as_str() == Some("powerOutput") || k.as_i64() == Some(attr_ids::POWER_OUTPUT as i64));
    assert!(has_cpu && has_pg, "Ship attributes must provide CPU and Powergrid outputs");

    let module_id = 100_000_003i64;
    call_rpc(&ctx, &mut sess, "invbroker", "Add", &[PyRep::Integer(module_id), PyRep::Integer(ship_id), PyRep::Integer(InventoryFlag::MedSlot0 as i64)])
        .await.expect("Fit 1MN Afterburner into MedSlot0");
    ctx.db.with_snapshot(|snap| {
        let it = snap.items.get(&module_id).expect("item 100000003 in DB");
        assert_eq!(it.location_id, ship_id, "Fitted module location must be active ship");
        assert_eq!(it.flag, InventoryFlag::MedSlot0, "Module flag must be MedSlot0");
    });

    call_rpc(&ctx, &mut sess, "invbroker", "Add", &[PyRep::Integer(module_id), PyRep::Integer(station_id), PyRep::Integer(InventoryFlag::Hangar as i64)])
        .await.expect("Drag module back into station hangar");
    ctx.db.with_snapshot(|snap| {
        let it = snap.items.get(&module_id).expect("item 100000003 in DB");
        assert_eq!(it.location_id, station_id);
        assert_eq!(it.flag, InventoryFlag::Hangar);
    });

    ctx.db.with_mut_snapshot(|snap| {
        let ship_rec = snap.items.get_mut(&ship_id).expect("ship item in DB");
        ship_rec.dynamic_attributes.insert(attr_ids::DAMAGE, 120.0);
        ship_rec.dynamic_attributes.insert(attr_ids::ARMOR_DAMAGE, 180.0);
    });

    let quote_rep = call_rpc(&ctx, &mut sess, "repairSvc", "GetDamagedModulesAndRepairCost", &[PyRep::Integer(ship_id)])
        .await.expect("GetDamagedModulesAndRepairCost");
    let total_dmg = dict_get(&quote_rep, "totalDamagedHP").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let cost_isk = dict_get(&quote_rep, "repairCostISK").and_then(|v| v.as_f64()).unwrap_or(0.0);
    assert_eq!(total_dmg, 300.0, "Total damaged HP must equal 120 + 180");
    assert_eq!(cost_isk, 150_000.0, "Repair cost must be 300 HP * 500 ISK/HP");

    let bal_before = ctx.db.get_character(90_000_001).unwrap().balance;
    let rep_res = call_rpc(&ctx, &mut sess, "repairSvc", "RepairAll", &[]).await.expect("RepairAll");
    assert_eq!(dict_get(&rep_res, "repaired"), Some(&PyRep::Bool(true)), "RepairAll must report repaired == true");

    ctx.db.with_snapshot(|snap| {
        let ship_rec = snap.items.get(&ship_id).expect("ship item in DB");
        let dmg = ship_rec.dynamic_attributes.get(&attr_ids::DAMAGE).copied().unwrap_or(0.0);
        let arm_dmg = ship_rec.dynamic_attributes.get(&attr_ids::ARMOR_DAMAGE).copied().unwrap_or(0.0);
        assert_eq!(dmg, 0.0, "Hull damage must be cleared to 0");
        assert_eq!(arm_dmg, 0.0, "Armor damage must be cleared to 0");
    });
    let bal_after = ctx.db.get_character(90_000_001).unwrap().balance;
    assert_eq!(bal_before.0 - bal_after.0, IskCents::from_isk(150_000).0, "Balance must be deducted by repair cost");
}

#[tokio::test]
async fn test_journey_undock_navigate() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    crate::common::pin_clock(&ctx);
    let mut sess = SessionState::new(31_003);
    crate::common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    call_rpc(&ctx, &mut sess, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(90_000_001)]).await.expect("SelectCharacterID");

    let (ship_id, sys_id) = (100_000_001i64, 30_000_142u32);
    let mut undock_kw = HashMap::new();
    undock_kw.insert("onlineModules".into(), PyRep::Bool(true));

    let undock_res = ctx.dispatch_rpc(&mut sess, "ship", None, "Undock", &[PyRep::Integer(ship_id), PyRep::Bool(false)], &undock_kw, None).await.expect("ship.Undock");
    assert_eq!(dict_get(&undock_res, "shipID"), Some(&PyRep::Integer(ship_id)), "ship.Undock must return active shipID");
    assert_eq!(dict_get(&undock_res, "solarSystemID"), Some(&PyRep::Integer(sys_id as i64)), "ship.Undock must return destination solarSystemID");
    assert_eq!(sess.station_id, None, "Session station_id must be None in space");
    assert_eq!(sess.solar_system_id, Some(sys_id), "Session solar_system_id must be Jita");
    assert_eq!(sess.ship_id, Some(ship_id));

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let ball_opt = sys_handle.get_ball_snapshot(ship_id).await.expect("get_ball_snapshot");
    assert!(ball_opt.is_some(), "Ship space ball must exist in system");
    let (_, ball) = ball_opt.unwrap();
    assert_eq!(ball.id, ship_id);
    assert_eq!(ball.type_id, 587, "Space ball type must match Rifter (587)");
    assert!(ball.radius > 0.0, "Ball radius must be positive");
    assert_eq!(ball.speed_fraction, 1.0);
    assert!(matches!(ball.mode, MovementMode::GotoDirection { .. }));

    let beyonce_id = dict_get(&undock_res, "beyonceBoundID")
        .and_then(|v| v.as_i64())
        .map(|v| v as u64)
        .unwrap_or_else(|| ctx.bind_object(&mut sess, "beyonce", sys_id as i64).unwrap());

    let celestial_id = 40_009_077i64;
    let align_res = ctx.dispatch_rpc(&mut sess, "beyonce", Some(beyonce_id), "CmdAlignTo", &[PyRep::Integer(celestial_id)], &undock_kw, None).await.expect("CmdAlignTo");
    assert!(matches!(align_res, PyRep::Integer(_) | PyRep::None | PyRep::Bool(_)), "CmdAlignTo must complete");
    let _ = sys_handle.tick().await;
    let (_, ball_align) = sys_handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert!(matches!(ball_align.mode, MovementMode::GotoDirection { .. } | MovementMode::Follow { .. }), "Ship must be aligned towards target celestial vector");

    let speed_res = ctx.dispatch_rpc(&mut sess, "beyonce", Some(beyonce_id), "CmdSetSpeedFraction", &[PyRep::Real(1.0)], &undock_kw, None).await.expect("CmdSetSpeedFraction");
    assert!(matches!(speed_res, PyRep::Integer(_) | PyRep::None | PyRep::Bool(_)));

    for _ in 0..5 {
        ctx.advance_secs(1);
        let _ = sys_handle.tick().await;
    }
    let (_, ball_moving) = sys_handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert_eq!(ball_moving.speed_fraction, 1.0);
    assert!(ball_moving.velocity.length() > 50.0, "Ship must have subwarp propulsion velocity");

    let stop_res = ctx.dispatch_rpc(&mut sess, "beyonce", Some(beyonce_id), "CmdStop", &[], &undock_kw, None).await.expect("CmdStop");
    assert!(matches!(stop_res, PyRep::Integer(_) | PyRep::None | PyRep::Bool(_)));

    for _ in 0..8 {
        ctx.advance_secs(1);
        let _ = sys_handle.tick().await;
    }
    let (_, ball_stopped) = sys_handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert_eq!(ball_stopped.mode, MovementMode::Stop, "Movement mode must transition to Stop");
    assert_eq!(ball_stopped.speed_fraction, 0.0, "Speed fraction must be 0.0 after CmdStop");
}

#[tokio::test]
async fn test_journey_market_trade() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    crate::common::pin_clock(&ctx);
    let mut sess = SessionState::new(31_004);
    crate::common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    call_rpc(&ctx, &mut sess, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(90_000_001)]).await.expect("SelectCharacterID");

    let (station_id, sys_id, buyer_id, seller_id, item_type_id) = (60_003_760i64, 30_000_142u32, 90_000_001i64, 90_000_002i64, 34u32);
    let order_id = 880_001i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.market_orders.insert(
            order_id,
            MarketOrderRecord {
                order_id, owner_id: seller_id, station_id, region_id: 10_000_002,
                type_id: item_type_id, is_bid: false, price: IskCents::from_isk(5),
                vol_entered: 1_000, vol_remaining: 1_000, min_volume: 1, is_npc: false, escrow: IskCents(0),
            },
        );
    });

    let orders_rep = call_rpc(&ctx, &mut sess, "marketProxy", "GetOrders", &[PyRep::Integer(item_type_id as i64)]).await.expect("GetOrders");
    let orders_unwrapped = eve_testkit::client_contract::unwrap_envelope(&orders_rep, false);
    let PyRep::Tuple(ref books) = orders_unwrapped else { panic!("GetOrders must return (sells, buys) Tuple"); };
    assert_eq!(books.len(), 2);
    let sell_rows = books[0].crowset_rows().expect("GetOrders sells CRowset");
    let found_order = sell_rows.iter().find(|o| o.dbrow_get("orderID") == Some(&PyRep::Integer(order_id)));
    assert!(found_order.is_some(), "Resting sell order must be browsable on the market");

    let asks_rep = call_rpc(&ctx, &mut sess, "marketProxy", "GetSystemAsks", &[PyRep::Integer(sys_id as i64), PyRep::List(vec![PyRep::Integer(item_type_id as i64)])]).await.expect("GetSystemAsks");
    assert!(asks_rep.is_cindexed_rowset(), "GetSystemAsks must return CIndexedRowset");

    let buyer_bal_before = ctx.db.get_character(buyer_id).unwrap().balance;
    let seller_bal_before = ctx.db.get_character(seller_id).unwrap().balance;
    let buy_order_spec = PyRep::keyval([
        ("stationID", PyRep::Integer(station_id)),
        ("typeID", PyRep::Integer(item_type_id as i64)),
        ("quantity", PyRep::Integer(600)),
        ("price", PyRep::Real(5.0)),
        ("orderRange", PyRep::Integer(-1)),
        ("minVolume", PyRep::Integer(1)),
        ("duration", PyRep::Integer(0)),
    ]);
    let buy_rep = call_rpc(&ctx, &mut sess, "marketProxy", "BuyMultipleItems", &[PyRep::Integer(station_id), PyRep::List(vec![buy_order_spec])]).await.expect("BuyMultipleItems");

    let purchased_cnt = dict_get(&buy_rep, "purchasedCount").and_then(|v| v.as_i64()).unwrap_or(0);
    let total_qty = dict_get(&buy_rep, "totalQuantity").and_then(|v| v.as_i64()).unwrap_or(0);
    let total_cost = dict_get(&buy_rep, "totalCostISK").and_then(|v| v.as_f64()).unwrap_or(0.0);
    assert_eq!(purchased_cnt, 1, "Must purchase exactly 1 order");
    assert_eq!(total_qty, 600, "Purchased quantity must equal 600");
    assert_eq!(total_cost, 3_000.0, "Total cost must equal 600 * 5.00 = 3,000 ISK");

    let buyer_bal_after = ctx.db.get_character(buyer_id).unwrap().balance;
    let seller_bal_after = ctx.db.get_character(seller_id).unwrap().balance;
    assert!(buyer_bal_after.0 < buyer_bal_before.0, "Buyer balance must decrease after purchase");
    assert!(seller_bal_after.0 > seller_bal_before.0, "Seller balance must increase after filled sell order");
    ctx.db.with_snapshot(|snap| {
        let buyer_entry = snap.wallet_journal.iter().find(|e| e.character_id == buyer_id && e.entry_type == "MarketTransaction");
        assert!(buyer_entry.is_some(), "Buyer wallet journal must contain MarketTransaction entry");
    });

    let has_purchased_item = ctx.db.with_snapshot(|snap| {
        snap.items.values().any(|it| it.owner_id == buyer_id && it.location_id == station_id && it.flag == InventoryFlag::Hangar && it.type_id == item_type_id)
    });
    assert!(has_purchased_item, "Purchased item must be delivered to station hangar");
}

#[tokio::test]
async fn test_journey_pve_combat() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    crate::common::pin_clock(&ctx);
    let (char_id, ship_id, sys_id, turret_mod_id, ammo_item_id) = (90_000_001i64, 100_000_001i64, 30_000_142u32, 200_501i64, 200_502i64);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(
            turret_mod_id,
            InventoryItemRecord {
                item_id: turret_mod_id, type_id: 486, owner_id: char_id, location_id: ship_id,
                flag: InventoryFlag::HiSlot0, quantity: 1, singleton: true, version: 1,
                dynamic_attributes: HashMap::new(), source_mutaplasmid_id: None,
                insured_payout_isk: 0.0, is_blueprint_copy: false, blueprint_runs_remaining: None,
            },
        );
        snap.items.insert(
            ammo_item_id,
            InventoryItemRecord {
                item_id: ammo_item_id, type_id: 185, owner_id: char_id, location_id: ship_id,
                flag: InventoryFlag::HiSlot0, quantity: 100, singleton: false, version: 1,
                dynamic_attributes: HashMap::new(), source_mutaplasmid_id: None,
                insured_payout_isk: 0.0, is_blueprint_copy: false, blueprint_runs_remaining: None,
            },
        );
    });

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let ship_ball = Ball {
        id: ship_id, type_id: 587, position: DVec3::ZERO, velocity: DVec3::ZERO,
        max_velocity: 350.0, inertia: 2.0, mass: 1_000_000.0, radius: 40.0,
        speed_fraction: 0.0, mode: MovementMode::Stop,
    };
    let _ = sys_handle.spawn_ball_with_combat(ship_ball, ctx.build_type_combat_state(587)).await;

    let target_id = 500_050i64;
    let mut target_cs = ctx.build_type_combat_state(587);
    (target_cs.shield_hp, target_cs.max_shield_hp) = (100.0, 100.0);
    (target_cs.armor_hp, target_cs.max_armor_hp) = (80.0, 80.0);
    (target_cs.structure_hp, target_cs.max_structure_hp) = (60.0, 60.0);
    let target_ball = Ball {
        id: target_id, type_id: 587, position: DVec3::new(1_500.0, 0.0, 0.0), velocity: DVec3::ZERO,
        max_velocity: 150.0, inertia: 1.0, mass: 1_000_000.0, radius: 40.0,
        speed_fraction: 0.0, mode: MovementMode::Stop,
    };
    let _ = sys_handle.spawn_ball_with_combat(target_ball, target_cs).await;

    let mut sess = SessionState::new(31_005);
    (sess.user_id, sess.character_id, sess.corporation_id, sess.solar_system_id, sess.ship_id, sess.station_id) =
        (Some(1), Some(char_id), Some(1_000_170), Some(sys_id), Some(ship_id), None);

    let kw = HashMap::new();
    let lock_res = ctx.dispatch_rpc(&mut sess, "dogmaIM", None, "AddTarget", &[PyRep::Integer(target_id)], &kw, None).await.expect("AddTarget");
    assert_eq!(lock_res, PyRep::Tuple(vec![PyRep::Integer(1), PyRep::List(Vec::new())]));

    for _ in 0..4 {
        ctx.advance_secs(1);
        let _ = sys_handle.tick().await;
    }

    let targets_rep = ctx.dispatch_rpc(&mut sess, "dogmaIM", None, "GetTargets", &[], &kw, None).await.expect("GetTargets");
    let PyRep::List(targets_list) = targets_rep else { panic!("GetTargets must return List"); };
    assert!(targets_list.contains(&PyRep::Integer(target_id)), "Locked target must be present in GetTargets");

    ctx.set_invention_roll_override(Some(0.50));
    let fire_res = dispatch_combat_rpc(&ctx, &mut sess, "dogmaIM", "Activate", &[PyRep::Integer(turret_mod_id), PyRep::Integer(target_id)], &kw).await.expect("Turret Activate");
    let dmg = dict_get(&fire_res, "appliedDamage").and_then(|v| v.as_f64()).unwrap_or(0.0);
    assert!(dmg > 0.0, "Turret activation must apply damage (> 0.0)");

    let rem_ammo = ctx.db.with_snapshot(|snap| snap.items[&ammo_item_id].quantity);
    assert_eq!(rem_ammo, 99, "Firing turret must consume 1 projectile ammo");

    let target_cs_after = sys_handle.get_combat_state(target_id).await.unwrap().unwrap();
    assert!(target_cs_after.shield_hp < 100.0, "Target shield HP must be reduced by applied damage");

    ctx.set_invention_roll_override(Some(0.001));
    let mut kill_res = None;
    for _ in 0..4 {
        // Rate of fire: the turret can only be re-activated once its running cycle has ended.
        for _ in 0..30 {
            if !sys_handle.has_module_cycle(ship_id, turret_mod_id).await && !ctx.is_module_in_reactivation_delay(ship_id, turret_mod_id) {
                break;
            }
            let _ = sys_handle.step_manual(1.0).await;
            ctx.advance_secs(1);
        }
        let res = dispatch_combat_rpc(&ctx, &mut sess, "dogmaIM", "Activate", &[PyRep::Integer(turret_mod_id), PyRep::Integer(target_id)], &kw).await.expect("Subsequent Activate");
        if dict_get(&res, "destroyed") == Some(&PyRep::Bool(true)) {
            kill_res = Some(res);
            break;
        }
    }
    let kill_dict = kill_res.expect("Target must be destroyed on lethal damage");
    assert_eq!(dict_get(&kill_dict, "destroyed"), Some(&PyRep::Bool(true)), "Destroyed flag must be true");

    let wreck_id = dict_get(&kill_dict, "wreckItemID").and_then(|v| v.as_i64()).expect("wreckItemID must be returned");
    assert!(wreck_id > 0, "Wreck item ID must be positive");

    let wreck_ball_opt = sys_handle.get_ball_snapshot(wreck_id).await.expect("get_ball_snapshot wreck");
    assert!(wreck_ball_opt.is_some(), "Wreck space ball must exist in system ballpark");

    ctx.db.with_snapshot(|snap| {
        let wreck_item = snap.items.get(&wreck_id).expect("wreck item in DB");
        assert_eq!(wreck_item.location_id, sys_id as i64, "Wreck location must be solar system");
        assert_eq!(wreck_item.type_id, 26550, "Wreck item type must match Minmatar Frigate Wreck (26550)");
    });
}

#[tokio::test]
async fn test_journey_daily_goals_events() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    crate::common::pin_clock(&ctx);
    let mut sess = SessionState::new(31_006);
    (sess.user_id, sess.character_id, sess.corporation_id, sess.solar_system_id, sess.role) =
        (Some(1), Some(90_000_001), Some(1_000_170), Some(30_000_142), eve_machonet::service_roles::ROLE_GM_DEFAULT);

    let goal_target = DailyGoalTemplate {
        uuid: [0x44, 0x47, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
        name_message: "ui_daily_goal_kill_npcs".into(),
        description_message: "ui_daily_goal_kill_npcs_desc".into(),
        name_message_id: 659_201,
        description_message_id: 659_204,
        help_text_message_id: 659_203,
        assigner_corporation_id: 1_000_414,
        category: 1,
        career: 1,
        target: 25,
        isk_reward: 500_000,
        evermarks_reward: 500,
        sp_reward: 2_500.0,
        completion_cost_isk: None,
        completion_cost_evermarks: Some(2_500),
    };
    ctx.quasar_gateway.progression.daily_goals.configure_template(goal_target.clone());

    let all_current_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.GetAllCurrentRequest", Vec::new()).await;
    assert_eq!(all_current_rsp.status_code, STATUS_OK, "GetAllCurrentRequest must return 200 OK");
    assert_eq!(all_current_rsp.payload.as_ref().unwrap().normalized_type_name(), "eve_public.dailygoal.api.GetAllCurrentResponse");

    let goal_uuid = goal_target.uuid;
    let req_uuid_payload = make_uuid_request(goal_uuid);
    let single_goal_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.GetRequest", req_uuid_payload.clone()).await;
    assert_eq!(single_goal_rsp.status_code, STATUS_OK, "GetRequest for goal UUID must return 200 OK");

    let prog_payload = make_admin_progress(goal_uuid, goal_target.target);
    let prog_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.admin.ProgressRequest", prog_payload).await;
    assert_eq!(prog_rsp.status_code, STATUS_OK, "ProgressRequest must return 200 OK");

    let progress_check_rsp = quasar_rpc(&ctx, &mut sess, "eve.dailygoal.api.GetProgressRequest", req_uuid_payload.clone()).await;
    assert_eq!(progress_check_rsp.status_code, STATUS_OK, "GetProgressRequest must return 200 OK");

    let bal_before_redeem = ctx.db.get_character(90_000_001).unwrap().balance;
    let redeem_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.RedeemRequest", req_uuid_payload.clone()).await;
    assert_eq!(redeem_rsp.status_code, STATUS_OK, "RedeemRequest must return 200 OK");

    let bal_after_redeem = ctx.db.get_character(90_000_001).unwrap().balance;
    assert_eq!(
        bal_after_redeem.0 - bal_before_redeem.0,
        IskCents::from_isk(goal_target.isk_reward).0,
        "Claiming daily goal reward must credit reward ISK to character"
    );

    let ent_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.GetAllCompletedWithEntitlementsRequest", Vec::new()).await;
    assert_eq!(ent_rsp.status_code, STATUS_OK, "GetAllCompletedWithEntitlementsRequest must return 200 OK");
}

#[tokio::test]
async fn test_journey_cosmetics_store() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    crate::common::pin_clock(&ctx);
    let (char_id, ship_id, ship_type_id, skin_lic_id) = (90_000_001i64, 100_000_001i64, 587u32, 34_748u32);

    let mut sess = SessionState::new(31_007);
    (sess.user_id, sess.character_id, sess.corporation_id, sess.solar_system_id, sess.ship_id, sess.station_id) =
        (Some(1), Some(char_id), Some(1_000_170), Some(30_000_142), Some(ship_id), Some(60_003_760));

    ctx.db.with_mut_snapshot(|s| {
        s.skills.entry(char_id).or_default().insert(
            81_370,
            eve_db::TrainedSkillRecord {
                type_id: 81_370,
                level: 1,
                skill_points: 250.0,
            },
        );
    });

    let mut draft_body = Vec::new();
    encode_bytes_field(1, b"skinr-custom-design-01", &mut draft_body);

    let save_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.cosmetic.ship.skin.thirdparty.draft.api.SaveRequest", draft_body).await;
    assert_eq!(save_rsp.status_code, STATUS_OK, "SKINR SaveRequest must return 200 OK");
    let save_payload = save_rsp.payload.expect("SaveResponse payload");
    let save_wm = WireMessage::decode(&save_payload.value).expect("decode SaveResponse");
    let id_field = save_wm.fields.iter().find(|f| f.field_number == 1).expect("draft id field");
    let mut get_body = Vec::new();
    encode_bytes_field(1, id_field.value.as_bytes().unwrap(), &mut get_body);

    let get_draft_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.cosmetic.ship.skin.thirdparty.draft.api.GetRequest", get_body).await;
    assert_eq!(get_draft_rsp.status_code, STATUS_OK, "SKINR GetRequest must return 200 OK");

    let all_saved_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.cosmetic.ship.skin.thirdparty.draft.api.GetAllSavedRequest", Vec::new()).await;
    assert_eq!(all_saved_rsp.status_code, STATUS_OK, "SKINR GetAllSavedRequest must return 200 OK");

    let lic_item_id = 450_001i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            lic_item_id,
            InventoryItemRecord {
                item_id: lic_item_id, type_id: skin_lic_id, owner_id: char_id, location_id: 60_003_760,
                flag: InventoryFlag::Hangar, quantity: 1, singleton: true, version: 1,
                dynamic_attributes: HashMap::new(), source_mutaplasmid_id: None,
                insured_payout_isk: 0.0, is_blueprint_copy: false, blueprint_runs_remaining: None,
            },
        );
    });

    let act_rep = call_rpc(&ctx, &mut sess, "shipCosmeticsMgr", "ActivateSkinLicense", &[PyRep::Integer(skin_lic_id as i64)]).await.expect("ActivateSkinLicense");
    assert!(matches!(act_rep, PyRep::KeyVal(_) | PyRep::Dict(_)), "ActivateSkinLicense must return licence info");

    let expected_skin_id = ctx.sde.skin_licenses.get(&skin_lic_id).expect("34748 in SDE").skin_id;
    let apply_rep = call_rpc(&ctx, &mut sess, "shipCosmeticsMgr", "ApplySkinToShip", &[PyRep::Integer(ship_type_id as i64), PyRep::Integer(skin_lic_id as i64)]).await.expect("ApplySkinToShip");
    assert!(matches!(apply_rep, PyRep::KeyVal(_) | PyRep::Dict(_)), "ApplySkinToShip must return application receipt");
    assert_eq!(dict_get(&apply_rep, "shipID"), Some(&PyRep::Integer(ship_id)));
    assert_eq!(dict_get(&apply_rep, "skinID"), Some(&PyRep::Integer(expected_skin_id as i64)));

    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.applied_ship_skins.get(&ship_id), Some(&expected_skin_id), "Applied ship skin in DB must store canonical SDE skin_id");
    });

    let pricing_rsp = quasar_rpc(&ctx, &mut sess, "eve.cosmetic.ship.skin.thirdparty.sequencing.api.GetTierPricingRequest", Vec::new()).await;
    assert_eq!(pricing_rsp.status_code, STATUS_OK, "GetTierPricingRequest must return 200 OK");
    assert_eq!(pricing_rsp.payload.as_ref().unwrap().normalized_type_name(), "eve.cosmetic.ship.skin.thirdparty.sequencing.api.GetTierPricingResponse");

    let cid = sess.character_id.unwrap();
    ctx.db.with_mut_snapshot(|s| {
        if let Some(ch) = s.characters.get_mut(&cid) { ch.plex_balance = ch.plex_balance.max(500); }
    });
    let init_payload = vec![0x0A, 0x04, b'S', b'K', b'I', b'N', 0x1A, 0x07, 0x12, 0x03, 0x08, 0xCB, 0x04, 0x18, 0x01];
    let init_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.cosmetic.ship.skin.thirdparty.sequencing.job.api.InitiateRequest", init_payload).await;
    assert_eq!(init_rsp.status_code, STATUS_OK, "InitiateRequest must return 200 OK");

    let active_jobs_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.cosmetic.ship.skin.thirdparty.sequencing.job.api.GetAllActiveRequest", Vec::new()).await;
    assert_eq!(active_jobs_rsp.status_code, STATUS_OK, "GetAllActiveRequest must return 200 OK");
}


pub(crate) mod client_market_ui_journey {
    #[allow(unused_imports)]
    use super::*;

// Authentic Live EVE Client Market UI Journey Test Driver.


use crate::client_journeys_expansion::{call_rpc, dict_get};
use eve_db::{InventoryFlag, InventoryItemRecord, IskCents, MarketOrderRecord};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use std::sync::Arc;

#[tokio::test]
async fn test_v24_client_market_ui_every_tab_and_click_flow() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    crate::common::pin_clock(&ctx);
    let mut sess = SessionState::new(31_099);
    crate::common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    call_rpc(&ctx, &mut sess, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(90_000_001)])
        .await
        .expect("SelectCharacterID");

    let station_id = 60_003_760i64;
    let sys_id = 30_000_142u32;
    let const_id = 20_000_020u32;
    let region_id = 10_000_002u32;
    let char_id = 90_000_001i64;
    let seller_id = 90_000_002i64;
    let trit_type_id = 34u32;
    let pyerite_type_id = 35u32;

    // Seed seller order & buyer inventory for selling
    let sell_item_id = 889_101i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.market_orders.insert(
            889_001,
            MarketOrderRecord {
                order_id: 889_001,
                owner_id: seller_id,
                station_id,
                region_id,
                type_id: trit_type_id,
                is_bid: false,
                price: IskCents::from_isk(5),
                vol_entered: 2_000,
                vol_remaining: 2_000,
                min_volume: 1,
                is_npc: false,
                escrow: IskCents(0),
            },
        );
        snap.items.insert(
            sell_item_id,
            InventoryItemRecord {
                item_id: sell_item_id,
                type_id: pyerite_type_id,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 500,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    // 1. RegionalMarket startup & Browse/Groups (`marketbase.pyj:PopulateAsksForMyRange`, `ConvertTuplesToBestByOrders`)
    let _ = call_rpc(&ctx, &mut sess, "marketProxy", "StartupCheck", &[])
        .await
        .expect("StartupCheck");
    let groups = call_rpc(&ctx, &mut sess, "marketProxy", "GetMarketGroups", &[])
        .await
        .expect("GetMarketGroups");
    assert!(groups.row_count().unwrap_or(0) > 0, "GetMarketGroups must return non-empty rowset");

    for summary_method in ["GetStationAsks", "GetSystemAsks", "GetRegionBest"] {
        let summary_rep = call_rpc(&ctx, &mut sess, "marketProxy", summary_method, &[])
            .await
            .expect(summary_method);
        assert!(summary_rep.is_cindexed_rowset(), "{summary_method} must return CIndexedRowset");
        let entries = summary_rep.cindexed_rowset_entries().expect("cindexed entries");
        let (_, trit_row) = entries
            .iter()
            .find(|(k, _)| k.as_i64() == Some(trit_type_id as i64))
            .expect("Tritanium in market summary");
        let PyRep::DBRow { columns, .. } = trit_row else {
            panic!("Expected DBRow in {summary_method}");
        };
        assert_eq!(columns[0].0, "price", "{summary_method} col 0 must be price for BestByOrder(*order)");
        assert_eq!(columns[1].0, "volRemaining", "{summary_method} col 1 must be volRemaining for BestByOrder(*order)");
        assert_eq!(columns[2].0, "typeID", "{summary_method} col 2 must be typeID for BestByOrder(*order)");
        assert_eq!(columns[3].0, "stationID", "{summary_method} col 3 must be stationID for BestByOrder(*order)");
        assert!(columns[0].1.as_f64().unwrap_or(0.0) > 0.0);
        assert_eq!(columns[2].1.as_i64(), Some(trit_type_id as i64));
        assert_eq!(columns[3].1.as_i64(), Some(station_id));
    }

    // 2. Order Book & RefreshJumps + SortAsks/SortBids (`marketsvc.pyj:3365-3396`, `169-386`)
    let orders_rep = call_rpc(&ctx, &mut sess, "marketProxy", "GetOrders", &[PyRep::Integer(trit_type_id as i64)])
        .await
        .expect("GetOrders");
    let PyRep::Tuple(books) = eve_testkit::client_contract::unwrap_envelope(&orders_rep, false) else {
        panic!("GetOrders must return (asks, bids) Tuple");
    };
    assert_eq!(books.len(), 2);
    for (idx, book) in books.iter().enumerate() {
        assert!(book.is_crowset(), "GetOrders book {idx} must be CRowset");
        for row in book.crowset_rows().unwrap() {
            for col in [
                "price", "volRemaining", "typeID", "orderID", "volEntered", "minVolume",
                "bid", "stationID", "regionID", "range", "issueDate", "duration",
                "solarSystemID", "constellationID", "jumps",
            ] {
                assert!(
                    row.dbrow_get(col).is_some(),
                    "GetOrders DBRow missing required V24.01 column {col}"
                );
            }
            assert_eq!(row.dbrow_get("solarSystemID"), Some(&PyRep::Integer(sys_id as i64)));
            assert_eq!(row.dbrow_get("constellationID"), Some(&PyRep::Integer(const_id as i64)));
            assert_eq!(row.dbrow_get("jumps"), Some(&PyRep::Integer(0)));
        }
    }

    // 3. PlaceBuyOrder, PlaceMultiSellOrder, ModifyCharOrder, CancelCharOrder & OnOwnOrdersChanged payload
    let _ = ctx.drain_notifications_for_char(char_id);
    let buy_res = call_rpc(
        &ctx,
        &mut sess,
        "marketProxy",
        "PlaceBuyOrder",
        &[
            PyRep::Integer(station_id),
            PyRep::Integer(trit_type_id as i64),
            PyRep::Real(3.50),
            PyRep::Integer(100),
            PyRep::Integer(-1),
            PyRep::Integer(1),
            PyRep::Integer(90),
            PyRep::Bool(false),
        ],
    )
    .await
    .expect("PlaceBuyOrder");
    let buy_oid = dict_get(&buy_res, "orderID").and_then(|v| v.as_i64()).expect("buy orderID");

    let sell_item_kv = PyRep::keyval([
        ("stationID", PyRep::Integer(station_id)),
        ("typeID", PyRep::Integer(pyerite_type_id as i64)),
        ("itemID", PyRep::Integer(sell_item_id)),
        ("price", PyRep::Real(12.50)),
        ("quantity", PyRep::Integer(200)),
        ("officeID", PyRep::None),
        ("delta", PyRep::Real(0.0)),
        ("rawBrokerFeePercentage", PyRep::Real(0.03)),
    ]);
    let sell_res = call_rpc(
        &ctx,
        &mut sess,
        "marketProxy",
        "PlaceMultiSellOrder",
        &[
            PyRep::List(vec![sell_item_kv]),
            PyRep::Bool(false),
            PyRep::Integer(90),
            PyRep::Real(0.03),
        ],
    )
    .await
    .expect("PlaceMultiSellOrder");
    let sell_oid = dict_get(&sell_res, "orderID").and_then(|v| v.as_i64()).expect("sell orderID");

    let notifs = ctx.drain_notifications_for_char(char_id);
    let own_order_notifs: Vec<_> = notifs.iter().filter(|n| n.event == "OnOwnOrdersChanged").collect();
    assert!(!own_order_notifs.is_empty(), "Must emit OnOwnOrdersChanged on order placement");
    for n in own_order_notifs {
        let Some(PyRep::List(order_list)) = n.args.first() else {
            panic!("OnOwnOrdersChanged arg 0 must be a List of order KeyVals, got {:?}", n.args.first());
        };
        assert!(!order_list.is_empty());
        for ord in order_list {
            for attr in ["orderID", "typeID", "bid", "duration", "volRemaining", "price", "stationID", "regionID", "solarSystemID"] {
                assert!(ord.dict_get(attr).is_some(), "OnOwnOrdersChanged order KeyVal missing {attr}");
            }
        }
    }

    // 4. PersonalMarketOrders (`GetCharOrders`), CorpMarketOrders (`GetCorporationOrders`), Escrow (`GetCharEscrow`)
    let char_orders = call_rpc(&ctx, &mut sess, "marketProxy", "GetCharOrders", &[])
        .await
        .expect("GetCharOrders");
    let PyRep::Rowset { columns: co_cols, rows: co_rows } = char_orders else {
        panic!("GetCharOrders must return Rowset");
    };
    for req_col in [
        "orderID", "typeID", "bid", "price", "volRemaining", "volEntered",
        "stationID", "regionID", "solarSystemID", "constellationID", "range",
        "issueDate", "duration", "minVolume", "escrow", "charID", "orderState",
        "keyID", "accountID", "isCorp",
    ] {
        assert!(co_cols.iter().any(|c| c == req_col), "GetCharOrders missing column {req_col}");
    }
    assert!(co_rows.len() >= 2, "GetCharOrders must include placed buy and sell orders");

    let corp_orders = call_rpc(&ctx, &mut sess, "marketProxy", "GetCorporationOrders", &[])
        .await
        .expect("GetCorporationOrders");
    let PyRep::Rowset { columns: corp_cols, .. } = corp_orders else {
        panic!("GetCorporationOrders must return Rowset");
    };
    for req_col in ["orderID", "typeID", "charID", "regionID", "stationID", "volEntered", "volRemaining", "keyID", "accountID", "isCorp", "solarSystemID", "constellationID"] {
        assert!(corp_cols.iter().any(|c| c == req_col), "GetCorporationOrders missing column {req_col}");
    }

    let escrow_rep = call_rpc(&ctx, &mut sess, "marketProxy", "GetCharEscrow", &[])
        .await
        .expect("GetCharEscrow");
    let isk_escrow = dict_get(&escrow_rep, "iskEscrow").and_then(|v| v.as_f64()).expect("iskEscrow");
    let items_escrow = dict_get(&escrow_rep, "itemsEscrow").and_then(|v| v.as_f64()).expect("itemsEscrow");
    assert!(isk_escrow >= 350.0, "iskEscrow must reflect open buy order escrow");
    assert!((items_escrow - 2_500.0).abs() < 1e-2, "itemsEscrow must reflect open sell order value (200 * 12.50)");

    // 5. ModifyCharOrder & CancelCharOrder (2-arg client signature: orderID, regionID) + GetMarketOrderHistory
    ctx.advance_virtual_clock(301);
    let _ = call_rpc(
        &ctx,
        &mut sess,
        "marketProxy",
        "ModifyCharOrder",
        &[
            PyRep::Integer(buy_oid),
            PyRep::Real(3.60),
            PyRep::Bool(true),
            PyRep::Integer(station_id),
            PyRep::Integer(-1),
            PyRep::Real(3.50),
        ],
    )
    .await
    .expect("ModifyCharOrder");
    let _ = call_rpc(
        &ctx,
        &mut sess,
        "marketProxy",
        "CancelCharOrder",
        &[PyRep::Integer(buy_oid), PyRep::Integer(region_id as i64)],
    )
    .await
    .expect("CancelCharOrder");
    let _ = call_rpc(
        &ctx,
        &mut sess,
        "marketProxy",
        "CancelCharOrder",
        &[PyRep::Integer(sell_oid), PyRep::Integer(region_id as i64)],
    )
    .await
    .expect("CancelCharOrder sell");

    let hist_orders = call_rpc(&ctx, &mut sess, "marketProxy", "GetMarketOrderHistory", &[])
        .await
        .expect("GetMarketOrderHistory");
    let PyRep::Rowset { columns: mh_cols, rows: mh_rows } = hist_orders else {
        panic!("GetMarketOrderHistory must return Rowset");
    };
    for req_col in [
        "orderID", "typeID", "charID", "regionID", "stationID", "range", "bid",
        "price", "volEntered", "volRemaining", "issueDate", "orderState",
        "duration", "isCorp", "solarSystemID", "lastStateChange", "keyID", "constellationID",
    ] {
        assert!(mh_cols.iter().any(|c| c == req_col), "GetMarketOrderHistory missing column {req_col}");
    }
    assert!(mh_rows.len() >= 2, "Cancelled orders must appear in GetMarketOrderHistory");

    // 6. V24.01 3-arg BuyMultipleItems (`BuyMulti(stationID, itemList, useCorp)`) + Price History (`set` arg) + Transactions
    let buy_info = PyRep::keyval([
        ("stationID", PyRep::Integer(station_id)),
        ("typeID", PyRep::Integer(trit_type_id as i64)),
        ("price", PyRep::Real(5.0)),
        ("quantity", PyRep::Integer(400)),
        ("minVolume", PyRep::Integer(1)),
        ("delta", PyRep::Real(0.0)),
    ]);
    let orders_created = call_rpc(
        &ctx,
        &mut sess,
        "marketProxy",
        "BuyMultipleItems",
        &[
            PyRep::Integer(station_id),
            PyRep::List(vec![buy_info]),
            PyRep::Bool(false),
        ],
    )
    .await
    .expect("3-arg BuyMultipleItems (BuyMulti)");
    let PyRep::List(created_list) = orders_created else {
        panic!("3-arg BuyMultipleItems must return List of order KeyVals for BuyMulti");
    };
    assert_eq!(created_list.len(), 1);
    assert_eq!(created_list[0].dict_get("typeID"), Some(&PyRep::Integer(trit_type_id as i64)));
    assert!(created_list[0].dict_get("orderID").and_then(|v| v.as_i64()).unwrap_or(0) > 0);

    let set_hist = call_rpc(
        &ctx,
        &mut sess,
        "marketProxy",
        "GetHistoryForManyTypeIDs",
        &[PyRep::PySet(vec![PyRep::Integer(trit_type_id as i64), PyRep::Integer(pyerite_type_id as i64)])],
    )
    .await
    .expect("GetHistoryForManyTypeIDs with Python set");
    let PyRep::Dict(hist_entries) = set_hist else {
        panic!("GetHistoryForManyTypeIDs must return Dict");
    };
    assert_eq!(hist_entries.len(), 2);
    for (_, val) in &hist_entries {
        let PyRep::Tuple(pair) = val else {
            panic!("GetHistoryForManyTypeIDs(set) value must be (old, new) 2-tuple");
        };
        assert_eq!(pair.len(), 2);
        assert!(pair[0].is_crowset() && pair[1].is_crowset());
    }

    let char_tx = call_rpc(&ctx, &mut sess, "marketProxy", "CharGetTransactions", &[PyRep::Integer(0)])
        .await
        .expect("CharGetTransactions");
    assert!(char_tx.is_crowset(), "CharGetTransactions must return CRowset");
    let tx_rows = char_tx.crowset_rows().expect("CharGetTransactions CRowset rows");
    assert!(!tx_rows.is_empty(), "CharGetTransactions must contain executed BuyMulti trade");
    let tx_cols = tx_rows[0].dbrow_columns().expect("DBRow columns");
    for req_col in [
        "transactionID", "transactionDate", "typeID", "quantity", "price",
        "stationID", "buyerID", "sellerID", "accountID", "buyerAccountID", "sellerAccountID",
    ] {
        assert!(tx_cols.iter().any(|(c, _)| c == req_col), "CharGetTransactions missing column {req_col}");
    }

    let corp_tx = call_rpc(&ctx, &mut sess, "marketProxy", "CorpGetTransactions", &[PyRep::Integer(0), PyRep::Integer(1000)])
        .await
        .expect("CorpGetTransactions");
    assert!(corp_tx.is_crowset(), "CorpGetTransactions must return CRowset");

    let full_types = eve_server::world_seeder::select_full_market_types(&ctx.sde);
    assert!(
        full_types.len() >= 11_000,
        "Full market seeder catalog must include >= 11,000 published gameplay types, got {}",
        full_types.len()
    );
    let added = eve_server::world_seeder::seed_full_market_catalog(&ctx.db, &ctx.sde);
    assert!(added > 10_000, "seed_full_market_catalog must insert full Jita order book, got {added}");

    let dc2_orders = call_rpc(&ctx, &mut sess, "marketProxy", "GetOrders", &[PyRep::Integer(2048)])
        .await
        .expect("GetOrders for Damage Control II (2048)");
    let PyRep::Tuple(dc2_pair) = eve_testkit::client_contract::unwrap_envelope(&dc2_orders, false) else {
        panic!("GetOrders(2048) must return 2-tuple");
    };
    let dc2_asks = dc2_pair[0].crowset_rows().expect("DC2 asks CRowset");
    let dc2_bids = dc2_pair[1].crowset_rows().expect("DC2 bids CRowset");
    assert!(!dc2_asks.is_empty(), "Damage Control II must have seeded Jita sell orders");
    assert!(!dc2_bids.is_empty(), "Damage Control II must have seeded Jita buy orders");
    assert!(
        dc2_asks[0].dbrow_get("price").and_then(|v| v.as_f64()).unwrap_or(0.0) > 100.0,
        "Damage Control II ask price must be derived from BOM (> 100 ISK)"
    );
}
}
