//! Integration tests for live V24.01 playtesting fixes (`#315`, `#316`, `#319`, `#320`):
//! - `#315`: `beyonce.CmdWarpToStuff` emits V24.01 5-arg `WarpTo(ball_id, x, y, z, warp_speed_x10)`
//! - `#316`: Bound `invbroker.ListByFlags(flags)` filters container items by requested inventory flags
//! - `#319`/`#320`: `eve_public.dailygoal.api.GetAllCurrentRequest` / `GetRequest` returns a valid
//!   `CATEGORY_DAILY_BONUS` (`category = 2`) daily bonus job definition

#![forbid(unsafe_code)]

use crate::common;
use eve_db::{InventoryFlag, InventoryItemRecord};
use eve_machonet::SessionState;
use eve_proto::quasar::{
    encode_bytes_field, DynamicValue, EvePublicRequest, EvePublicResponse, GoogleAny,
    GoogleTimestamp, QuasarDescriptorRegistry, QuasarMessage, WireMessage, TYPE_GOOGLEAPIS_PREFIX,
};
use eve_proto::PyRep;
use eve_server::quasar_gateway::STATUS_OK;
use eve_server::router::ServerContext;
use std::collections::HashMap;
use std::sync::Arc;

const PILOT: i64 = 90_000_001;
const JITA: u32 = 30_000_142;

async fn login_session(ctx: &ServerContext, sess_id: u64) -> SessionState {
    let kw = HashMap::new();
    let mut sess = SessionState::new(sess_id);
    ctx.dispatch_rpc(
        &mut sess,
        "authentication",
        None,
        "Login",
        &[PyRep::String("demo".into()), PyRep::String("demo-secret".into())],
        &kw,
        None,
    )
    .await
    .expect("Login");
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(PILOT)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID");
    sess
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
    panic!("Expected KeyVal with response_proto, got {rep:?}");
}

async fn quasar_rpc(
    ctx: &ServerContext,
    sess: &mut SessionState,
    type_name: &str,
    value: Vec<u8>,
) -> EvePublicResponse {
    let req = EvePublicRequest {
        issued: Some(GoogleTimestamp {
            seconds: ctx.now_unix() as i64,
            nanos: 0,
        }),
        correlation_uuid: b"live-playtest-01".to_vec(),
        payload: Some(GoogleAny {
            type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}{type_name}"),
            value,
        }),
        external_origin: "eve-client".into(),
        application_instance_uuid: b"live-playtest-app".to_vec(),
        authoritative_context: None,
        trace_context: None,
    };
    let kw = HashMap::new();
    let rep = ctx
        .dispatch_rpc(
            sess,
            "publicGatewaySvc",
            None,
            "SendRequest",
            &[PyRep::Bytes(req.encode_proto())],
            &kw,
            None,
        )
        .await
        .expect("publicGatewaySvc.SendRequest");
    extract_response_proto(&rep)
}

#[tokio::test]
async fn test_315_cmd_warp_to_stuff_emits_v24_five_arg_warp_to() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let kw = HashMap::new();
    let mut sess = login_session(&ctx, 31501).await;
    let undock = ctx
        .dispatch_rpc(&mut sess, "stationSvc", None, "Undock", &[], &kw, None)
        .await
        .expect("Undock");
    let PyRep::KeyVal(kv) = &undock else {
        panic!("Undock must return KeyVal");
    };
    let beyonce = kv["beyonceBoundID"].as_i64().unwrap() as u64;
    let ship_id = sess.ship_id.expect("active ship");
    let jita_handle = ctx.systems.get_or_spawn(JITA);
    let _ = jita_handle.drain_observer_updates(ship_id).await;

    let gate_id = ctx
        .sde
        .jumps
        .values()
        .find(|j| j.from_solar_system_id == JITA)
        .map(|j| j.stargate_id)
        .expect("Jita stargate");

    ctx.dispatch_rpc(
        &mut sess,
        "beyonce",
        Some(beyonce),
        "CmdWarpToStuff",
        &[
            PyRep::String("item".into()),
            PyRep::Integer(gate_id),
            PyRep::Real(0.0),
        ],
        &kw,
        None,
    )
    .await
    .expect("CmdWarpToStuff");

    let (_tick, _evs, updates) = jita_handle
        .drain_observer_updates(ship_id)
        .await
        .expect("drain observer updates");
    let PyRep::List(entries) = updates else {
        panic!("DoDestinyUpdate payload must be a list");
    };
    let warp_entry = entries
        .iter()
        .find_map(|entry| {
            let PyRep::Tuple(outer) = entry else { return None };
            let PyRep::Tuple(inner) = &outer[1] else { return None };
            if inner[0].as_str() == Some("WarpTo") {
                Some(inner[1].clone())
            } else {
                None
            }
        })
        .expect("WarpTo action must be emitted");
    let PyRep::Tuple(warp_args) = warp_entry else {
        panic!("WarpTo args must be a tuple");
    };
    assert_eq!(
        warp_args.len(),
        6,
        "V24.01 Destiny.Ballpark.WarpTo expects 6 args (ball_id, x, y, z, distance, warp_speed_milli_au_s), got {:?}",
        warp_args
    );
    assert_eq!(warp_args[0], PyRep::Integer(ship_id));
    assert!(matches!(warp_args[1], PyRep::Real(_)));
    assert!(matches!(warp_args[2], PyRep::Real(_)));
    assert!(matches!(warp_args[3], PyRep::Real(_)));
    assert_eq!(warp_args[4], PyRep::Integer(0));
    assert!(matches!(warp_args[5], PyRep::Integer(ws) if ws >= 1000));
}

#[tokio::test]
async fn test_316_invbroker_list_by_flags_filters_container_items() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let kw = HashMap::new();
    let mut sess = login_session(&ctx, 31601).await;
    let ship_id = sess.ship_id.expect("active ship");

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            990_316_001,
            InventoryItemRecord {
                item_id: 990_316_001,
                type_id: 34, // Tritanium
                owner_id: PILOT,
                location_id: ship_id,
                flag: InventoryFlag::Cargo, // 5
                quantity: 100,
                singleton: false,
                ..InventoryItemRecord::default()
            },
        );
        snap.items.insert(
            990_316_002,
            InventoryItemRecord {
                item_id: 990_316_002,
                type_id: 35, // Pyerite
                owner_id: PILOT,
                location_id: ship_id,
                flag: InventoryFlag::LoSlot0, // 11
                quantity: 1,
                singleton: true,
                ..InventoryItemRecord::default()
            },
        );
        snap.items.insert(
            990_316_003,
            InventoryItemRecord {
                item_id: 990_316_003,
                type_id: 36, // Mexallon
                owner_id: PILOT,
                location_id: ship_id,
                flag: InventoryFlag::MedSlot0, // 19
                quantity: 1,
                singleton: true,
                ..InventoryItemRecord::default()
            },
        );
    });

    let inv_bid = ctx.bind_object(&sess, "invbroker", ship_id).expect("bind ship invbroker");
    let res = ctx
        .dispatch_rpc(
            &mut sess,
            "invbroker",
            Some(inv_bid),
            "ListByFlags",
            &[PyRep::List(vec![PyRep::Integer(11), PyRep::Integer(19)])],
            &kw,
            None,
        )
        .await
        .expect("invbroker.ListByFlags");

    let PyRep::ObjectEx { list: rows, .. } = res else {
        panic!("ListByFlags must return CRowset ObjectEx, got {:?}", res);
    };
    assert_eq!(rows.len(), 2, "Expected 2 items matching flags [11, 19], got {}", rows.len());

    let empty_res = ctx
        .dispatch_rpc(
            &mut sess,
            "invbroker",
            Some(inv_bid),
            "ListByFlags",
            &[PyRep::List(Vec::new())],
            &kw,
            None,
        )
        .await
        .expect("invbroker.ListByFlags([])");
    let PyRep::ObjectEx { list: empty_rows, .. } = empty_res else {
        panic!("ListByFlags([]) must return CRowset ObjectEx");
    };
    assert!(empty_rows.is_empty(), "ListByFlags([]) must return 0 rows");
}

#[tokio::test]
async fn test_319_320_daily_goals_includes_daily_bonus_job() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let mut sess = login_session(&ctx, 31901).await;
    let reg = QuasarDescriptorRegistry::open_default().expect("descriptor registry");

    let all_rsp = quasar_rpc(&ctx, &mut sess, "eve_public.dailygoal.api.GetAllCurrentRequest", Vec::new()).await;
    assert_eq!(all_rsp.status_code, STATUS_OK);
    let wm = WireMessage::decode(&all_rsp.payload.unwrap().value).expect("decode GetAllCurrentResponse");

    let mut found_daily_bonus = false;
    for f in wm.fields.iter().filter(|f| f.field_number == 1) {
        let Some(goal_bytes) = f.value.as_bytes() else {
            continue;
        };
        let goal_dyn = reg
            .decode_dynamic(
                "eve_public.dailygoal.api.GetAllCurrentResponse.Goal",
                goal_bytes,
            )
            .expect("decode GetAllCurrentResponse.Goal");
        let Some(DynamicValue::Message(id_msg)) = goal_dyn.get(1) else {
            continue;
        };
        let Some(DynamicValue::Bytes(uuid_bytes)) = id_msg.get(1) else {
            continue;
        };
        let mut id_encoded = Vec::new();
        encode_bytes_field(1, uuid_bytes, &mut id_encoded);
        let get_rsp = quasar_rpc(
            &ctx,
            &mut sess,
            "eve_public.dailygoal.api.GetRequest",
            {
                let mut req = Vec::new();
                encode_bytes_field(1, &id_encoded, &mut req);
                req
            },
        )
        .await;
        assert_eq!(get_rsp.status_code, STATUS_OK);
        let get_dyn = reg
            .decode_dynamic("eve_public.dailygoal.api.GetResponse", &get_rsp.payload.unwrap().value)
            .expect("decode GetResponse");
        if let Some(DynamicValue::Message(attrs)) = get_dyn.get(1) {
            if matches!(
                attrs.get(5),
                Some(
                    DynamicValue::Enum(2)
                        | DynamicValue::Int32(2)
                        | DynamicValue::Uint32(2)
                        | DynamicValue::Int64(2)
                        | DynamicValue::Uint64(2)
                )
            ) {
                found_daily_bonus = true;
                assert!(
                    attrs.get(6).is_some(),
                    "CATEGORY_DAILY_BONUS goal must include contribution_configuration (complete_daily_goal)"
                );
            }
        }
    }
    assert!(
        found_daily_bonus,
        "GetAllCurrentRequest must return a CATEGORY_DAILY_BONUS (category=2) goal so daily_bonus_job is not None"
    );
}

#[tokio::test]
async fn bounty_proxy_returns_zero_entries_for_requested_unlisted_targets() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let mut sess = login_session(&ctx, 77).await;
    let kw = HashMap::new();

    let nonzero_id = 90_000_077_i64;
    let unlisted_id = 90_000_001_i64;
    let explicit_zero_id = 90_000_078_i64;
    ctx.db.with_mut_snapshot(|snap| {
        let cw = snap.combat_crimewatch_state.as_inner_mut();
        cw.player_bounty_pool.insert(nonzero_id, 500_000.0);
        cw.player_bounty_pool.insert(explicit_zero_id, 0.0);
    });

    for req_arg in [
        PyRep::Set(vec![
            PyRep::Integer(nonzero_id),
            PyRep::Integer(unlisted_id),
            PyRep::Integer(explicit_zero_id),
        ]),
        PyRep::PySet(vec![
            PyRep::Integer(nonzero_id),
            PyRep::Integer(unlisted_id),
            PyRep::Integer(explicit_zero_id),
        ]),
        PyRep::Tuple(vec![
            PyRep::Integer(nonzero_id),
            PyRep::Integer(unlisted_id),
            PyRep::Integer(explicit_zero_id),
        ]),
        PyRep::List(vec![
            PyRep::Integer(nonzero_id),
            PyRep::Integer(unlisted_id),
            PyRep::Integer(explicit_zero_id),
        ]),
    ] {
        let res = ctx
            .dispatch_rpc(
                &mut sess,
                "bountyProxy",
                None,
                "GetBounties",
                &[req_arg],
                &kw,
                None,
            )
            .await
            .unwrap();
        let PyRep::List(rows) = res else {
            panic!("expected List from GetBounties");
        };
        assert_eq!(rows.len(), 3, "every requested ID must be returned");
        let mut by_id = HashMap::new();
        for entry in rows {
            let PyRep::Tuple(pair) = entry else {
                panic!("expected (targetID, KeyVal) tuple");
            };
            let tid = pair[0].as_i64().unwrap();
            let amt = pair[1].dict_get("bounty").and_then(|v| v.as_f64()).unwrap();
            assert_eq!(pair[1].dict_get("bountyISK").and_then(|v| v.as_f64()), Some(amt));
            assert_eq!(pair[1].dict_get("targetID").and_then(|v| v.as_i64()), Some(tid));
            by_id.insert(tid, amt);
        }
        assert_eq!(by_id.get(&nonzero_id), Some(&500_000.0));
        assert_eq!(by_id.get(&unlisted_id), Some(&0.0));
        assert_eq!(by_id.get(&explicit_zero_id), Some(&0.0));
    }

    // Empty request returns only positive entries
    let empty_res = ctx
        .dispatch_rpc(&mut sess, "bountyProxy", None, "GetBounties", &[], &kw, None)
        .await
        .unwrap();
    let PyRep::List(pos_rows) = empty_res else {
        panic!("expected List");
    };
    assert_eq!(pos_rows.len(), 1);

    // GetBountiesAndKillRights also includes requested 0.0 / unlisted IDs
    let combined = ctx
        .dispatch_rpc(
            &mut sess,
            "bountyProxy",
            None,
            "GetBountiesAndKillRights",
            &[
                PyRep::Set(vec![
                    PyRep::Integer(nonzero_id),
                    PyRep::Integer(unlisted_id),
                ]),
                PyRep::Set(vec![PyRep::Integer(unlisted_id)]),
            ],
            &kw,
            None,
        )
        .await
        .unwrap();
    let PyRep::Tuple(parts) = combined else {
        panic!("expected (bounties, killRights) tuple");
    };
    let PyRep::List(bounties) = &parts[0] else {
        panic!("expected bounty list");
    };
    assert_eq!(bounties.len(), 2);
}

#[tokio::test]
async fn on_item_change_emitters_include_owner_group_category_and_singleton() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let mut sess = login_session(&ctx, 78).await;
    let kw = HashMap::new();
    let char_id = PILOT;
    let station_id = 60_003_760_i64;
    let trash_ship_id = 99_668_001_i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            trash_ship_id,
            InventoryItemRecord {
                item_id: trash_ship_id,
                type_id: 587, // Rifter
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });
    let _ = ctx.drain_notifications_for_char(char_id);

    // TrashItems emitter
    ctx.dispatch_rpc(
        &mut sess,
        "invbroker",
        None,
        "TrashItems",
        &[PyRep::List(vec![PyRep::Integer(trash_ship_id)]), PyRep::Integer(station_id)],
        &kw,
        None,
    )
    .await
    .unwrap();
    let trash_notifs = ctx.drain_notifications_for_char(char_id);
    let trash_ic = trash_notifs
        .iter()
        .find(|n| n.event == "OnItemChange")
        .expect("OnItemChange on TrashItems");
    assert_eq!(trash_ic.args[0].dict_get("ownerID").and_then(|v| v.as_i64()), Some(char_id));
    assert!(trash_ic.args[0].dict_get("groupID").and_then(|v| v.as_i64()).unwrap_or(0) > 0);
    assert_eq!(trash_ic.args[0].dict_get("categoryID").and_then(|v| v.as_i64()), Some(6));
    assert_eq!(trash_ic.args[0].dict_get("locationID").and_then(|v| v.as_i64()), Some(6));
    assert_eq!(trash_ic.args[0].dict_get("quantity").and_then(|v| v.as_i64()), Some(0));

    // Mission item reward DB commit projection
    let reward_tmpl = eve_sde::MissionTemplate {
        mission_id: 3,
        title: "Reward Test".into(),
        content_template: None,
        is_courier: false,
        lp_omega: 0,
        lp_alpha: 0,
        has_standing_rewards: false,
        dungeon_id: None,
    };
    let reward_agent = eve_sde::AgentInfo {
        agent_id: 1,
        name: "Reward Agent".into(),
        corporation_id: 1_000_009,
        division_id: 24,
        level: 1,
        station_id: Some(station_id),
        solar_system_id: Some(JITA),
        agent_type_id: 12,
        is_locator: false,
        research_skills: Vec::new(),
    };
    let minted_reward = ctx.db.with_mut_snapshot(|snap| {
        eve_server::services::agents_mission_rewards::mint_mission_item_reward_in_snap(
            &ctx,
            snap,
            char_id,
            station_id,
            &reward_tmpl,
            Some(&reward_agent),
        )
        .expect("minted ship reward")
    });
    assert_eq!(minted_reward.type_id, 587);
    let reward_notifs = ctx.drain_notifications_for_char(char_id);
    let reward_ic = reward_notifs
        .iter()
        .find(|n| n.event == "OnItemChange")
        .expect("OnItemChange on mission reward");
    assert_eq!(reward_ic.args[0].dict_get("itemID").and_then(|v| v.as_i64()), Some(minted_reward.item_id));
    assert_eq!(reward_ic.args[0].dict_get("ownerID").and_then(|v| v.as_i64()), Some(char_id));
    assert!(reward_ic.args[0].dict_get("groupID").and_then(|v| v.as_i64()).unwrap_or(0) > 0);
    assert_eq!(reward_ic.args[0].dict_get("categoryID").and_then(|v| v.as_i64()), Some(6));
    assert_eq!(reward_ic.args[0].dict_get("quantity").and_then(|v| v.as_i64()), Some(-1));
}

/// Regression test for `#954` & `#789`: verifies over the real TCP `machoNet` client path that:
/// 1. `marketProxy.GetOrders` / `GetPlexOrders` wrap results in V24's whitelisted classic class
///    `carbon.common.script.net.objectCaching.CachedMethodCallResult` via `Op_PyObject` (`0x17`),
///    never emitting unimportable bare `objectCaching.*` on the wire.
/// 2. Subsequent `GetOrders` after `PlaceBuyOrder` advances `[timestamp, crc32]` so V24
///    `marketsvc.RefreshOrderCache` updates `volRemaining` instead of discarding fresh rows.
/// 3. `objectCaching.GetCachableObject` & `machoNet.GetCachedObject` emit V24's whitelisted
///    `carbon.common.script.net.objectCaching.CachedObject` via `Op_PyObject` (`0x17`).
#[tokio::test]
async fn test_954_789_machonet_market_orders_and_cached_objects_use_v24_object_caching_classes() {
    use eve_db::{IskCents, MarketOrderRecord};
    use eve_machonet::{
        placebo_crypto_hash, CryptoChallengePacket, CryptoHandshakeResult, CryptoRequestPacket,
        CryptoServerHandshake, MachoAddress, MachoPacket, MachoPacketType, MACHO_PROXY_NODE_ID,
    };
    use eve_proto::marshal::{
        self, V24_CACHED_METHOD_CALL_RESULT_CLASS, V24_CACHED_OBJECT_CLASS,
    };
    use eve_proto::MarshalOpcode;
    use eve_server::macho_listener::{handle_macho_client, read_framed_pyrep, write_framed_pyrep};
    use std::sync::Arc;
    use tokio::io::AsyncReadExt;
    use tokio::net::{TcpListener, TcpStream};

    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.db.with_mut_snapshot(|snap| {
        snap.market_orders.retain(|_, o| o.type_id != 34 && o.type_id != 44_992);
        snap.market_orders.insert(
            954_001,
            MarketOrderRecord {
                order_id: 954_001,
                owner_id: 90_000_002,
                station_id: 60_003_760,
                region_id: 10_000_002,
                type_id: 34,
                is_bid: false,
                price: IskCents(204), // 2.04 ISK
                vol_entered: 1_962,
                vol_remaining: 1_962,
                min_volume: 1,
                is_npc: false,
                escrow: IskCents(0),
            },
        );
        snap.market_orders.insert(
            954_002,
            MarketOrderRecord {
                order_id: 954_002,
                owner_id: 90_000_002,
                station_id: 60_003_760,
                region_id: 10_000_002,
                type_id: 44_992,
                is_bid: false,
                price: IskCents::from_isk(5_000_000),
                vol_entered: 10,
                vol_remaining: 10,
                min_volume: 1,
                is_npc: false,
                escrow: IskCents(0),
            },
        );
    });

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind macho");
    let addr = listener.local_addr().unwrap();
    let ctx_server = Arc::clone(&ctx);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let c = Arc::clone(&ctx_server);
            tokio::spawn(async move {
                let _ = handle_macho_client(stream, c).await;
            });
        }
    });

    let mut s = TcpStream::connect(addr).await.unwrap();
    let _hello = read_framed_pyrep(&mut s).await.unwrap().unwrap();
    let client_ver = PyRep::Tuple(vec![
        PyRep::Integer(170_472),
        PyRep::Integer(i64::from(eve_machonet::V24_MACHO_VERSION)),
        PyRep::Integer(0),
        PyRep::Real(eve_machonet::V24_VERSION_NUMBER),
        PyRep::Integer(i64::from(eve_machonet::V24_BOOT_BUILD)),
        PyRep::ascii_bytes(eve_machonet::V24_CODENAME_AT_REGION),
    ]);
    write_framed_pyrep(&mut s, &client_ver).await.unwrap();
    write_framed_pyrep(&mut s, &CryptoRequestPacket::placebo().to_pyrep())
        .await
        .unwrap();
    assert_eq!(read_framed_pyrep(&mut s).await.unwrap().unwrap().as_str(), Some("OK CC"));

    let challenge = CryptoChallengePacket::new_password_login("demo", "demo-secret");
    write_framed_pyrep(&mut s, &challenge.to_pyrep()).await.unwrap();
    assert_eq!(read_framed_pyrep(&mut s).await.unwrap().unwrap(), PyRep::Integer(2));
    let srv_hs_rep = read_framed_pyrep(&mut s).await.unwrap().unwrap();
    let srv_hs = CryptoServerHandshake::from_pyrep(&srv_hs_rep).expect("CryptoServerHandshake");
    let hs_res = CryptoHandshakeResult {
        challenge_response_hash: placebo_crypto_hash(&srv_hs.server_challenge),
        func_output: Vec::new(),
        func_result: PyRep::Integer(0),
    };
    write_framed_pyrep(&mut s, &hs_res.to_pyrep()).await.unwrap();
    let _ack = read_framed_pyrep(&mut s).await.unwrap().unwrap();
    let init_pkt =
        MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
    let MachoAddress::Client { client_id, .. } = init_pkt.destination else {
        panic!("expected Client destination on SessionInitialStateNotification");
    };
    let _sess_chg0 = read_framed_pyrep(&mut s).await.unwrap().unwrap();

    let send_call = |call_id: u64,
                     service: &str,
                     method: &str,
                     args: Vec<PyRep>,
                     kwargs: Vec<(PyRep, PyRep)>| {
        let inner_tuple = PyRep::Tuple(vec![
            PyRep::ascii_bytes(method),
            PyRep::Tuple(args),
            PyRep::Dict(kwargs),
        ]);
        MachoPacket {
            packet_type: MachoPacketType::CallReq,
            source: MachoAddress::Client {
                client_id,
                call_id,
                service: None,
            },
            destination: MachoAddress::Node {
                node_id: MACHO_PROXY_NODE_ID,
                service: Some(service.into()),
                call_id: 0,
            },
            user_id: Some(1001),
            payload: PyRep::Tuple(vec![PyRep::Tuple(vec![
                PyRep::Integer(0),
                PyRep::SubStream(Box::new(inner_tuple)),
            ])]),
            named_payload: HashMap::new(),
        }
    };

    // SelectCharacterID(90_000_001)
    write_framed_pyrep(
        &mut s,
        &send_call(
            1,
            "charUnboundMgr",
            "SelectCharacterID",
            vec![PyRep::Integer(PILOT)],
            vec![],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    let _sel_sess = MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
    assert_eq!(_sel_sess.packet_type, MachoPacketType::SessionChangeNotification);
    let sel_rsp = MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
    assert_eq!(sel_rsp.packet_type, MachoPacketType::CallRsp);

    // Helper: reads raw length-prefixed wire frames until CallRsp, returning (raw_frame_bytes, CallRsp).
    async fn read_call_rsp_wire(stream: &mut TcpStream) -> (Vec<u8>, MachoPacket) {
        loop {
            let mut len_buf = [0u8; 4];
            stream.read_exact(&mut len_buf).await.expect("frame len");
            let frame_len = u32::from_le_bytes(len_buf) as usize;
            let mut frame = vec![0u8; frame_len];
            stream.read_exact(&mut frame).await.expect("frame body");
            let rep = marshal::decode(&frame).expect("decode macho frame");
            let pkt = MachoPacket::from_pyrep(&rep).expect("MachoPacket");
            if pkt.packet_type == MachoPacketType::CallRsp {
                return (frame, pkt);
            }
            assert_ne!(
                pkt.packet_type,
                MachoPacketType::ErrorResponse,
                "unexpected ErrorResponse on machoNet call: {rep:?}"
            );
        }
    }

    let assert_no_bare_class_bytes = |wire: &[u8], bare: &[u8], full: &[u8]| {
        let prefix = b"carbon.common.script.net.";
        assert!(
            wire.windows(full.len()).any(|w| w == full),
            "wire bytes must contain full V24 class path {}",
            String::from_utf8_lossy(full)
        );
        for (idx, w) in wire.windows(bare.len()).enumerate() {
            if w == bare {
                assert!(
                    idx >= prefix.len() && &wire[idx - prefix.len()..idx] == prefix,
                    "wire bytes contained unprefixed legacy class {} at offset {idx}",
                    String::from_utf8_lossy(bare)
                );
            }
        }
    };

    // 1. Initial marketProxy.GetOrders(34) with machoVersion=1 -> V24 CachedMethodCallResult
    write_framed_pyrep(
        &mut s,
        &send_call(
            2,
            "marketProxy",
            "GetOrders",
            vec![PyRep::Integer(34)],
            vec![(PyRep::String("machoVersion".into()), PyRep::Integer(1))],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    let (frame1, rsp1) = read_call_rsp_wire(&mut s).await;
    assert_no_bare_class_bytes(
        &frame1,
        b"objectCaching.CachedMethodCallResult",
        V24_CACHED_METHOD_CALL_RESULT_CLASS.as_bytes(),
    );
    let PyRep::Tuple(outer1) = &rsp1.payload else {
        panic!("CallRsp payload tuple");
    };
    let PyRep::SubStream(sub1) = &outer1[0] else {
        panic!("CallRsp SubStream");
    };
    let sub1_wire = marshal::encode(sub1);
    assert_eq!(sub1_wire[5], MarshalOpcode::PyObject as u8);
    assert_eq!(sub1_wire[6], MarshalOpcode::PyShortString as u8);
    assert_eq!(sub1_wire[7] as usize, V24_CACHED_METHOD_CALL_RESULT_CLASS.len());

    let PyRep::Object { type_name: t1, args: a1 } = sub1.as_ref() else {
        panic!("expected CachedMethodCallResult Object");
    };
    assert_eq!(t1, V24_CACHED_METHOD_CALL_RESULT_CLASS);
    let PyRep::Tuple(cmcr1) = a1.as_ref() else {
        panic!("expected 3-tuple");
    };
    assert_eq!(
        cmcr1[0].dict_get("versionCheck"),
        Some(&PyRep::Tuple(vec![
            PyRep::String("always".into()),
            PyRep::None,
            PyRep::None,
        ]))
    );
    let PyRep::List(ver1) = &cmcr1[2] else {
        panic!("expected 2-element version list");
    };
    let (ts1, crc1) = (ver1[0].as_i64().unwrap(), ver1[1].as_i64().unwrap());
    let PyRep::SubStream(orders1_rep) = &cmcr1[1] else {
        panic!("expected PySubStream result");
    };
    let PyRep::Tuple(orders1_pair) = orders1_rep.as_ref() else {
        panic!("expected (sell_crowset, buy_crowset)");
    };
    let PyRep::ObjectEx { list: sell_rows1, .. } = &orders1_pair[0] else {
        panic!("expected sell CRowset");
    };
    assert_eq!(sell_rows1.len(), 1);
    assert_eq!(sell_rows1[0].dbrow_get("volRemaining").and_then(|v| v.as_f64()), Some(1_962.0));
    assert_eq!(sell_rows1[0].dbrow_get("price").and_then(|v| v.as_f64()), Some(2.04));

    // 2. PlaceBuyOrder for 1 Tritanium @ 2.04 ISK, then re-fetch GetOrders(34) with machoVersion=[ts1, crc1]
    write_framed_pyrep(
        &mut s,
        &send_call(
            3,
            "marketProxy",
            "PlaceBuyOrder",
            vec![
                PyRep::Integer(60_003_760),
                PyRep::Integer(34),
                PyRep::Real(2.04),
                PyRep::Integer(1),
                PyRep::Integer(-1),
                PyRep::Integer(1),
                PyRep::Integer(0),
                PyRep::Integer(0),
                PyRep::None,
            ],
            vec![],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    let (_buy_frame, _buy_rsp) = read_call_rsp_wire(&mut s).await;

    write_framed_pyrep(
        &mut s,
        &send_call(
            4,
            "marketProxy",
            "GetOrders",
            vec![PyRep::Integer(34)],
            vec![(
                PyRep::String("machoVersion".into()),
                PyRep::List(vec![PyRep::Integer(ts1), PyRep::Integer(crc1)]),
            )],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    let (frame2, rsp2) = read_call_rsp_wire(&mut s).await;
    assert_no_bare_class_bytes(
        &frame2,
        b"objectCaching.CachedMethodCallResult",
        V24_CACHED_METHOD_CALL_RESULT_CLASS.as_bytes(),
    );
    let PyRep::Tuple(outer2) = &rsp2.payload else { panic!() };
    let PyRep::SubStream(sub2) = &outer2[0] else { panic!() };
    let PyRep::Object { type_name: t2, args: a2 } = sub2.as_ref() else { panic!() };
    assert_eq!(t2, V24_CACHED_METHOD_CALL_RESULT_CLASS);
    let PyRep::Tuple(cmcr2) = a2.as_ref() else { panic!() };
    let PyRep::List(ver2) = &cmcr2[2] else { panic!() };
    let (ts2, crc2) = (ver2[0].as_i64().unwrap(), ver2[1].as_i64().unwrap());
    assert!(ts2 > ts1, "version timestamp must advance: {ts2} > {ts1}");
    assert_ne!(crc2, crc1, "RefreshOrderCache requires CRC32 version[1] change after fill");
    let PyRep::SubStream(orders2_rep) = &cmcr2[1] else { panic!() };
    let PyRep::Tuple(orders2_pair) = orders2_rep.as_ref() else { panic!() };
    let PyRep::ObjectEx { list: sell_rows2, .. } = &orders2_pair[0] else { panic!() };
    assert_eq!(sell_rows2[0].dbrow_get("volRemaining").and_then(|v| v.as_f64()), Some(1_961.0));

    // 3. marketProxy.GetPlexOrders() also wraps in V24 CachedMethodCallResult
    write_framed_pyrep(
        &mut s,
        &send_call(5, "marketProxy", "GetPlexOrders", vec![], vec![]).to_pyrep(),
    )
    .await
    .unwrap();
    let (plex_frame, plex_rsp) = read_call_rsp_wire(&mut s).await;
    assert_no_bare_class_bytes(
        &plex_frame,
        b"objectCaching.CachedMethodCallResult",
        V24_CACHED_METHOD_CALL_RESULT_CLASS.as_bytes(),
    );
    let PyRep::Tuple(plex_outer) = &plex_rsp.payload else { panic!() };
    let PyRep::SubStream(plex_sub) = &plex_outer[0] else { panic!() };
    let PyRep::Object { type_name: pt, args: pa } = plex_sub.as_ref() else { panic!() };
    assert_eq!(pt, V24_CACHED_METHOD_CALL_RESULT_CLASS);
    let PyRep::Tuple(pcmcr) = pa.as_ref() else { panic!() };
    let PyRep::SubStream(plex_orders_rep) = &pcmcr[1] else { panic!() };
    let PyRep::Tuple(plex_pair) = plex_orders_rep.as_ref() else { panic!() };
    let PyRep::ObjectEx { list: plex_sells, .. } = &plex_pair[0] else { panic!() };
    assert_eq!(plex_sells.len(), 1);
    assert_eq!(plex_sells[0].dbrow_get("volRemaining").and_then(|v| v.as_f64()), Some(10.0));

    // 4. objectCaching.GetCachableObject & machoNet.GetCachedObject emit V24 CachedObject (0x17)
    for (call_id, svc, method, args) in [
        (
            6,
            "objectCaching",
            "GetCachableObject",
            vec![
                PyRep::Bool(false),
                PyRep::String("config.Units".into()),
                PyRep::Tuple(vec![PyRep::Integer(0), PyRep::Integer(0)]),
                PyRep::Integer(888_444),
            ],
        ),
        (
            7,
            "machoNet",
            "GetCachedObject",
            vec![PyRep::String("config.Units".into())],
        ),
    ] {
        write_framed_pyrep(&mut s, &send_call(call_id, svc, method, args, vec![]).to_pyrep())
            .await
            .unwrap();
        let (co_frame, co_rsp) = read_call_rsp_wire(&mut s).await;
        assert_no_bare_class_bytes(
            &co_frame,
            b"objectCaching.CachedObject",
            V24_CACHED_OBJECT_CLASS.as_bytes(),
        );
        let PyRep::Tuple(co_outer) = &co_rsp.payload else { panic!() };
        let PyRep::SubStream(co_sub) = &co_outer[0] else { panic!() };
        let co_wire = marshal::encode(co_sub);
        assert_eq!(co_wire[5], MarshalOpcode::PyObject as u8);
        let PyRep::Object { type_name, args } = co_sub.as_ref() else {
            panic!("expected CachedObject");
        };
        assert_eq!(type_name, V24_CACHED_OBJECT_CLASS);
        let PyRep::Tuple(fields) = args.as_ref() else { panic!("7-tuple") };
        assert_eq!(fields.len(), 7);
        let PyRep::Buffer(inner_bytes) = &fields[4] else { panic!("Buffer") };
        let inner = marshal::decode(inner_bytes).expect("decode CachedObject pickle");
        assert!(matches!(inner, PyRep::IndexRowset { .. }));
    }
}

/// Wire IT covering live-client Upwell bugs `#1055`, `#1056`, `#1057`, and `#1059`
/// via `ClientHarness` (`ContractValidationMode::Ratcheted`, `common::pin_clock(&ctx)`).
#[tokio::test]
async fn test_live_playtest_upwell_1055_1056_1057_1059_wire_ratcheted() {
    use eve_db::corp_roles;
    use eve_destiny::{Ball, MovementMode};
    use eve_server::services::station_structure::structure_upwell_ops::{load_ext_state, save_ext_state, AccessGroupRecord};
    use eve_testkit::client_harness::ContractValidationMode;
    use glam::DVec3;

    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    common::pin_clock(&ctx);
    let now = ctx.now_unix();
    let char_id = PILOT;
    let mut sess = login_session(&ctx, 9910).await;
    let corp_id = sess.corporation_id.expect("corp_id");
    let st_id = 1_055_000_000_001_i64;
    let core_item_id = 1_896_954_471_i64;
    let ship_id = sess.ship_id.expect("ship_id");
    let group_id = 80_550_001_i64;
    let st_pos = [15_000.0, 0.0, 0.0];

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = JITA;
            ch.active_ship_id = ship_id;
        }
        if let Some(corp) = snap.corporations.get_mut(&corp_id) {
            corp.ceo_id = char_id;
            *corp.member_roles.entry(char_id).or_insert(0) |= corp_roles::ROLE_DIRECTOR;
        }
        snap.structures.insert(
            st_id,
            eve_db::UpwellStructureRecord {
                structure_id: st_id,
                type_id: 35_832, // Astrahus
                owner_corp_id: corp_id,
                solar_system_id: JITA,
                name: "Playtest Astrahus".into(),
                position: st_pos,
                state: "ShieldVulnerable".into(),
                quantum_core_installed: false,
                fuel_blocks: 120,
                shield_hp: 100_000.0,
                armor_hp: 100_000.0,
                hull_hp: 100_000.0,
                ..Default::default()
            },
        );
        snap.items.insert(
            core_item_id,
            InventoryItemRecord {
                item_id: core_item_id,
                type_id: 56_201, // Astrahus Quantum Core
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        let mut ext = load_ext_state(snap);
        ext.owner_groups.insert(
            group_id,
            AccessGroupRecord {
                group_id,
                creator_id: char_id,
                owner_corp_id: corp_id,
                name: "Playtest ACL".into(),
                description: "Wire test group".into(),
                members: HashMap::new(),
            },
        );
        save_ext_state(snap, &ext);
    });
    sess.station_id = None;
    sess.structure_id = None;
    sess.solar_system_id = Some(JITA);
    sess.corp_role |= corp_roles::ROLE_DIRECTOR;

    let sys_h = ctx.systems.get_or_spawn(JITA);
    let _ = sys_h
        .spawn_ball(Ball {
            id: st_id,
            type_id: 35_832,
            position: DVec3::from_array(st_pos),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1.0e9,
            radius: 5_000.0,
            speed_fraction: 0.0,
            mode: MovementMode::Rigid,
        })
        .await;
    let _ = sys_h
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 601,
            position: DVec3::new(st_pos[0] + 1_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1.0e6,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;

    let mut harness = common::wrap_wire_harness(&ctx, sess)
        .with_mode(ContractValidationMode::Ratcheted);
    let kw = HashMap::new();

    // #1055: ownerGroupManager.GetMyGroups returns KeyVals with V24 attributes
    let groups_rep = harness
        .call_ok("ownerGroupManager", None, "GetMyGroups", &[], &kw)
        .await;
    let PyRep::List(groups) = groups_rep else {
        panic!("expected List from ownerGroupManager.GetMyGroups");
    };
    let g_entry = groups
        .iter()
        .find(|g| g.dict_get("groupID") == Some(&PyRep::Integer(group_id)))
        .expect("seeded access group present");
    assert_eq!(g_entry.dict_get("membershipType"), Some(&PyRep::Integer(2)));
    assert_eq!(
        g_entry.dict_get("admins"),
        Some(&PyRep::List(vec![PyRep::Integer(char_id)]))
    );

    // #1056: structureDirectory.GetMyCorporationStructures & GetMyCharacterStructures include
    // V24 integer state, upkeepState, and wars fields
    for method in ["GetMyCorporationStructures", "GetMyCharacterStructures"] {
        let dir_rep = harness
            .call_ok("structureDirectory", None, method, &[], &kw)
            .await;
        let PyRep::Dict(entries) = dir_rep else {
            panic!("expected Dict from structureDirectory.{method}");
        };
        let (_, st_kv) = entries
            .iter()
            .find(|(k, _)| k.as_i64() == Some(st_id))
            .expect("structure entry present");
        assert_eq!(st_kv.dict_get("state"), Some(&PyRep::Integer(110)));
        assert_eq!(st_kv.dict_get("upkeepState"), Some(&PyRep::Integer(2)));
        assert_eq!(st_kv.dict_get("wars"), Some(&PyRep::List(vec![])));
    }

    // #1057: structureCargoDelivery.DropOffItems accepts V24 3-arg ([itemIDs], sourceLoc, structureID)
    // on uncored (quantum_core_installed=false) structures, returns movedItemIDs list, and emits OnItemChange
    let _ = harness.drain_notifications();
    let drop_rep = harness
        .call_ok(
            "structureCargoDelivery",
            None,
            "DropOffItems",
            &[
                PyRep::List(vec![PyRep::Integer(core_item_id)]),
                PyRep::Integer(ship_id),
                PyRep::Integer(st_id),
            ],
            &kw,
        )
        .await;
    assert_eq!(drop_rep, PyRep::List(vec![PyRep::Integer(core_item_id)]));
    ctx.db.with_snapshot(|snap| {
        let core = snap.items.get(&core_item_id).expect("dropped item");
        assert_eq!(core.location_id, st_id);
        assert_eq!(core.flag, InventoryFlag::Deliveries);
    });
    assert!(
        harness
            .drain_notifications()
            .iter()
            .any(|(ev, _)| ev == "OnItemChange"),
        "expected OnItemChange notification after DropOffItems"
    );

    // #1059: structureDirectory.GetStructureMapData returns 12-column CRowset.InsertNew sequences
    let map_rep = harness
        .call_ok(
            "structureDirectory",
            None,
            "GetStructureMapData",
            &[PyRep::Integer(i64::from(JITA))],
            &kw,
        )
        .await;
    let PyRep::List(map_rows) = map_rep else {
        panic!("expected List from GetStructureMapData");
    };
    let row = map_rows
        .iter()
        .find_map(|r| match r {
            PyRep::List(cols) if cols.get(2).and_then(PyRep::as_i64) == Some(st_id) => Some(cols),
            _ => None,
        })
        .expect("Astrahus 12-column row present");
    assert_eq!(row.len(), 12);
    assert_eq!(row[1].as_i64(), Some(35_832));
    assert_eq!(row[3].as_str(), Some("Playtest Astrahus"));
    assert_eq!(row[4].as_i64(), Some(i64::from(JITA)));
    assert_eq!(row[7], PyRep::Real(st_pos[0]));
    let _ = now;
}

/// Wire IT covering live-client Keepstar dock/undock `hangarViewState` parity (`#1069`)
/// across `stationSvc.Dock`, `beyonce.CmdDock`, `OnHangarViewStateUpdated`, and
/// `structureHangarViewMgr.GetMyHangarViewState` (`ContractValidationMode::Ratcheted`).
#[tokio::test]
async fn test_live_playtest_keepstar_dock_hangar_view_state_wire_ratcheted() {
    use eve_destiny::{Ball, MovementMode};
    use eve_server::services::station_structure::structure_lifecycle;
    use eve_testkit::client_harness::ContractValidationMode;
    use glam::DVec3;

    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    common::pin_clock(&ctx);
    let char_id = PILOT;
    let mut sess = login_session(&ctx, 106_901).await;
    let corp_id = sess.corporation_id.expect("corp_id");
    let ship_id = sess.ship_id.expect("ship_id");
    let st_id = 1_001_896_944_936_i64;
    let svc_mod_id = 1_897_011_240_i64;
    let st_pos = [15_000.0, 0.0, 0.0];
    let kw = HashMap::new();

    let keepstar_profile =
        structure_lifecycle::structure_profile(&ctx, 35_834).expect("Keepstar profile");
    let ship_type_id = ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = JITA;
            ch.active_ship_id = ship_id;
        }
        let ship_tid = if let Some(ship) = snap.items.get_mut(&ship_id) {
            ship.location_id = i64::from(JITA);
            ship.flag = InventoryFlag::Hangar;
            ship.type_id
        } else {
            606
        };
        snap.structures.insert(
            st_id,
            eve_db::UpwellStructureRecord {
                structure_id: st_id,
                type_id: 35_834, // Keepstar
                owner_corp_id: corp_id,
                solar_system_id: JITA,
                name: "Playtest Keepstar".into(),
                position: st_pos,
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 120,
                shield_hp: keepstar_profile.shield_hp,
                armor_hp: keepstar_profile.armor_hp,
                hull_hp: keepstar_profile.hull_hp,
                ..Default::default()
            },
        );
        ship_tid
    });

    sess.station_id = None;
    sess.structure_id = None;
    sess.solar_system_id = Some(JITA);

    let sys_h = ctx.systems.get_or_spawn(JITA);
    let _ = sys_h
        .spawn_ball(Ball {
            id: st_id,
            type_id: 35_834,
            position: DVec3::from_array(st_pos),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1.0e9,
            radius: 5_000.0,
            speed_fraction: 0.0,
            mode: MovementMode::Rigid,
        })
        .await;
    let _ = sys_h
        .spawn_ball(Ball {
            id: ship_id,
            type_id: ship_type_id,
            position: DVec3::new(st_pos[0] + 1_500.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1.0e6,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;

    let mut harness = common::wrap_wire_harness(&ctx, sess)
        .with_mode(ContractValidationMode::Ratcheted);

    // 1. LowPower Keepstar dock via stationSvc.Dock -> OnHangarViewStateUpdated + GetMyHangarViewState.
    ctx.advance_secs(12);
    let dock_out = harness
        .call_exchange("stationSvc", None, "Dock", &[PyRep::Integer(st_id)], &kw)
        .await;
    assert!(dock_out.violations.is_empty(), "violations: {:?}", dock_out.violations);
    assert!(dock_out.result.is_ok(), "stationSvc.Dock failed: {:?}", dock_out.result);

    let hv_args = dock_out
        .notifications
        .iter()
        .find(|(ev, _)| ev == "OnHangarViewStateUpdated")
        .map(|(_, args)| args)
        .expect("OnHangarViewStateUpdated notification on stationSvc.Dock");
    assert_eq!(hv_args.len(), 2);
    assert_eq!(hv_args[0].as_i64(), Some(st_id));
    let PyRep::KeyVal(hv_kv) = &hv_args[1] else {
        panic!("hangarViewState must be KeyVal, got {:?}", hv_args[1]);
    };
    assert_eq!(hv_kv["characterID"].as_i64(), Some(char_id));
    assert_eq!(hv_kv["structureID"].as_i64(), Some(st_id));
    assert_eq!(hv_kv["structureTypeID"].as_i64(), Some(35_834));
    assert_eq!(hv_kv["shipID"].as_i64(), Some(ship_id));
    assert_eq!(hv_kv["shipTypeID"].as_i64(), Some(i64::from(ship_type_id)));
    assert_eq!(hv_kv["upkeepState"].as_i64(), Some(2));
    assert_eq!(hv_kv["operatingState"].as_i64(), Some(110));
    assert_eq!(hv_kv["state"].as_i64(), Some(110));
    assert_eq!(
        hv_kv["damageState"],
        PyRep::Tuple(vec![PyRep::Real(1.0), PyRep::Real(1.0), PyRep::Real(1.0)])
    );
    assert_eq!(hv_kv["timerProgress"], PyRep::None);
    assert_eq!(hv_kv["timerIsProgressing"].as_bool(), Some(false));
    assert_eq!(hv_kv["timerIsPaused"].as_bool(), Some(false));
    assert_eq!(hv_kv["timerEndAt"], PyRep::None);

    let get_hv_out = harness
        .call_exchange("structureHangarViewMgr", None, "GetMyHangarViewState", &[], &kw)
        .await;
    assert!(
        get_hv_out.violations.is_empty(),
        "violations: {:?}",
        get_hv_out.violations
    );
    assert_eq!(get_hv_out.result.as_ref().expect("GetMyHangarViewState"), &hv_args[1]);

    // 2. Undock, bring Keepstar to FullPower with an online service module, and dock via beyonce.CmdDock.
    ctx.advance_secs(12);
    let undock_out = harness
        .call_exchange("stationSvc", None, "Undock", &[], &kw)
        .await;
    assert!(
        undock_out.violations.is_empty(),
        "violations: {:?}",
        undock_out.violations
    );
    let undock_res = undock_out.result.expect("Undock result");
    let PyRep::KeyVal(undock_kv) = &undock_res else {
        panic!("Undock must return KeyVal, got {undock_res:?}");
    };
    let beyonce_oid = undock_kv["beyonceBoundID"].as_i64().expect("beyonceBoundID") as u64;

    ctx.advance_secs(12);
    let _ = sys_h
        .spawn_ball(Ball {
            id: ship_id,
            type_id: ship_type_id,
            position: DVec3::new(st_pos[0] + 1_500.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1.0e6,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(st) = snap.structures.get_mut(&st_id) {
            st.fuel_blocks = 5_000;
        }
        snap.items.insert(
            svc_mod_id,
            InventoryItemRecord {
                item_id: svc_mod_id,
                type_id: 35_894, // Standup Cloning Center I
                owner_id: corp_id,
                location_id: st_id,
                flag: InventoryFlag::ServiceSlot0,
                quantity: 1,
                singleton: true,
                ..InventoryItemRecord::default()
            },
        );
        snap.module_online_states.insert(svc_mod_id, true);
    });

    let cmd_dock_out = harness
        .call_exchange(
            "beyonce",
            Some(beyonce_oid),
            "CmdDock",
            &[PyRep::Integer(st_id), PyRep::Integer(ship_id)],
            &kw,
        )
        .await;
    assert!(
        cmd_dock_out.violations.is_empty(),
        "violations: {:?}",
        cmd_dock_out.violations
    );
    assert!(
        cmd_dock_out.result.is_ok(),
        "beyonce.CmdDock failed: {:?}",
        cmd_dock_out.result
    );

    let full_hv_args = cmd_dock_out
        .notifications
        .iter()
        .find(|(ev, _)| ev == "OnHangarViewStateUpdated")
        .map(|(_, args)| args)
        .expect("OnHangarViewStateUpdated notification on beyonce.CmdDock");
    assert_eq!(full_hv_args.len(), 2);
    let PyRep::KeyVal(full_kv) = &full_hv_args[1] else {
        panic!("hangarViewState must be KeyVal");
    };
    assert_eq!(full_kv["upkeepState"].as_i64(), Some(1));
    assert_eq!(full_kv["operatingState"].as_i64(), Some(110));
    assert_eq!(full_kv["timerIsProgressing"].as_bool(), Some(false));
    assert_eq!(full_kv["timerIsPaused"].as_bool(), Some(false));

    let get_full_out = harness
        .call_exchange("structureHangarViewMgr", None, "GetMyHangarViewState", &[], &kw)
        .await;
    assert!(
        get_full_out.violations.is_empty(),
        "violations: {:?}",
        get_full_out.violations
    );
    assert_eq!(
        get_full_out.result.as_ref().expect("GetMyHangarViewState"),
        &full_hv_args[1]
    );

    // 3. Final clean undock.
    ctx.advance_secs(12);
    let final_undock = harness
        .call_exchange("stationSvc", None, "Undock", &[], &kw)
        .await;
    assert!(
        final_undock.violations.is_empty(),
        "violations: {:?}",
        final_undock.violations
    );
    assert!(
        final_undock.result.is_ok(),
        "final Undock failed: {:?}",
        final_undock.result
    );
}

#[tokio::test]
async fn test_1066_advancetime_partial_skill_training_pushes_notifications_and_aligned_queue_times() {
    use eve_db::{TrainedSkillRecord, VirtualServerClock};
    use eve_testkit::client_harness::ContractValidationMode;
    use std::sync::Arc;

    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    let base_unix = 1_800_000_000_u64;
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(base_unix)));
    let char_id: i64 = 90_000_003;
    let skill_tid: u32 = 3402;
    ctx.db
        .provision_gm_account("gm_1066", "gm-1066-secret", char_id, "GM 1066");
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.clone_grade = 2;
            ch.skill_points = 45_255.0;
        }
        snap.paused_skill_queues.remove(&char_id);
        snap.skills.entry(char_id).or_default().insert(
            skill_tid,
            TrainedSkillRecord {
                type_id: skill_tid,
                level: 4,
                skill_points: 45_255.0,
            },
        );
    });

    let kw = HashMap::new();
    let mut harness = crate::common::new_wire_harness(&ctx, 106_601)
        .with_mode(ContractValidationMode::Ratcheted);
    harness
        .call_ok(
            "authentication",
            None,
            "Login",
            &[
                PyRep::String("gm_1066".into()),
                PyRep::String("gm-1066-secret".into()),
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

    harness
        .call_ok(
            "skillMgr2",
            None,
            "SaveSkillQueue",
            &[PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(i64::from(skill_tid)),
                PyRep::Integer(5),
            ])])],
            &kw,
        )
        .await;
    let _ = harness.drain_notifications();

    let client_wall_ft = harness
        .call_ok("machoNet", None, "GetTime", &[], &kw)
        .await
        .as_i64()
        .expect("initial machoNet.GetTime");
    let initial_queue = harness
        .call_ok("skillMgr2", None, "GetSkillQueue", &[], &kw)
        .await;
    let PyRep::List(ref init_entries) = initial_queue else {
        panic!("GetSkillQueue must return List, got {initial_queue:?}");
    };
    assert_eq!(init_entries.len(), 1);
    let init_dur = init_entries[0]
        .dict_get("durationSeconds")
        .and_then(|v| v.as_f64())
        .expect("initial durationSeconds");
    let init_end_ft = init_entries[0]
        .dict_get("trainingEndTime")
        .and_then(|v| v.as_i64())
        .expect("initial trainingEndTime");
    let init_eot = harness
        .call_ok("skillMgr2", None, "GetEndOfTraining", &[], &kw)
        .await
        .as_i64()
        .expect("initial GetEndOfTraining");
    assert_eq!(init_eot, init_end_ft);

    // Run `/advancetime 3600` followed by `/advancetime 86400` (+25h total, partial on level 5).
    harness
        .call_ok(
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/advancetime 3600".into())],
            &kw,
        )
        .await;
    let adv_notifs_1 = harness.drain_notifications();
    assert!(
        adv_notifs_1
            .iter()
            .any(|(ev, _)| ev == "OnServerSkillsChanged"),
        "/advancetime 3600 must push OnServerSkillsChanged for partial training"
    );
    assert!(
        adv_notifs_1
            .iter()
            .any(|(ev, _)| ev == "OnNewSkillQueueSaved"),
        "/advancetime 3600 must push OnNewSkillQueueSaved for partial training"
    );

    harness
        .call_ok(
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/advancetime 86400".into())],
            &kw,
        )
        .await;
    let adv_notifs_2 = harness.drain_notifications();
    assert!(
        !adv_notifs_2
            .iter()
            .any(|(ev, _)| ev == "OnSkillTrained" || ev == "DoSimClockRebase"),
        "partial /advancetime must not emit OnSkillTrained or DoSimClockRebase"
    );

    let skills_changed_args = adv_notifs_2
        .iter()
        .find(|(ev, _)| ev == "OnServerSkillsChanged")
        .map(|(_, args)| args)
        .expect("OnServerSkillsChanged emitted on /advancetime 86400");
    let PyRep::Dict(ref skill_infos) = skills_changed_args[0] else {
        panic!("OnServerSkillsChanged arg0 must be Dict");
    };
    let pushed_sp = skill_infos
        .iter()
        .find(|(k, _)| k.as_i64() == Some(i64::from(skill_tid)))
        .and_then(|(_, v)| v.dict_get("trainedSkillPoints"))
        .and_then(|v| v.as_f64())
        .expect("trainedSkillPoints in OnServerSkillsChanged");
    let db_sp = ctx
        .db
        .with_snapshot(|s| s.skills[&char_id][&skill_tid].skill_points);
    assert!(
        (pushed_sp - db_sp).abs() < 1e-4 && db_sp > 45_255.0,
        "pushed SP ({pushed_sp}) must match updated DB SP ({db_sp}) > 45255.0"
    );

    let queue_saved_args = adv_notifs_2
        .iter()
        .find(|(ev, _)| ev == "OnNewSkillQueueSaved")
        .map(|(_, args)| args)
        .expect("OnNewSkillQueueSaved emitted on /advancetime 86400");
    let PyRep::List(ref saved_entries) = queue_saved_args[0] else {
        panic!("OnNewSkillQueueSaved arg0 must be List");
    };
    assert_eq!(saved_entries.len(), 1);
    let entry_0 = &saved_entries[0];
    let new_start_ft = entry_0
        .dict_get("trainingStartTime")
        .and_then(|v| v.as_i64())
        .expect("updated trainingStartTime");
    let new_end_ft = entry_0
        .dict_get("trainingEndTime")
        .and_then(|v| v.as_i64())
        .expect("updated trainingEndTime");
    let new_dur = entry_0
        .dict_get("durationSeconds")
        .and_then(|v| v.as_f64())
        .expect("updated durationSeconds");

    assert_eq!(
        new_start_ft, client_wall_ft,
        "trainingStartTime must stay anchored to client wallclock after /advancetime"
    );
    assert!(
        (init_dur - new_dur - 90_000.0).abs() < 1.0,
        "durationSeconds must decrease by 90000s (init={init_dur}, new={new_dur})"
    );
    let remaining_ticks = new_end_ft - client_wall_ft;
    let init_remaining_ticks = init_end_ft - client_wall_ft;
    assert!(
        (init_remaining_ticks - remaining_ticks - 90_000 * 10_000_000).abs() <= 20_000_000,
        "client-relative remaining time (end - wallclock) must shrink by ~90000s"
    );

    let eot_after = harness
        .call_ok("skillMgr2", None, "GetEndOfTraining", &[], &kw)
        .await
        .as_i64()
        .expect("post-/advancetime GetEndOfTraining");
    assert_eq!(eot_after, new_end_ft);

    let skills_rpc = harness
        .call_ok("skillMgr2", None, "GetSkills", &[], &kw)
        .await;
    let PyRep::Dict(ref skills_dict) = skills_rpc else {
        panic!("wire GetSkills must return Dict");
    };
    let wire_sp = skills_dict
        .iter()
        .find(|(k, _)| k.as_i64() == Some(i64::from(skill_tid)))
        .and_then(|(_, v)| v.dict_get("trainedSkillPoints"))
        .and_then(|v| v.as_f64())
        .expect("trainedSkillPoints from GetSkills");
    assert!((wire_sp - db_sp).abs() < 1e-4);
}

#[tokio::test]
async fn test_issue_1116_isd_polaris_session_includes_bloodline_and_gender() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.db
        .provision_gm_account("gm_1116", "gm-1116-secret", 90_000_003, "ISD Polaris");

    let kw = HashMap::new();
    let mut harness = crate::common::new_wire_harness(&ctx, 111_601)
        .with_mode(eve_testkit::client_harness::ContractValidationMode::Ratcheted);
    harness
        .call_ok(
            "authentication",
            None,
            "Login",
            &[
                PyRep::String("gm_1116".into()),
                PyRep::String("gm-1116-secret".into()),
            ],
            &kw,
        )
        .await;
    let sel_out = harness
        .call_exchange(
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            &[PyRep::Integer(90_000_003)],
            &kw,
        )
        .await;
    assert!(sel_out.result.is_ok(), "SelectCharacterID failed: {:?}", sel_out.result);
    assert!(
        !sel_out.session_change_packets.is_empty(),
        "SelectCharacterID must emit SessionChangeNotification"
    );

    let extract_change_dict = |pkt_rep: &PyRep| -> HashMap<String, (PyRep, PyRep)> {
        let pkt = eve_machonet::MachoPacket::from_pyrep(pkt_rep).expect("MachoPacket");
        let PyRep::Tuple(outer) = pkt.payload else { panic!("expected Tuple payload") };
        let PyRep::Tuple(inner) = &outer[1] else { panic!("expected inner tuple") };
        let PyRep::Dict(entries) = &inner[1] else { panic!("expected Dict changes") };
        entries
            .iter()
            .filter_map(|(k, v)| {
                let key = k.as_str()?.to_string();
                let PyRep::Tuple(pair) = v else { return None };
                Some((key, (pair[0].clone(), pair[1].clone())))
            })
            .collect()
    };

    let changes = extract_change_dict(&sel_out.session_change_packets[0]);
    assert_eq!(
        changes.get("bloodlineID"),
        Some(&(PyRep::None, PyRep::Integer(1)))
    );
    assert_eq!(
        changes.get("raceID"),
        Some(&(PyRep::None, PyRep::Integer(1)))
    );
    assert_eq!(
        changes.get("genderID"),
        Some(&(PyRep::None, PyRep::Integer(0)))
    );

    // Updating bloodline or gender on the active character updates session and emits SessionChangeNotification.
    let bl_out = harness
        .call_exchange(
            "charUnboundMgr",
            None,
            "UpdateCharacterBloodline",
            &[PyRep::Integer(90_000_003), PyRep::Integer(2)],
            &kw,
        )
        .await;
    assert_eq!(bl_out.result.unwrap(), PyRep::Bool(true));
    assert!(!bl_out.session_change_packets.is_empty());
    let bl_changes = extract_change_dict(&bl_out.session_change_packets[0]);
    assert_eq!(
        bl_changes.get("bloodlineID"),
        Some(&(PyRep::Integer(1), PyRep::Integer(2)))
    );

    let gd_out = harness
        .call_exchange(
            "charUnboundMgr",
            None,
            "UpdateCharacterGender",
            &[PyRep::Integer(90_000_003), PyRep::Integer(1)],
            &kw,
        )
        .await;
    assert_eq!(gd_out.result.unwrap(), PyRep::Bool(true));
    assert!(!gd_out.session_change_packets.is_empty());
    let gd_changes = extract_change_dict(&gd_out.session_change_packets[0]);
    assert_eq!(
        gd_changes.get("genderID"),
        Some(&(PyRep::Integer(0), PyRep::Integer(1)))
    );
}
