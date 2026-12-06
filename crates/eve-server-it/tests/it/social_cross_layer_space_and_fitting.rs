//! Relocated cross-layer space, fitting, mining, and cluster integration tests exercising social RPCs/slash.

#![forbid(unsafe_code)]

use eve_db::corp_roles;
use eve_db::{AccountRecord, InventoryFlag, InventoryItemRecord, IskCents, WorldRepository};
use eve_destiny::{Ball, CombatState, DVec3, MovementMode, SlimItemMeta};
use eve_machonet::{service_roles, SessionState};
use eve_proto::quasar::{
    EvePublicRequest, GoogleAny, GoogleDuration, QuasarDescriptorRegistry, TYPE_GOOGLEAPIS_PREFIX,
};
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::SdeRegistry;
use eve_server::quasar_gateway::{
    PublicGatewayRouter, STATUS_BAD_REQUEST, STATUS_FORBIDDEN, STATUS_NOT_FOUND, STATUS_OK,
};
use eve_server::router::{BoundObjectEntry, PendingMachoNotification, ServerContext};
use eve_server::services::{auth_cache, quasar_social_chat, station_structure};
use eve_server::services::serverops_cluster::{
    complete_cluster_downtime_restart, start_daily_downtime_window,
};
use eve_server::sp6_lifecycle::on_advance_secs;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn test_ctx() -> ServerContext {
    ServerContext::with_sde_and_repository(shared_sde(), Arc::new(WorldRepository::with_demo_seed()))
        .with_seeded_rng(eve_server::rng::TEST_MODE_DEFAULT_SEED)
        .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
        .with_service_layer_bundle(eve_server_social::service_layer_bundle())
}

async fn wire_rpc(
    ctx: &ServerContext,
    sess: &mut SessionState,
    service: &str,
    bound_id: Option<u64>,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, eve_proto::BridgeRpcError> {
    let mut harness = crate::common::borrow_wire_harness(ctx, sess)
        .with_mode(eve_testkit::client_harness::ContractValidationMode::ReportOnly);
    harness.transport_mut().preserve_char_notifications = true;
    harness
        .call_exchange(service, bound_id, method, args, kwargs)
        .await
        .result
        .map_err(|err| eve_proto::BridgeRpcError {
            code: err.code,
            message: err.message,
            client_error: None,
        })
}


fn make_auth_session(session_id: u64) -> SessionState {
    let mut sess = SessionState::new(session_id);
    sess.role = service_roles::ROLE_PLAYER;
    sess.language_id = "EN".to_string();
    sess
}

fn list_len(rep: &PyRep) -> usize {
    match rep {
        PyRep::List(v) | PyRep::Tuple(v) => v.len(),
        PyRep::Rowset { rows, .. } => rows.len(),
        PyRep::Dict(v) => v.len(),
        PyRep::KeyVal(m) => m.len(),
        _ => 0,
    }
}

async fn dispatch_auth_or_social(
    ctx: &ServerContext,
    sess: &mut SessionState,
    svc: &str,
    method: &str,
    args: &[PyRep],
    kw: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    if let Some(res) = auth_cache::handle(ctx, sess, svc, method, args, kw).await {
        res
    } else {
        wire_rpc(&ctx, sess, svc, None, method, args, kw).await
    }
}

fn stacking_ensure_char(
    ctx: &ServerContext,
    char_id: i64,
    corp_id: i64,
    station_id: Option<i64>,
    sys_id: u32,
    ship_id: i64,
) {
    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = char_id as u64;
        ch.name = format!("Pilot_{char_id}");
        ch.corporation_id = corp_id;
        ch.station_id = station_id;
        ch.structure_id = None;
        ch.solar_system_id = sys_id;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        snap.accounts.insert(
            format!("user_{char_id}"),
            AccountRecord {
                user_id: char_id as u64,
                username: format!("user_{char_id}"),
                password_token: String::new(),
                role: 0,
                banned_until_unix: None,
                ban_reason: None,
            },
        );
    });
    let _ = ctx
        .db
        .acquire_online_lock(char_id as u64, char_id as u64, Some(char_id), true, ctx.now_unix_secs());
}

fn stacking_make_session(
    char_id: i64,
    corp_id: i64,
    station_id: Option<i64>,
    sys_id: Option<u32>,
    ship_id: Option<i64>,
) -> SessionState {
    let mut sess = SessionState::new(char_id as u64);
    sess.user_id = Some(char_id as u64);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(corp_id);
    sess.station_id = station_id;
    sess.structure_id = None;
    sess.solar_system_id = sys_id;
    sess.ship_id = ship_id;
    sess
}

fn stacking_make_bound(object_id: i64, char_id: i64) -> BoundObjectEntry {
    BoundObjectEntry::new(
        10_001,
        1,
        char_id as u64,
        char_id,
        "invbroker".into(),
        object_id,
        format!("N=10001:{object_id}"),
        1,
    )
}

fn stacking_insert_item(
    ctx: &ServerContext,
    item_id: i64,
    type_id: u32,
    owner_id: i64,
    location_id: i64,
    flag: InventoryFlag,
    quantity: i32,
    singleton: bool,
) {
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            item_id,
            InventoryItemRecord {
                item_id,
                type_id,
                owner_id,
                location_id,
                flag,
                quantity,
                singleton,
                ..Default::default()
            },
        );
    });
}

fn stacking_grant_tayra_cargo_skills(ctx: &ServerContext, char_id: i64) {
    ctx.db.with_mut_snapshot(|snap| {
        let sk_map = snap.skills.entry(char_id).or_default();
        for sk in [3327_u32, 3342, 3392, 3394] {
            sk_map.insert(
                sk,
                eve_db::TrainedSkillRecord {
                    type_id: sk,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }
    });
}

fn ship_attr_changes_for(
    notifs: &[PendingMachoNotification],
    ship_id: i64,
    attr_id: u16,
) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let target_attr = i64::from(attr_id);
    for n in notifs.iter().filter(|n| n.event == "OnModuleAttributeChanges") {
        let Some(PyRep::List(entries)) = n.args.first() else {
            continue;
        };
        for entry in entries {
            let PyRep::Tuple(t) = entry else {
                continue;
            };
            if t.get(2).and_then(PyRep::as_i64) == Some(ship_id)
                && t.get(3).and_then(PyRep::as_i64) == Some(target_attr)
            {
                if let (Some(new_val), Some(old_val)) = (
                    t.get(5).and_then(PyRep::as_f64),
                    t.get(6).and_then(PyRep::as_f64),
                ) {
                    out.push((new_val, old_val));
                }
            }
        }
    }
    out
}

fn stacking_assert_ship_attr_delta(
    notifs: &[PendingMachoNotification],
    ship_id: i64,
    attr_id: u16,
    expected_new: f64,
    expected_old: f64,
    label: &str,
) {
    let changes = ship_attr_changes_for(notifs, ship_id, attr_id);
    assert!(
        changes
            .iter()
            .any(|&(new_v, old_v)| (new_v - expected_new).abs() < 1e-6 && (old_v - expected_old).abs() < 1e-6),
        "{label}: expected attr {attr_id} delta {expected_old} -> {expected_new} on ship {ship_id}, got {changes:?} (notifs={notifs:?})"
    );
}

fn make_item(
    item_id: i64,
    type_id: u32,
    owner_id: i64,
    location_id: i64,
    flag: InventoryFlag,
    quantity: i32,
) -> InventoryItemRecord {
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
}

fn extract_macho_bound_id(rep: &PyRep) -> u64 {
    let sub_rep = match rep {
        PyRep::Tuple(items) => items.first().unwrap_or(rep),
        other => other,
    };
    let PyRep::SubStruct(sub) = sub_rep else {
        panic!("expected SubStruct bound object ref, got {rep:?}");
    };
    let PyRep::SubStream(inner) = sub.as_ref() else {
        panic!("expected SubStream bound object ref, got {sub:?}");
    };
    let PyRep::Tuple(items) = inner.as_ref() else {
        panic!("expected Tuple bound object ref, got {inner:?}");
    };
    let oid_str = items
        .first()
        .and_then(|v| v.as_str())
        .expect("bound oid string");
    oid_str
        .split(':')
        .nth(1)
        .and_then(|n| n.parse::<u64>().ok())
        .expect("numeric bound id")
}

fn make_session(user_id: i64, char_id: i64, sys_id: u32, ship_id: i64) -> SessionState {
    let mut sess = SessionState::new(user_id as u64);
    sess.user_id = Some(user_id as u64);
    sess.role = service_roles::ROLE_PLAYER;
    sess.character_id = Some(char_id);
    sess.solar_system_id = Some(sys_id);
    sess.ship_id = Some(ship_id);
    sess
}

#[tokio::test]
async fn sqlite_restart_select_character_reconnects_pod_into_space() {
    let base_ctx = test_ctx();
    let db_path = std::env::temp_dir().join(format!(
        "evomu_sqlite_restart_pod_{}.sqlite",
        uuid::Uuid::new_v4()
    ));
    let repo = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open sqlite"));
    repo.with_mut_snapshot(|snap| {
        *snap = WorldRepository::create_demo_snapshot();
    });
    let sde = Arc::clone(&base_ctx.sde);
    let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), repo)
        .with_seeded_rng(eve_server::rng::TEST_MODE_DEFAULT_SEED)
        .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
        .with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let sys_id = 30_000_142_u32;
    let victim = 90_000_001_i64;
    let eject_ship = 300_200_101_i64;
    let eject_pos = DVec3::new(50_000.0, 2_000.0, -1_000.0);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            eject_ship,
            InventoryItemRecord {
                item_id: eject_ship,
                type_id: 587,
                owner_id: victim,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.item_positions.insert(eject_ship, [eject_pos.x, eject_pos.y, eject_pos.z]);
        if let Some(ch) = snap.characters.get_mut(&victim) {
            ch.active_ship_id = eject_ship;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
        }
    });
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let cs = ctx.build_ship_combat_state(victim, eject_ship, 587);
    sys_handle.try_spawn_ball_with_combat(
        Ball {
            id: eject_ship,
            type_id: 587,
            position: eject_pos,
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
    let mut sess = SessionState::new(701);
    sess.user_id = Some(1);
    sess.character_id = Some(victim);
    sess.solar_system_id = Some(sys_id);
    sess.ship_id = Some(eject_ship);
    let kw = HashMap::new();
    let eject_resp = wire_rpc(&ctx, &mut sess, "ship", None, "Eject", &[], &kw)
        .await
        .expect("ship.Eject succeeds");
    let ejected_pod_id = match eject_resp {
        PyRep::Integer(cid) => cid,
        PyRep::KeyVal(kv) => kv
            .iter()
            .find_map(|(k, v)| (k == "capsuleID" || k == "shipID").then_some(v).and_then(|v| v.as_i64()))
            .expect("capsuleID in ship.Eject KeyVal"),
        other => panic!("expected capsule id from ship.Eject, got {other:?}"),
    };
    drop(sys_handle);
    drop(ctx);

    let restarted_repo = Arc::new(WorldRepository::open_sqlite(&db_path).expect("reopen sqlite"));
    let restarted_ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), restarted_repo)
        .with_seeded_rng(eve_server::rng::TEST_MODE_DEFAULT_SEED)
        .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
        .with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let restarted_sys = restarted_ctx.systems.get_or_spawn(sys_id);
    assert!(
        restarted_sys
            .get_ball_snapshot(ejected_pod_id)
            .await
            .expect("query pod ball before login")
            .is_none(),
        "offline character pod must not spawn on actor boot before SelectCharacterID"
    );
    let mut restarted_sess = SessionState::new(702);
    restarted_sess.user_id = Some(1);
    wire_rpc(&restarted_ctx, &mut restarted_sess, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(victim)], &kw)
        .await
        .expect("SelectCharacterID reconnects pilot into space after SQLite restart");
    assert_eq!(restarted_sess.character_id, Some(victim));
    assert_eq!(restarted_sess.solar_system_id, Some(sys_id));
    assert_eq!(restarted_sess.ship_id, Some(ejected_pod_id));
    let reconnected_pod_ball = restarted_sys
        .get_ball_snapshot(ejected_pod_id)
        .await
        .expect("query pod ball after SelectCharacterID")
        .expect("SelectCharacterID spawns pilot pod on grid");
    assert_eq!(
        reconnected_pod_ball.1.position,
        eject_pos + DVec3::new(150.0, 0.0, 0.0)
    );
    let _ = std::fs::remove_file(&db_path);
}


#[tokio::test]
async fn npc_destruction_paths_stream_standing_notifications_over_macho_tcp() {
    let mut ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let mut sde = (*ctx.sde).clone();
    sde.groups.entry(674).or_insert(eve_sde::GroupInfo {
        group_id: 674,
        category_id: 11,
        name: "Mission Caldari State Battleship".into(),
        anchorable: false,
        anchored: false,
        fittable_non_singleton: false,
        use_base_price: false,
        published: true,
    });
    let mut navy_bs = sde.types.get(&587).expect("Rifter base type in SDE").clone();
    navy_bs.type_id = 12_391;
    navy_bs.group_id = 674;
    navy_bs.category_id = 11;
    navy_bs.name = "Caldari Navy Raven".into();
    navy_bs.default_attributes.insert(562_u16, 0.03_f64);
    navy_bs.effect_ids.clear();
    sde.types.insert(12_391, navy_bs);
    ctx.sde = Arc::new(sde);
    let ctx = Arc::new(ctx);
    // Path 6: End-to-end TCP client socket delivery over `macho_listener::handle_macho_client`.
    // Verifies framed `OnStandingSet` + `OnStandingsModified` MachoNet packets arrive on the live
    // TCP socket when an NPC is destroyed in space.
    use eve_server::macho_listener::{handle_macho_client, read_framed_pyrep, write_framed_pyrep};
    use eve_machonet::{
        placebo_crypto_hash, CryptoChallengePacket, CryptoHandshakeAck, CryptoHandshakeResult,
        CryptoRequestPacket, CryptoServerHandshake, MachoAddress, MachoPacket, MachoPacketType,
        VersionExchange, MACHO_PROXY_NODE_ID,
    };

    
    
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test macho tcp listener");
    let addr = listener.local_addr().unwrap();
    let srv_ctx = Arc::clone(&ctx);
    let accept_task = tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let _ = handle_macho_client(stream, srv_ctx).await;
        }
    });

    let mut sock = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect to macho tcp listener");
    let _hello = read_framed_pyrep(&mut sock).await.unwrap().unwrap();
    write_framed_pyrep(&mut sock, &VersionExchange::default().to_pyrep())
        .await
        .unwrap();
    write_framed_pyrep(&mut sock, &CryptoRequestPacket::placebo().to_pyrep())
        .await
        .unwrap();
    let cc_rep = read_framed_pyrep(&mut sock).await.unwrap().unwrap();
    assert_eq!(cc_rep.as_str(), Some("OK CC"));
    let mut live_upd = CryptoChallengePacket::new_password_login("demo", "demo-secret");
    live_upd.user_password = None;
    write_framed_pyrep(&mut sock, &live_upd.to_pyrep())
        .await
        .unwrap();
    let _ = read_framed_pyrep(&mut sock).await.unwrap().unwrap();
    write_framed_pyrep(
        &mut sock,
        &CryptoChallengePacket::new_password_login("demo", "demo-secret").to_pyrep(),
    )
    .await
    .unwrap();
    let srv_hs = CryptoServerHandshake::from_pyrep(&read_framed_pyrep(&mut sock).await.unwrap().unwrap())
        .expect("CryptoServerHandshake");
    write_framed_pyrep(
        &mut sock,
        &(CryptoHandshakeResult {
            challenge_response_hash: placebo_crypto_hash(&srv_hs.server_challenge),
            func_output: Vec::new(),
            func_result: eve_proto::PyRep::Integer(0),
        })
        .to_pyrep(),
    )
    .await
    .unwrap();
    let ack = CryptoHandshakeAck::from_pyrep(&read_framed_pyrep(&mut sock).await.unwrap().unwrap())
        .expect("CryptoHandshakeAck");
    let init_pkt =
        MachoPacket::from_pyrep(&read_framed_pyrep(&mut sock).await.unwrap().unwrap()).unwrap();
    let MachoAddress::Client { client_id, .. } = init_pkt.destination else {
        panic!("expected Client destination");
    };
    let _sess_chg =
        MachoPacket::from_pyrep(&read_framed_pyrep(&mut sock).await.unwrap().unwrap()).unwrap();

    let sel_call = MachoPacket {
        packet_type: MachoPacketType::CallReq,
        source: MachoAddress::Client {
            client_id,
            call_id: 1,
            service: None,
        },
        destination: MachoAddress::Node {
            node_id: MACHO_PROXY_NODE_ID,
            service: Some("charUnboundMgr".to_string()),
            call_id: 0,
        },
        user_id: Some(ack.user_id),
        payload: eve_proto::PyRep::Tuple(vec![eve_proto::PyRep::Tuple(vec![
            eve_proto::PyRep::Integer(0),
            eve_proto::PyRep::SubStream(Box::new(eve_proto::PyRep::Tuple(vec![
                eve_proto::PyRep::ascii_bytes("SelectCharacterID"),
                eve_proto::PyRep::Tuple(vec![eve_proto::PyRep::Integer(char_id)]),
                eve_proto::PyRep::Dict(Vec::new()),
            ]))),
        ])]),
        named_payload: std::collections::HashMap::new(),
    };
    write_framed_pyrep(&mut sock, &sel_call.to_pyrep())
        .await
        .unwrap();
    loop {
        let pkt = MachoPacket::from_pyrep(
            &tokio::time::timeout(
                std::time::Duration::from_secs(10),
                read_framed_pyrep(&mut sock),
            )
            .await
            .expect("SelectCharacterID timeout")
            .unwrap()
            .unwrap(),
        )
        .unwrap();
        if pkt.packet_type == MachoPacketType::CallRsp {
            break;
        }
    }

    // Clear stale queued notifications and standings, then destroy a Caldari Navy Raven in sys_d.
    let _ = ctx.drain_notifications_for_char(char_id);
    let sys_d: u32 = 30_000_149;
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().standings.clear();
    });
    let mut ent = eve_server::combat::npc_ai::npc_test_helpers::ExtendedNpcEntity {
        ball_id: 970_401,
        type_id: 12_391,
        faction_id: 500_027,
        archetype: "Navy".to_string(),
        solar_system_id: sys_d,
        spawn_group_id: 1,
        target_id: None,
        aggression_threat: HashMap::new(),
        threat_table: HashMap::new(),
        bounty_isk: 0.0,
        optimal_range: 15_000.0,
        orbit_range: 10_000.0,
        damage_vector: eve_destiny::DamageVector::default(),
        entropic_cycles: 0,
        drifter_overshield_hp: 0.0,
        drifter_doomsday_fired: false,
        web_speed_factor: 0.0,
        web_range: 0.0,
        scram_strength: 0.0,
        scram_range: 0.0,
        neut_amount: 0.0,
        ecm_jammed: false,
        remote_shield_rep: 0.0,
        remote_armor_rep: 0.0,
        remote_rep_range: 0.0,
        tag_drop_type_id: None,
        spawn_position: DVec3::ZERO,
        sleeper_wh_class: 0,
        custom_cargo_loot: None,
    };
    ent.faction_id = 500_001;
    eve_server::combat::npc_ai::npc_test_helpers::seed_npc_entity(&ctx, ent);
    ctx.systems
        .invoke_npc_death_hook(sys_d, 970_401, Some(char_id))
        .await;

    let extract_broadcast_args = |pkt: &MachoPacket| -> Option<(String, Vec<eve_proto::PyRep>)> {
        if pkt.packet_type != MachoPacketType::Notification {
            return None;
        }
        let MachoAddress::Broadcast { broadcast_id, .. } = &pkt.destination else {
            return None;
        };
        let eve_proto::PyRep::Tuple(outer) = &pkt.payload else {
            return None;
        };
        let eve_proto::PyRep::Tuple(inner) = outer.first()? else {
            return None;
        };
        let eve_proto::PyRep::SubStream(sub) = inner.get(1)? else {
            return None;
        };
        let eve_proto::PyRep::Tuple(sub_t) = sub.as_ref() else {
            return None;
        };
        let eve_proto::PyRep::Tuple(body_t) = sub_t.get(1)? else {
            return None;
        };
        let eve_proto::PyRep::Tuple(args) = body_t.get(1)? else {
            return None;
        };
        Some((broadcast_id.clone(), args.clone()))
    };

    let mut saw_wire_set = false;
    let mut saw_wire_mod = false;
    let wire_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while !(saw_wire_set && saw_wire_mod) {
        let rem = wire_deadline.saturating_duration_since(tokio::time::Instant::now());
        let rep = tokio::time::timeout(rem, read_framed_pyrep(&mut sock))
            .await
            .expect("timed out waiting for standing notification on TCP client socket")
            .unwrap()
            .expect("client socket closed prematurely");
        let pkt = MachoPacket::from_pyrep(&rep).unwrap();
        if let Some((ev, args)) = extract_broadcast_args(&pkt) {
            if ev == "OnStandingSet" {
                assert_eq!(args.first().and_then(|v| v.as_i64()), Some(500_001));
                assert_eq!(args.get(1).and_then(|v| v.as_i64()), Some(char_id));
                let st_val = args.get(2).and_then(|v| v.as_f64()).unwrap();
                assert!((st_val - (-0.03)).abs() < 1e-9);
                saw_wire_set = true;
            } else if ev == "OnStandingsModified" {
                let eve_proto::PyRep::List(mods) = args.first().expect("OnStandingsModified[0]") else {
                    panic!("expected List payload in OnStandingsModified");
                };
                assert!(mods.iter().any(|entry| {
                    matches!(entry, eve_proto::PyRep::Tuple(t)
                        if t.first().and_then(|v| v.as_i64()) == Some(500_001)
                            && t.get(1).and_then(|v| v.as_i64()) == Some(char_id)
                            && t.get(2).and_then(|v| v.as_f64()).is_some_and(|d| (d - (-0.03)).abs() < 1e-9))
                }));
                assert!(mods.iter().any(|entry| {
                    matches!(entry, eve_proto::PyRep::Tuple(t)
                        if t.first().and_then(|v| v.as_i64()) == Some(500_003)
                            && t.get(2).and_then(|v| v.as_f64()).is_some_and(|d| d < 0.0))
                }));
                saw_wire_mod = true;
            }
        }
    }
    assert!(saw_wire_set && saw_wire_mod);
    drop(sock);
    accept_task.abort();
}


#[tokio::test]
async fn gm_relocation_slash_commands_preserve_and_reset_arrival_protection() {
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let char_id = 91_486_401_i64;
    let ship_id = 1_091_486_401_i64;
    let target_ship = 1_091_486_402_i64;
    let target_char = 91_486_402_i64;
    let target_char_obo = 91_486_403_i64;
    let target_ship_obo = 1_091_486_403_i64;
    ctx.db.with_mut_snapshot(|snap| {
        for (cid, sid) in [(char_id, ship_id), (target_char, target_ship), (target_char_obo, target_ship_obo)] {
            let mut ch = snap.characters[&90_000_001].clone();
            ch.character_id = cid;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = sid;
            ch.solar_system_id = sys_id;
            snap.characters.insert(cid, ch);
            snap.items.insert(
                sid,
                InventoryItemRecord {
                    item_id: sid,
                    type_id: 587,
                    owner_id: cid,
                    location_id: sys_id as i64,
                    flag: InventoryFlag::Hangar,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
        }
    });
    let sys = ctx.systems.get_or_spawn(sys_id);
    for (cid, sid, pos) in [
        (target_char, target_ship, DVec3::new(1_500.0, 0.0, 0.0)),
        (target_char_obo, target_ship_obo, DVec3::new(1_600.0, 0.0, 0.0)),
    ] {
        sys.spawn_ball_with_meta(
            Ball {
                id: sid,
                type_id: 587,
                position: pos,
                velocity: DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 3.0,
                mass: 1_000_000.0,
                radius: 50.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState::default(),
            eve_destiny::SlimItemMeta {
                char_id: Some(cid),
                owner_id: cid,
                category_id: 6,
                group_id: 25,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    let spawn_player_protected = |vel: DVec3, speed_fraction: f64, mode: MovementMode| {
        let mut cs = CombatState::default();
        cs.capacitor = 1_000.0;
        cs.max_capacitor = 1_000.0;
        cs.apply_jump_cloak_and_invuln_timers(60);
        let ball = Ball {
            id: ship_id,
            type_id: 587,
            position: DVec3::ZERO,
            velocity: vel,
            max_velocity: 300.0,
            inertia: 3.0,
            mass: 1_000_000.0,
            radius: 50.0,
            speed_fraction,
            mode,
        };
        let meta = eve_destiny::SlimItemMeta {
            char_id: Some(char_id),
            owner_id: char_id,
            category_id: 6,
            group_id: 25,
            is_cloaked: true,
            ..Default::default()
        };
        (ball, cs, meta)
    };
    let kw = HashMap::new();
    let mut sess = SessionState::new(91_486);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.solar_system_id = Some(sys_id);
    sess.ship_id = Some(ship_id);
    sess.role = service_roles::ROLE_GM_MASK;
    // A3. Same-system in-space GM relocation via `slash.SlashCmd` (`/tr` / `/moveme`) moves
    //     the player ship while preserving gate cloak & arrival protection; stationary no-op
    //     `CmdStop` / `CmdSetSpeedFraction(0.0)` likewise leave cloak & protection intact.
    let (b2, c2, m2) = spawn_player_protected(DVec3::ZERO, 0.0, MovementMode::Stop);
    sys.spawn_ball_with_meta(b2, c2, m2).await.unwrap();
    let mut gm_sess = sess.clone();
    gm_sess.role = service_roles::ROLE_ADMIN | service_roles::ROLE_GMH;
    for slash_cmd in [format!("/tr {target_ship}"), format!("/moveme {target_ship_obo}")] {
        assert!(
            wire_rpc(&ctx, &mut gm_sess, "slash", None, "SlashCmd", &[PyRep::String(slash_cmd.clone())], &kw)
            .await
            .is_ok(),
            "same-system {slash_cmd} must succeed"
        );
        let (_, moved_ball) = sys.get_ball_snapshot(ship_id).await.unwrap().unwrap();
        assert!(
            moved_ball.position.length() > 1_000.0,
            "same-system {slash_cmd} must relocate ship in Ballpark"
        );
        let cs_gm = sys.get_combat_state(ship_id).await.unwrap().unwrap();
        assert!(cs_gm.is_cloaked && cs_gm.gate_cloak_remaining_ticks == 60);
        assert_eq!(cs_gm.undock_invulnerable_remaining_ticks, 60);
        assert!(cs_gm.is_protected());
    }

    // Cross-system GM `/tr <other_sys_id>` takes the ball and spawns a fresh uncloaked CombatState.
    let (bx, cx, mx) = spawn_player_protected(DVec3::ZERO, 0.0, MovementMode::Stop);
    sys.spawn_ball_with_meta(bx, cx, mx).await.unwrap();
    let other_sys_id = ctx
        .sde
        .solar_systems
        .keys()
        .copied()
        .find(|&sid| sid != sys_id)
        .expect("secondary SDE solar system");
    assert!(
        wire_rpc(&ctx, &mut gm_sess, "slash", None, "SlashCmd", &[PyRep::String(format!("/tr {other_sys_id}"))], &kw)
        .await
        .is_ok()
    );
    assert!(sys.get_ball_snapshot(ship_id).await.unwrap().is_none());
    let other_sys = ctx.systems.get_or_spawn(other_sys_id);
    let cs_cross = other_sys.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!(!cs_cross.is_cloaked && cs_cross.gate_cloak_remaining_ticks == 0 && !cs_cross.is_protected());

}


#[tokio::test]
async fn gm_heal_slash_emits_damage_state_change_and_corp_registry_reports_member_limit() {
    let ctx = test_ctx();
    let kw = HashMap::new();
    let corp_id = 98_000_001_i64;
    let ceo_id = 90_000_001_i64;
    let sys_id = 30_002_505_u32;
    let ship_id = 910_500_001_i64;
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
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&ceo_id) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = sys_id;
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: ceo_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });
    let sys = ctx.systems.get_or_spawn(sys_id);
    sys.spawn_ball_with_meta(
        Ball {
            id: ship_id,
            type_id: 587,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 350.0,
            inertia: 2.0,
            mass: 1_100_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
        CombatState {
            shield_hp: 500.0,
            max_shield_hp: 500.0,
            armor_hp: 517.5,
            max_armor_hp: 517.5,
            structure_hp: 500.0,
            max_structure_hp: 500.0,
            capacitor: 500.0,
            max_capacitor: 500.0,
            ..CombatState::default()
        },
        eve_destiny::SlimItemMeta {
            char_id: Some(ceo_id),
            owner_id: ceo_id,
            corp_id,
            category_id: 6,
            group_id: 25,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut ceo_sess = SessionState::default();
    ceo_sess.user_id = Some(1);
    ceo_sess.character_id = Some(ceo_id);
    ceo_sess.corporation_id = Some(corp_id);
    ceo_sess.solar_system_id = Some(sys_id);
    ceo_sess.ship_id = Some(ship_id);
    ceo_sess.corp_role = u64::MAX;
    // 5. #949: `/heal` in space restores ship HP and queues Destiny `OnDamageStateChange` (`[1.0, 1.0, 1.0]`)
    //    in the ballpark observer queue so V24 clients receive `DoDestinyUpdate`.
    let _ = sys
        .apply_damage(
            ship_id,
            eve_destiny::DamageVector {
                em: 400.0,
                thermal: 400.0,
                kinetic: 400.0,
                explosive: 100.0,
            },
        )
        .await;
    let pre_heal_cs = sys.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!(pre_heal_cs.shield_hp < 500.0 || pre_heal_cs.armor_hp < 500.0);
    let _ = sys.drain_observer_updates(ship_id).await;

    ceo_sess.role = u64::MAX;
    let mut heal_harness = crate::common::borrow_wire_harness(&ctx, &mut ceo_sess)
        .with_mode(eve_testkit::client_harness::ContractValidationMode::ReportOnly);
    heal_harness.transport_mut().preserve_char_notifications = true;
    let heal_ex = heal_harness
        .call_exchange(
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String("/heal".into())],
            &kw,
        )
        .await;
    let heal_rep = heal_ex.result.expect("/heal slash command should succeed");
    assert_eq!(heal_rep.dict_get("healed"), Some(&PyRep::Bool(true)));

    let fit_armor_hp = ctx
        .fit(ceo_id, ship_id)
        .expect("fit for healed ship")
        .ship
        .get_attribute(eve_sde::attr_ids::ARMOR_HP, &ctx.sde);
    let expected_armor_hp = 500.0_f64.max(fit_armor_hp);
    assert_eq!(expected_armor_hp, 517.5);
    let post_heal_cs = sys.get_combat_state(ship_id).await.unwrap().unwrap();
    assert_eq!(post_heal_cs.shield_hp, 500.0);
    assert_eq!(post_heal_cs.armor_hp, expected_armor_hp);
    assert_eq!(post_heal_cs.structure_hp, 500.0);

    let saw_full_heal_on_wire = heal_ex.frames.iter().any(|frame| {
        let eve_testkit::client_harness::ClientWireFrameKind::DoDestinyUpdate {
            updates: PyRep::List(entries),
            ..
        } = &frame.kind
        else {
            return false;
        };
        entries.iter().any(|outer| {
            let PyRep::Tuple(outer_t) = outer else {
                return false;
            };
            let Some(PyRep::Tuple(call_t)) = outer_t.get(1) else {
                return false;
            };
            if call_t.first().and_then(PyRep::as_str) != Some("OnDamageStateChange") {
                return false;
            }
            let Some(PyRep::Tuple(args_t)) = call_t.get(1) else {
                return false;
            };
            if args_t.first().and_then(PyRep::as_i64) != Some(ship_id) {
                return false;
            }
            let Some(PyRep::Tuple(state_t)) = args_t.get(1) else {
                return false;
            };
            let shield_ratio = match state_t.first() {
                Some(PyRep::Tuple(s_t)) => s_t.first().and_then(|v| match v {
                    PyRep::Real(x) => Some(*x),
                    _ => None,
                }),
                Some(PyRep::Real(x)) => Some(*x),
                _ => None,
            };
            let armor_ratio = match state_t.get(1) {
                Some(PyRep::Real(x)) => Some(*x),
                _ => None,
            };
            let structure_ratio = match state_t.get(2) {
                Some(PyRep::Real(x)) => Some(*x),
                _ => None,
            };
            matches!(
                (shield_ratio, armor_ratio, structure_ratio),
                (Some(s), Some(a), Some(h))
                    if (s - 1.0).abs() < 1e-9
                        && (a - 1.0).abs() < 1e-9
                        && (h - 1.0).abs() < 1e-9
            )
        })
    });
    assert!(
        saw_full_heal_on_wire,
        "expected DoDestinyUpdate OnDamageStateChange(1.0, 1.0, 1.0) on wire after /heal, frames={:?}",
        heal_ex.frames
    );


    // 7. #953: `corpRegistry.GetCorporation` includes `memberLimit` on the returned KeyVal
    let corp_kv = wire_rpc(&ctx, &mut ceo_sess, "corpRegistry", None, "GetCorporation", &[PyRep::Integer(corp_id)], &kw)
        .await
        .expect("corpRegistry.GetCorporation");
    let member_limit = corp_kv
        .dict_get("memberLimit")
        .and_then(|v| v.as_i64())
        .expect("GetCorporation must include integer memberLimit");
    assert!(member_limit >= 1, "memberLimit must be positive, got {member_limit}");

}


#[tokio::test]
async fn cspa_charges_and_character_notes_roundtrip() {
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let victim_id = 90_000_902_i64;
    let ship_id = 88_850_001_i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(mut c) = snap.characters.values().next().cloned() {
            c.character_id = char_id;
            c.corporation_id = 98_000_901;
            c.alliance_id = Some(99_000_901);
            c.solar_system_id = sys_id;
            c.active_ship_id = ship_id;
            c.balance = eve_db::IskCents::from_isk(100_000);
            snap.characters.insert(char_id, c.clone());
            c.character_id = victim_id;
            c.corporation_id = 98_000_902;
            c.alliance_id = None;
            c.balance = eve_db::IskCents::from_isk(100_000);
            snap.characters.insert(victim_id, c);
        }
        snap.character_cspa_charges.insert(victim_id, eve_db::IskCents::from_isk(5_000));
    });
    let kw = HashMap::new();
    let mut sess = make_session(901, char_id, sys_id, ship_id);
    sess.corporation_id = Some(98_000_901);
    sess.alliance_id = Some(99_000_901);
    // 1. fleet_social_chat_auth_ops: CSPAChargedAction + CSPAChargedActionForMany + InsufficientFundsForCSPA + SetNote/GetNote
    assert!(
        wire_rpc(&ctx, &mut sess, "charMgr", None, "CSPAChargedAction", &[PyRep::Integer(victim_id)], &kw)
        .await
        .is_ok()
    );
    assert!(
        wire_rpc(&ctx, &mut sess, "charMgr", None, "CSPAChargedActionForMany", &[PyRep::List(vec![
                PyRep::Integer(victim_id),
                PyRep::Integer(char_id)
            ])], &kw)
        .await
        .is_ok()
    );
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.balance = IskCents::from_isk(10);
        }
    });
    assert_eq!(
        wire_rpc(&ctx, &mut sess, "charMgr", None, "CSPAChargedAction", &[PyRep::Integer(victim_id)], &kw)
        .await
        .unwrap_err()
        .code,
        "InsufficientFundsForCSPA"
    );
    assert!(
        wire_rpc(&ctx, &mut sess, "charMgr", None, "SetNote", &[
                PyRep::Integer(victim_id),
                PyRep::String("hostile pilot".into())
            ], &kw)
        .await
        .is_ok()
    );
    let note = wire_rpc(&ctx, &mut sess, "charMgr", None, "GetNote", &[PyRep::Integer(victim_id)], &kw)
        .await
        .unwrap();
    assert_eq!(note.as_str(), Some("hostile pilot"));


}


#[tokio::test]
async fn downtime_window_disconnects_sessions_and_blocks_non_gm_rpcs_442() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let (player_uid, player_cid) = ctx.db.with_snapshot(|snap| {
        let ch = snap.characters.values().next().expect("seeded player character");
        (ch.user_id, ch.character_id)
    });
    let player_sid: u64 = 91_010;
    let _ = ctx.db.acquire_online_lock(
        player_uid,
        player_sid,
        Some(player_cid),
        false,
        ctx.now_unix(),
    );

    let is_dt_active = |ctx: &ServerContext| -> bool {
        let now = ctx.now_unix();
        ctx.db.with_snapshot(|snap| {
            snap.cluster_and_runtime
                .cluster_downtime_state
                .downtime_until_unix
                .is_some_and(|until| now < until)
        })
    };

    let report = start_daily_downtime_window(&ctx);
    assert!(report["disconnectedSessions"] >= 1);
    assert!(is_dt_active(&ctx));
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.sessions.contains_key(&player_uid));
    });

    // Even if `ctx.cluster_state.shutdown_in_progress` is cleared in memory while DB downtime
    // remains active, non-GM gameplay RPCs are still rejected and session state cleared.
    if let Ok(mut cs) = ctx.cluster_state.write() {
        cs.shutdown_in_progress = false;
    }
    assert!(is_dt_active(&ctx));

    let mut player_sess = SessionState::new(player_sid);
    player_sess.user_id = Some(player_uid);
    player_sess.role = service_roles::ROLE_PLAYER;
    player_sess.character_id = Some(player_cid);
    player_sess.solar_system_id = Some(30_000_142);

    let rpc_err = wire_rpc(&ctx, &mut player_sess, "beyonce", None, "CmdWarpToStuff", &[PyRep::Integer(50_000_001)], &HashMap::new())
        .await
        .unwrap_err();
    assert_eq!(rpc_err.code, "ClusterShuttingDown");
    assert_eq!(player_sess.user_id, None);
    assert_eq!(player_sess.character_id, None);

    // Completing cluster restart / daily downtime job re-enables gameplay.
    let _ = complete_cluster_downtime_restart(&ctx);
    assert!(!is_dt_active(&ctx));
    let mut gm_sess = SessionState::new(player_sid + 1);
    gm_sess.user_id = Some(player_uid);
    gm_sess.character_id = Some(player_cid);
    gm_sess.solar_system_id = Some(30_000_142);
    gm_sess.role = service_roles::ROLE_GM_MASK;
    let full_rep = wire_rpc(&ctx, &mut gm_sess, "slash", None, "SlashCmd", &[PyRep::String("/downtime".into())], &HashMap::new())
        .await
        .expect("/downtime");
    assert!(
        full_rep
            .dict_get("clusterRestartEpoch")
            .and_then(PyRep::as_i64)
            .unwrap_or(0)
            >= 1
    );
    assert!(!is_dt_active(&ctx));
}


#[tokio::test]
async fn auth_cache_login_shutdown_displacement_multilogin_and_slash() {
    let ctx = test_ctx();
    ctx.set_clock(Arc::new(eve_db::VirtualServerClock::with_fixed_base(1_800_000_000)));
    let kw = HashMap::new();
    ctx.db.provision_player_account("pilot1", "secret123");
    ctx.db.provision_player_account("pilot2", "secret123");

    let mut s1 = make_auth_session(101);
    assert!(dispatch_auth_or_social(&ctx, &mut s1, "authentication", "Login", &[PyRep::String("pilot1".into())], &kw).await.is_err());
    assert!(dispatch_auth_or_social(&ctx, &mut s1, "authentication", "Login", &[PyRep::String("pilot1".into()), PyRep::String("wrongpw".into())], &kw).await.is_err());

    // Shutdown blocks non-GM logins but permits ROLE_GMS
    ctx.cluster_state.write().unwrap().shutdown_in_progress = true;
    assert_eq!(
        dispatch_auth_or_social(&ctx, &mut s1, "authentication", "Login", &[PyRep::String("pilot1".into()), PyRep::String("secret123".into())], &kw)
            .await
            .unwrap_err()
            .code,
        "ClusterShuttingDown"
    );
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(acc) = snap.accounts.get_mut("pilot1") {
            acc.role = service_roles::ROLE_GMS;
        }
    });
    assert!(dispatch_auth_or_social(&ctx, &mut s1, "authentication", "Login", &[PyRep::String("pilot1".into()), PyRep::String("secret123".into())], &kw)
        .await
        .is_ok());
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(acc) = snap.accounts.get_mut("pilot1") {
            acc.role = 0;
        }
    });
    ctx.cluster_state.write().unwrap().shutdown_in_progress = false;

    // Banned account check
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(acc) = snap.accounts.get_mut("pilot2") {
            acc.banned_until_unix = Some(1_800_010_000);
            acc.ban_reason = Some("RMT".into());
        }
    });
    assert_eq!(
        dispatch_auth_or_social(&ctx, &mut s1, "authentication", "Login", &[PyRep::String("pilot2".into()), PyRep::String("secret123".into())], &kw)
            .await
            .unwrap_err()
            .code,
        "UserBanned"
    );

    // Valid login + second session displacement + SetLanguageID
    s1.character_id = Some(999);
    let ok1 = dispatch_auth_or_social(&ctx, &mut s1, "authentication", "Login", &[PyRep::String("pilot1".into()), PyRep::String("secret123".into())], &kw).await.unwrap();
    assert!(list_len(&ok1) >= 3 && s1.character_id.is_none() && s1.user_id.is_some());

    let mut s2 = make_auth_session(102);
    assert!(dispatch_auth_or_social(&ctx, &mut s2, "authentication", "Login", &[PyRep::String("pilot1".into()), PyRep::String("secret123".into())], &kw).await.is_ok());
    assert!(dispatch_auth_or_social(&ctx, &mut s2, "authentication", "SetLanguageID", &[PyRep::String("   ".into())], &kw).await.is_err());
    assert_eq!(
        dispatch_auth_or_social(&ctx, &mut s2, "authentication", "SetLanguageID", &[PyRep::String("DE".into())], &kw).await.unwrap(),
        PyRep::None
    );
    assert_eq!(s2.language_id, "DE");

    // MultiLoginBlocker + Alpha computer-hash conflict vs Omega
    assert!(dispatch_auth_or_social(&ctx, &mut s2, "multiLoginBlocker", "Login", &[PyRep::String(" ".into())], &kw).await.is_err());
    assert_eq!(
        dispatch_auth_or_social(&ctx, &mut s2, "multiLoginBlocker", "Login", &[PyRep::Bytes(b"pc-hash-xyz".to_vec())], &kw).await.unwrap(),
        PyRep::Bool(true)
    );
    s2.character_id = Some(90_000_001);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.clone_grade = 1;
        }
    });
    assert_eq!(dispatch_auth_or_social(&ctx, &mut s2, "subscriptionMgr", "GetCloneGrade", &[], &kw).await.unwrap(), PyRep::Integer(0));
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.clone_grade = 2;
        }
    });
    assert_eq!(dispatch_auth_or_social(&ctx, &mut s2, "loginRewardFacilities", "get_my_clone_grade", &[], &kw).await.unwrap(), PyRep::Integer(1));

    // SlashCmd role gate + /tr + /createccpevent ROLE_GMH check
    assert!(dispatch_auth_or_social(&ctx, &mut s2, "slash", "SlashCmd", &[PyRep::String("/heal".into())], &kw).await.is_err());
    s2.role = service_roles::ROLE_GML;
    s2.character_id = Some(90_000_001);
    assert!(dispatch_auth_or_social(&ctx, &mut s2, "slash", "SlashCmd", &[PyRep::String("/tr 30000142".into())], &kw).await.is_ok());
    assert_eq!(s2.solar_system_id, Some(30_000_142));
    assert_eq!(
        dispatch_auth_or_social(&ctx, &mut s2, "slash", "SlashCmd", &[PyRep::String("/createccpevent 1".into())], &kw)
            .await
            .unwrap_err()
            .code,
        "InsufficientRole"
    );
    assert!(dispatch_auth_or_social(&ctx, &mut s2, "slash", "SlashCmd", &[PyRep::String("/heal".into())], &kw).await.is_ok());
}


#[tokio::test]
async fn moveme_with_inflight_ship_and_station_invbroker_allows_get_self_inv_item_within_grace_window_gh1146()
{
    let ctx = test_ctx();
    let user_id = 1_u64;
    let char_id = 90_000_001_i64;
    let other_char = 95_114_602_i64;
    let sys_from = 30_000_144_u32;
    let sys_jita = 30_000_142_u32;
    let station_jita = 60_003_760_i64;
    let prev_ship_id = 1_897_301_923_i64;
    let active_ship_id = 1_897_147_421_i64;
    let other_ship_id = 1_897_999_001_i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_from;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = active_ship_id;
        }
        let mut ch2 = snap.characters[&char_id].clone();
        ch2.character_id = other_char;
        ch2.user_id = other_char as u64;
        ch2.name = "Other Pilot".into();
        ch2.solar_system_id = sys_jita;
        ch2.station_id = None;
        ch2.structure_id = None;
        ch2.active_ship_id = other_ship_id;
        snap.characters.insert(other_char, ch2);

        for (item_id, type_id, owner_id, location_id) in [
            (prev_ship_id, 587_u32, char_id, i64::from(sys_from)),
            (active_ship_id, 606_u32, char_id, i64::from(sys_from)),
            (other_ship_id, 587_u32, other_char, i64::from(sys_jita)),
        ] {
            snap.items.insert(
                item_id,
                InventoryItemRecord {
                    item_id,
                    type_id,
                    owner_id,
                    location_id,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
        }
    });

    ctx.db
        .acquire_online_lock(user_id, 9101, Some(char_id), false, ctx.now_unix())
        .expect("acquire primary online lock");
    let _ = ctx.drain_notifications_for_char(char_id);

    let kw = HashMap::new();
    let mut sess = SessionState::new(9101);
    sess.user_id = Some(user_id);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(1_000_009);
    sess.solar_system_id = Some(sys_from);
    sess.ship_id = Some(active_ship_id);
    sess.role = eve_machonet::service_roles::ROLE_GM_MASK;
    let mut other_sess = SessionState::new(9102);
    other_sess.user_id = Some(other_char as u64);
    other_sess.character_id = Some(other_char);
    other_sess.corporation_id = Some(1_000_009);
    other_sess.solar_system_id = Some(sys_jita);
    other_sess.ship_id = Some(other_ship_id);

    // 1. Bind system invbroker in Perimeter, plus active ship and prior ship (floating in Perimeter).
    let bind_sys_rep = wire_rpc(
        &ctx,
        &mut sess,
        "invbroker",
        None,
        "MachoBindObject",
        &[PyRep::Integer(i64::from(sys_from)), PyRep::None],
        &kw,
    )
    .await
    .expect("bind system invbroker");
    let sys_bid = extract_macho_bound_id(&bind_sys_rep);

    let active_inv_rep = wire_rpc(
        &ctx,
        &mut sess,
        "invbroker",
        Some(sys_bid),
        "GetInventoryFromId",
        &[PyRep::Integer(active_ship_id), PyRep::Integer(1)],
        &kw,
    )
    .await
    .expect("GetInventoryFromId(active_ship_id, 1)");
    let active_bid = extract_macho_bound_id(&active_inv_rep);

    let prev_inv_rep = wire_rpc(
        &ctx,
        &mut sess,
        "invbroker",
        Some(sys_bid),
        "GetInventoryFromId",
        &[PyRep::Integer(prev_ship_id), PyRep::Integer(0)],
        &kw,
    )
    .await
    .expect("GetInventoryFromId(prev_ship_id, 0)");
    let prev_bid = extract_macho_bound_id(&prev_inv_rep);
    let prev_oid = ctx
        .verify_bound_object(&sess, prev_bid)
        .expect("prev_bid valid before /moveme")
        .oid_str;

    // 2. Teleport to Jita (/moveme 30000142) while prev_bid.GetSelfInvItem() is in flight.
    wire_rpc(
        &ctx,
        &mut sess,
        "slash",
        None,
        "SlashCmd",
        &[PyRep::String(format!("/moveme {sys_jita}"))],
        &kw,
    )
    .await
    .expect("/moveme 30000142 succeeds");
    assert_eq!(sess.solar_system_id, Some(sys_jita));

    // Active ship binding remains live, while remote prev_bid was invalidated and disconnected.
    assert!(ctx.verify_bound_object(&sess, active_bid).is_ok());
    assert_eq!(
        ctx.verify_bound_object(&sess, prev_bid).unwrap_err().code,
        "InvalidBoundObject"
    );
    let disconnect_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(disconnect_notifs.iter().any(|n| {
        n.event == "OnMachoObjectDisconnect"
            && n.args.first() == Some(&PyRep::ascii_bytes(prev_oid.clone()))
    }));

    // 3. Already-queued prev_bid.GetSelfInvItem() arrives seconds after /moveme and succeeds.
    ctx.advance_secs(5);
    let prev_self = wire_rpc(
        &ctx,
        &mut sess,
        "machoNet",
        Some(prev_bid),
        "GetSelfInvItem",
        &[],
        &kw,
    )
    .await
    .expect("in-flight prev_bid.GetSelfInvItem() succeeds within grace window (#1146)");
    assert_eq!(prev_self.dbrow_get("itemID"), Some(&PyRep::Integer(prev_ship_id)));

    // Active ship List() continues working as before.
    assert!(
        wire_rpc(&ctx, &mut sess, "machoNet", Some(active_bid), "List", &[], &kw)
            .await
            .is_ok()
    );

    // Negative: remote List() on invalidated prev_bid and foreign character GetSelfInvItem() fail.
    let list_err = wire_rpc(&ctx, &mut sess, "machoNet", Some(prev_bid), "List", &[], &kw)
        .await
        .unwrap_err();
    assert_eq!(list_err.code, "InvalidBoundObject");

    let other_err = wire_rpc(
        &ctx,
        &mut other_sess,
        "machoNet",
        Some(prev_bid),
        "GetSelfInvItem",
        &[],
        &kw,
    )
    .await
    .unwrap_err();
    assert_eq!(other_err.code, "InvalidBoundObject");

    // 4. Dock in Jita 4-4, bind station invbroker, /moveme out into space -> station GetSelfInvItem
    //    succeeds during grace window while station List() fails and explicit release purges it.
    ctx.db.dock_character(char_id, station_jita, false).expect("dock in Jita 4-4");
    sess.station_id = Some(station_jita);
    let bind_sta_rep = wire_rpc(
        &ctx,
        &mut sess,
        "invbroker",
        None,
        "MachoBindObject",
        &[PyRep::Integer(station_jita), PyRep::None],
        &kw,
    )
    .await
    .expect("bind station invbroker");
    let sta_bid = extract_macho_bound_id(&bind_sta_rep);
    let sta_oid = ctx
        .verify_bound_object(&sess, sta_bid)
        .expect("station bound valid while docked")
        .oid_str;

    wire_rpc(
        &ctx,
        &mut sess,
        "slash",
        None,
        "SlashCmd",
        &[PyRep::String(format!("/moveme {sys_from}"))],
        &kw,
    )
    .await
    .expect("/moveme from station into Perimeter space");
    assert_eq!(sess.station_id, None);
    assert_eq!(
        ctx.verify_bound_object(&sess, sta_bid).unwrap_err().code,
        "InvalidBoundObject"
    );

    let sta_self = wire_rpc(
        &ctx,
        &mut sess,
        "machoNet",
        Some(sta_bid),
        "GetSelfInvItem",
        &[],
        &kw,
    )
    .await
    .expect("in-flight station GetSelfInvItem() succeeds within grace window");
    assert_eq!(sta_self.dbrow_get("itemID"), Some(&PyRep::Integer(station_jita)));

    let sta_list_err = wire_rpc(&ctx, &mut sess, "machoNet", Some(sta_bid), "List", &[], &kw)
        .await
        .unwrap_err();
    assert_eq!(sta_list_err.code, "InvalidBoundObject");

    // Client release notification clears station grace immediately; prev_bid expires after 31s.
    wire_rpc(
        &ctx,
        &mut sess,
        "machoNet",
        None,
        "ClientHasReleasedTheseObjects",
        &[PyRep::ascii_bytes(sta_oid)],
        &kw,
    )
    .await
    .expect("ClientHasReleasedTheseObjects");
    assert_eq!(
        wire_rpc(
            &ctx,
            &mut sess,
            "machoNet",
            Some(sta_bid),
            "GetSelfInvItem",
            &[],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "InvalidBoundObject"
    );

    ctx.advance_secs(31);
    assert_eq!(
        wire_rpc(
            &ctx,
            &mut sess,
            "machoNet",
            Some(prev_bid),
            "GetSelfInvItem",
            &[],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "InvalidBoundObject"
    );
}


#[tokio::test]
async fn venture_lock_spawned_veldspar_preserves_progress_emits_single_add_and_mines() {
    let ctx = test_ctx();
    let char_id = 96_311_001i64;
    let sys_id = 30_000_142u32;
    let ship_id = 96_311_100i64;
    let miner_id = 96_311_101i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.accounts.insert(
            "user_96311".into(),
            AccountRecord {
                user_id: 96_311,
                username: "user_96311".into(),
                password_token: String::new(),
                role: eve_machonet::service_roles::ROLE_GMH,
                banned_until_unix: None,
                ban_reason: None,
            },
        );
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = 96_311;
        ch.name = "VentureMinerPilot".into();
        ch.corporation_id = 1_000_009;
        ch.station_id = None;
        ch.solar_system_id = sys_id;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        snap.skills.insert(char_id, HashMap::new());
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 32_880, // Venture (scanResolution = 750)
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            miner_id,
            InventoryItemRecord {
                item_id: miner_id,
                type_id: 483, // Miner I
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });

    let sys = ctx.systems.get_or_spawn(sys_id);
    let _ = sys
        .spawn_ball_with_meta(
            Ball {
                id: ship_id,
                type_id: 32_880,
                position: DVec3::ZERO,
                velocity: DVec3::ZERO,
                max_velocity: 335.0,
                inertia: 1.0,
                mass: 1_200_000.0,
                radius: 41.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState::default(),
            SlimItemMeta {
                owner_id: char_id,
                char_id: Some(char_id),
                ..Default::default()
            },
        )
        .await;

    let mut session = SessionState::new(96_311);
    session.user_id = Some(96_311);
    session.character_id = Some(char_id);
    session.corporation_id = Some(1_000_009);
    session.solar_system_id = Some(sys_id);
    session.ship_id = Some(ship_id);
    session.role = eve_machonet::service_roles::ROLE_GMH;
    let kw = HashMap::new();

    // Spawn Veldspar via `/spawn 1230` at ~2km distance
    let spawn_res = wire_rpc(&ctx, &mut session, "slash", None, "SlashCmd", &[PyRep::String("/spawn 1230".into())], &kw)
        .await
        .expect("/spawn 1230");
    let ast_id = spawn_res
        .dict_get("itemID")
        .and_then(|v| v.as_i64())
        .expect("spawned asteroid itemID");
    let _ = session.drain_notifications();
    let _ = ctx.drain_notifications_for_char(char_id);

    // First AddTarget returns `(1, [])` (`flag = 1`), no `OnTarget` `"locking"`, no `OnMultiEvent` `"add"`
    let r1 = wire_rpc(
        &ctx,
        &mut session,
        "dogmaIM",
        None,
        "AddTarget",
        &[PyRep::Integer(ast_id)],
        &kw,
    )
    .await
    .expect("AddTarget Veldspar");
    assert_eq!(r1, PyRep::Tuple(vec![PyRep::Integer(1), PyRep::List(Vec::new())]));
    let pre_notifs: Vec<_> = session
        .drain_notifications()
        .into_iter()
        .chain(
            ctx.drain_notifications_for_char(char_id)
                .into_iter()
                .map(|n| (n.event, n.args)),
        )
        .collect();
    assert!(
        !pre_notifs
            .iter()
            .any(|(ev, args)| (ev == "OnTarget" && format!("{args:?}").contains("locking"))
                || ev == "OnMultiEvent"),
        "Must not emit locking or OnMultiEvent OnTarget add before lock completes: {pre_notifs:?}"
    );

    let initial_locks = sys.get_target_locks(ship_id).await.unwrap();
    assert_eq!(initial_locks.len(), 1);
    let initial_ms = initial_locks[0].lock_time_ms;
    assert!(
        initial_ms > 500.0 && initial_ms < 3_000.0,
        "Venture (750mm scan res) on Veldspar (200m+ radius) must lock in ~1.5s, got {initial_ms}ms"
    );

    // Step 1.0s (< 1.5s): still locking, ~486ms remaining
    sys.step_manual(1.0).await.expect("tick 1");
    let mid_locks = sys.get_target_locks(ship_id).await.unwrap();
    assert!(!mid_locks[0].locked, "lock should still be pending after 1.0s");
    let mid_remaining = mid_locks[0].remaining_lock_ms;
    assert!(mid_remaining < initial_ms && mid_remaining > 0.0);

    // Re-issuing AddTarget mid-lock must NOT reset remaining_lock_ms back to lock_time_ms
    let r2 = wire_rpc(
        &ctx,
        &mut session,
        "dogmaIM",
        None,
        "AddTarget",
        &[PyRep::Integer(ast_id)],
        &kw,
    )
    .await
    .expect("re-AddTarget mid-lock");
    assert_eq!(r2, PyRep::Tuple(vec![PyRep::Integer(1), PyRep::List(Vec::new())]));
    let after_readd = sys.get_target_locks(ship_id).await.unwrap();
    assert!(
        (after_readd[0].remaining_lock_ms - mid_remaining).abs() < 1e-6,
        "Duplicate AddTarget while locking must preserve remaining_lock_ms ({mid_remaining}), got {}",
        after_readd[0].remaining_lock_ms
    );

    // Step 1.0s more (2.0s total > ~1.5s): lock completes and emits single OnMultiEvent OnTarget add
    sys.step_manual(1.0).await.expect("tick 2");
    let done_locks = sys.get_target_locks(ship_id).await.unwrap();
    assert!(done_locks[0].locked, "Venture must complete Veldspar lock within 2s");
    let done_notifs: Vec<_> = session
        .drain_notifications()
        .into_iter()
        .chain(
            ctx.drain_notifications_for_char(char_id)
                .into_iter()
                .map(|n| (n.event, n.args)),
        )
        .collect();
    assert!(
        done_notifs.iter().any(|(ev, args)| ev == "OnMultiEvent"
            && format!("{args:?}").contains("\"OnTarget\"")
            && format!("{args:?}").contains("\"add\"")),
        "Expected OnMultiEvent OnTarget add after lock completion, got {done_notifs:?}"
    );

    // Miner I (483) Activate against locked asteroid succeeds cleanly
    let act_res = wire_rpc(&ctx, &mut session, "dogmaIM", None, "Activate", &[
                PyRep::Integer(miner_id),
                PyRep::String("miningLaser".into()),
                PyRep::Integer(ast_id),
                PyRep::Integer(0),
            ], &kw)
        .await;
    assert!(act_res.is_ok(), "Miner I activation on locked Veldspar failed: {act_res:?}");
}


#[tokio::test]
async fn gh1545_destroy_fitting_gm_fit_strip_and_saved_apply_sync_capacity() {
    let ctx = test_ctx();
    let char_id = 90_000_946_i64;
    let corp_id = 98_000_002_i64;
    let station_id = 60_003_760_i64;
    let ship_id = 1_000_946_001_i64;
    let exp_id = 1_000_946_002_i64;
    let rig_id = 1_000_946_003_i64;

    stacking_ensure_char(&ctx, char_id, corp_id, Some(station_id), 30_000_142, ship_id);
    stacking_insert_item(&ctx, ship_id, 649, char_id, station_id, InventoryFlag::Hangar, 1, true);
    stacking_insert_item(&ctx, exp_id, 1319, char_id, station_id, InventoryFlag::Hangar, 1, false);
    // Medium Cargohold Optimization I (31119): +15% capacity -> 9125.0 * 1.15 = 10493.75 m3.
    stacking_insert_item(&ctx, rig_id, 31119, char_id, station_id, InventoryFlag::Hangar, 1, false);
    stacking_grant_tayra_cargo_skills(&ctx, char_id);

    let kw = HashMap::new();
    let mut sess = stacking_make_session(char_id, corp_id, Some(station_id), None, Some(ship_id));
    sess.session_id = char_id as u64;
    let ship_bound = stacking_make_bound(ship_id, char_id);
    let _ = ctx.drain_notifications_for_char(char_id);

    // 1. Saved-fit apply (validate_and_apply_fitting) emits CAPACITY 9125.0 -> 11634.375.
    let (fitted_count, missing, _) = eve_server::services::fitting_saved_apply::validate_and_apply_fitting(
        &ctx,
        char_id,
        station_id,
        &[ship_id],
        Some(649),
        &[(1319, InventoryFlag::LoSlot0, 1)],
        true,
    )
    .expect("validate_and_apply_fitting succeeds");
    assert_eq!(fitted_count, 1);
    assert!(missing.is_empty());
    let apply_notifs = ctx.drain_notifications_for_char(char_id);
    stacking_assert_ship_attr_delta(
        &apply_notifs,
        ship_id,
        eve_sde::attr_ids::CAPACITY,
        11_634.375,
        9_125.0,
        "validate_and_apply_fitting Expanded Cargohold II",
    );

    // 2. StripFitting emits CAPACITY 11634.375 -> 9125.0; repeated StripFitting emits nothing.
    wire_rpc(&ctx, &mut sess, "dogmaIM", None, "StripFitting", &[PyRep::Integer(ship_id)], &kw)
    .await
    .expect("StripFitting succeeds");
    let strip_notifs = ctx.drain_notifications_for_char(char_id);
    stacking_assert_ship_attr_delta(
        &strip_notifs,
        ship_id,
        eve_sde::attr_ids::CAPACITY,
        9_125.0,
        11_634.375,
        "StripFitting Expanded Cargohold II",
    );

    wire_rpc(&ctx, &mut sess, "dogmaIM", None, "StripFitting", &[PyRep::Integer(ship_id)], &kw)
    .await
    .expect("empty StripFitting succeeds");
    let empty_strip_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        !empty_strip_notifs.iter().any(|n| n.event == "OnModuleAttributeChanges"),
        "no-op StripFitting must not emit OnModuleAttributeChanges: {empty_strip_notifs:?}"
    );

    // 3. GM `/fit 1319` emits CAPACITY 9125.0 -> 11634.375.
    let orig_role = sess.role;
    sess.role |= eve_machonet::service_roles::ROLE_GMH;
    wire_rpc(&ctx, &mut sess, "slash", None, "SlashCmd", &[PyRep::String("/fit 1319".into())], &kw)
    .await
    .expect("/fit 1319 succeeds");
    sess.role = orig_role;
    let gm_notifs = ctx.drain_notifications_for_char(char_id);
    stacking_assert_ship_attr_delta(
        &gm_notifs,
        ship_id,
        eve_sde::attr_ids::CAPACITY,
        11_634.375,
        9_125.0,
        "GM /fit 1319",
    );

    wire_rpc(&ctx, &mut sess, "dogmaIM", None, "StripFitting", &[PyRep::Integer(ship_id)], &kw)
    .await
    .expect("reset StripFitting");
    let _ = ctx.drain_notifications_for_char(char_id);

    // 4. Fitting Medium Cargohold Optimization I (31119) + DestroyFitting syncs 9125.0 -> 10493.75 -> 9125.0.
    let rig_fit = eve_server::services::inventory_fitting::handle(
        &ctx,
        &mut sess,
        Some(&ship_bound),
        "invbroker",
        "Add",
        &[
            PyRep::Integer(rig_id),
            PyRep::Integer(station_id),
            PyRep::Integer(InventoryFlag::RigSlot0 as i64),
        ],
        &kw,
    )
    .await
    .expect("handled")
    .expect("fit Medium Cargohold Optimization I");
    let fitted_rig_id = rig_fit.dict_get("itemID").and_then(PyRep::as_i64).unwrap();
    let rig_fit_notifs = ctx.drain_notifications_for_char(char_id);
    stacking_assert_ship_attr_delta(
        &rig_fit_notifs,
        ship_id,
        eve_sde::attr_ids::CAPACITY,
        10_493.75,
        9_125.0,
        "fit Medium Cargohold Optimization I",
    );

    wire_rpc(&ctx, &mut sess, "dogmaIM", None, "DestroyFitting", &[PyRep::Integer(fitted_rig_id)], &kw)
    .await
    .expect("DestroyFitting rig");
    let destroy_notifs = ctx.drain_notifications_for_char(char_id);
    stacking_assert_ship_attr_delta(
        &destroy_notifs,
        ship_id,
        eve_sde::attr_ids::CAPACITY,
        9_125.0,
        10_493.75,
        "DestroyFitting Medium Cargohold Optimization I",
    );
}


#[tokio::test]
async fn reprocess_stale_station_or_structure_output_hangar_and_guards_1563() {
    use eve_server::router::{client_wire::ClientWireSession, TestContext};
    use eve_db::{
        CorporationRecord, InventoryFlag, InventoryItemRecord, IskCents, UpwellStructureRecord,
        WorldRepository,
    };
    use eve_proto::PyRep;
    use eve_sde::SdeRegistry;
    use std::collections::HashMap;
    use std::sync::Arc;

    const JITA_STATION_ID: i64 = 60_003_760;
    const PERIMETER_STATION_ID: i64 = 60_002_956;
    const JITA_SYSTEM_ID: u32 = 30_000_142;
    const PERIMETER_SYSTEM_ID: u32 = 30_000_144;
    const THE_FORGE_REGION_ID: u32 = 10_000_002;

    let sde = Arc::new(SdeRegistry::with_canonical_seed());
    let db = Arc::new(WorldRepository::with_demo_seed());
    let ctx = TestContext::from_server(
        TestContext::with_sde_and_repository_rate_budget_disabled(sde, db)
            .into_server()
            .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
            .with_service_layer_bundle(eve_server_social::service_layer_bundle()),
    );

    let uid = ctx.db.provision_player_account("reproc1563", "reproc1563-secret");
    let char_id = 940_001;
    let other_char_id = 940_002;
    let corp_id = 98_940_001;
    let ship_id = 940_500;
    let prev_struct_id = 1_000_000_940_001;
    let cur_struct_id = 1_000_000_940_002;
    let service_mod_id = 940_501;
    let ore_npc_id = 940_101;
    let ore_prev_struct_id = 940_102;
    let ore_cur_struct_id = 940_103;
    let ore_guard_id = 940_104;
    let stale_office_id = 940_801;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().unwrap().clone();
        ch.character_id = char_id;
        ch.user_id = uid;
        ch.name = "Jita Reprocessor".into();
        ch.corporation_id = corp_id;
        ch.station_id = Some(JITA_STATION_ID);
        ch.structure_id = None;
        ch.solar_system_id = JITA_SYSTEM_ID;
        ch.constellation_id = 20_000_020;
        ch.region_id = THE_FORGE_REGION_ID;
        ch.active_ship_id = ship_id;
        ch.balance = IskCents::from_isk(10_000_000);
        snap.characters.insert(char_id, ch);

        let mut corp = CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.name = "Refining Test Corp".into();
        corp.ticker = "RF15".into();
        corp.ceo_id = char_id;
        snap.corporations.insert(corp_id, corp);

        for (sid, sys_id, name) in [
            (prev_struct_id, PERIMETER_SYSTEM_ID, "Prev Stale Raitaru"),
            (cur_struct_id, JITA_SYSTEM_ID, "Current Online Raitaru"),
        ] {
            snap.structures.insert(
                sid,
                UpwellStructureRecord {
                    structure_id: sid,
                    type_id: 35825,
                    owner_corp_id: corp_id,
                    solar_system_id: sys_id,
                    name: name.into(),
                    state: "ShieldVulnerable".into(),
                    fuel_blocks: 500,
                    quantum_core_installed: true,
                    ..Default::default()
                },
            );
        }

        // Real deployed structures can also exist in `snap.items` in space (`solar_system_id`).
        snap.items.insert(
            prev_struct_id,
            InventoryItemRecord {
                item_id: prev_struct_id,
                type_id: 35825,
                owner_id: corp_id,
                location_id: PERIMETER_SYSTEM_ID as i64,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            service_mod_id,
            InventoryItemRecord {
                item_id: service_mod_id,
                type_id: 35899,
                owner_id: corp_id,
                location_id: cur_struct_id,
                flag: InventoryFlag::ServiceSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(service_mod_id, true);

        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: JITA_STATION_ID,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );

        for (oid, loc) in [
            (ore_npc_id, JITA_STATION_ID),
            (ore_prev_struct_id, JITA_STATION_ID),
            (ore_guard_id, JITA_STATION_ID),
            (ore_cur_struct_id, cur_struct_id),
        ] {
            snap.items.insert(
                oid,
                InventoryItemRecord {
                    item_id: oid,
                    type_id: 1230, // Veldspar
                    owner_id: char_id,
                    location_id: loc,
                    flag: InventoryFlag::Hangar,
                    quantity: 200,
                    singleton: false,
                    ..Default::default()
                },
            );
        }

        snap.items.insert(
            stale_office_id,
            InventoryItemRecord {
                item_id: stale_office_id,
                type_id: 27,
                owner_id: corp_id,
                location_id: PERIMETER_STATION_ID,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });

    let kw = HashMap::new();
    let mut client = ClientWireSession::new(&ctx, char_id as u64);
    let login_out = client
        .call_wire(
            "authentication",
            None,
            "Login",
            &[
                PyRep::String("reproc1563".into()),
                PyRep::String("reproc1563-secret".into()),
            ],
            &kw,
        )
        .await;
    assert!(login_out.marshal_errors.is_empty());
    let login_rep = login_out.rpc_result.expect("Login must succeed");
    assert!(!matches!(login_rep, PyRep::None));
    let select_out = client
        .call_wire(
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            &[PyRep::Integer(char_id)],
            &kw,
        )
        .await;
    assert!(select_out.marshal_errors.is_empty());
    let select_rep = select_out.rpc_result.expect("SelectCharacterID must succeed");
    assert!(!matches!(select_rep, PyRep::None));
    assert_eq!(client.session.station_id, Some(JITA_STATION_ID));

    // 1. Exact #1563 V24 call after undocking from Perimeter (60002956) and redocking at Jita IV-4 (60003760).
    let wire_out = client
        .call_wire(
            "reprocessingSvc",
            None,
            "Reprocess",
            &[
                PyRep::List(vec![PyRep::Integer(ore_npc_id)]),
                PyRep::Integer(JITA_STATION_ID),
                PyRep::None,
                PyRep::Integer(PERIMETER_STATION_ID),
                PyRep::Integer(InventoryFlag::Hangar as i64),
            ],
            &kw,
        )
        .await;
    assert!(wire_out.marshal_errors.is_empty());
    let wire_res = wire_out
        .rpc_result
        .expect("stale NPC station Item hangar output location must resolve to current docked station");
    let PyRep::Tuple(ref tuple_parts) = wire_res else {
        panic!("expected 2-tuple MachoNet reply, got {wire_res:?}");
    };
    assert_eq!(tuple_parts.len(), 2);
    assert_eq!(tuple_parts[0], PyRep::List(vec![PyRep::Integer(ore_npc_id)]));
    let PyRep::Dict(ref out_map) = tuple_parts[1] else {
        panic!("expected outputByTypeID dict, got {:?}", tuple_parts[1]);
    };
    let trit_wire_qty = out_map
        .iter()
        .find_map(|(k, v)| match (k, v) {
            (PyRep::Integer(34), PyRep::Integer(q)) => Some(*q),
            _ => None,
        })
        .expect("expected Tritanium (34) output on MachoNet reply");
    assert!(trit_wire_qty > 0);

    // 2. Stale Upwell structure output hangar -> current NPC station Item hangar.
    let prev_struct_out = client
        .call_wire(
            "reprocessingSvc",
            None,
            "Reprocess",
            &[
                PyRep::List(vec![PyRep::Integer(ore_prev_struct_id)]),
                PyRep::Integer(JITA_STATION_ID),
                PyRep::None,
                PyRep::Integer(prev_struct_id),
                PyRep::Integer(InventoryFlag::Hangar as i64),
            ],
            &kw,
        )
        .await;
    assert!(prev_struct_out.marshal_errors.is_empty());
    let prev_struct_rep = prev_struct_out
        .rpc_result
        .expect("stale Upwell structure Item hangar output location must resolve to current station");
    assert!(matches!(prev_struct_rep, PyRep::Tuple(_)));

    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&ore_npc_id));
        assert!(!snap.items.contains_key(&ore_prev_struct_id));
        let trit_total_at_jita: i64 = snap
            .items
            .values()
            .filter(|i| {
                i.type_id == 34
                    && i.owner_id == char_id
                    && i.location_id == JITA_STATION_ID
                    && i.flag == InventoryFlag::Hangar
            })
            .map(|i| i64::from(i.quantity))
            .sum();
        assert_eq!(trit_total_at_jita, trit_wire_qty * 2);
        assert!(
            !snap.items.values().any(|i| i.type_id == 34 && i.location_id == PERIMETER_STATION_ID),
            "reprocessed minerals must never land in the stale station"
        );
        assert!(
            !snap.items.values().any(|i| i.type_id == 34 && i.location_id == prev_struct_id),
            "reprocessed minerals must never land in the stale structure"
        );
    });

    // 3. Stale NPC station output hangar -> current docked online Upwell structure.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = Some(cur_struct_id);
        }
    });
    ctx.sync_session(&mut client.session);
    assert_eq!(client.session.structure_id, Some(cur_struct_id));
    let cur_struct_out = client
        .call_wire(
            "reprocessingSvc",
            None,
            "Reprocess",
            &[
                PyRep::List(vec![PyRep::Integer(ore_cur_struct_id)]),
                PyRep::Integer(cur_struct_id),
                PyRep::None,
                PyRep::Integer(PERIMETER_STATION_ID),
                PyRep::Integer(InventoryFlag::Hangar as i64),
            ],
            &kw,
        )
        .await;
    assert!(cur_struct_out.marshal_errors.is_empty());
    let cur_struct_rep = cur_struct_out
        .rpc_result
        .expect("stale NPC station Item hangar must resolve to current docked structure hangar");
    assert!(matches!(cur_struct_rep, PyRep::Tuple(_)));
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&ore_cur_struct_id));
        assert!(snap.items.values().any(|i| {
            i.type_id == 34
                && i.owner_id == char_id
                && i.location_id == cur_struct_id
                && i.flag == InventoryFlag::Hangar
                && i.quantity > 0
        }));
    });

    // Restore Jita character docking for guard assertions.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(JITA_STATION_ID);
            ch.structure_id = None;
        }
    });
    ctx.sync_session(&mut client.session);
    assert_eq!(client.session.station_id, Some(JITA_STATION_ID));

    // 4. Security guards must still reject non-existent stations, mismatched owners, unrented offices, and non-hangar flags.
    let guard_cases: Vec<(PyRep, i64, InventoryFlag, &str)> = vec![
        (PyRep::None, 60_999_999, InventoryFlag::Hangar, "InvalidOutputLocation"),
        (PyRep::Integer(corp_id), PERIMETER_STATION_ID, InventoryFlag::Hangar, "InvalidOutputLocation"),
        (PyRep::Integer(other_char_id), PERIMETER_STATION_ID, InventoryFlag::Hangar, "OwnershipOrLocationViolation"),
        (PyRep::None, PERIMETER_STATION_ID, InventoryFlag::CorpSAG1, "InvalidOutputLocation"),
        (PyRep::None, PERIMETER_STATION_ID, InventoryFlag::Cargo, "InvalidOutputLocation"),
        (PyRep::None, PERIMETER_STATION_ID, InventoryFlag::HiSlot0, "InvalidOutputLocation"),
        (PyRep::None, stale_office_id, InventoryFlag::CorpSAG1, "InvalidOutputLocation"),
    ];
    for (owner_rep, out_loc, out_flag, expected_code) in guard_cases {
        let err = client
            .call_wire(
                "reprocessingSvc",
                None,
                "Reprocess",
                &[
                    PyRep::List(vec![PyRep::Integer(ore_guard_id)]),
                    PyRep::Integer(JITA_STATION_ID),
                    owner_rep.clone(),
                    PyRep::Integer(out_loc),
                    PyRep::Integer(out_flag as i64),
                ],
                &kw,
            )
            .await
            .rpc_result
            .expect_err("negative security output-location guard must still reject");
        assert_eq!(
            err.code, expected_code,
            "unexpected error for ({owner_rep:?}, {out_loc}, {out_flag:?}): {err:?}"
        );
    }
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items.get(&ore_guard_id).map(|i| i.quantity), Some(200));
    });
}


#[tokio::test]
async fn self_destruct_clears_on_ship_delete_trade_and_char_delete_and_due_scan_destroys_nothing() {
    let ctx = ServerContext::with_repository(Arc::new(eve_db::WorldRepository::with_demo_seed()))
        .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
        .with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let base_now = 1_780_000_000_u64;
    ctx.set_clock(Arc::new(eve_db::VirtualServerClock::with_fixed_base(base_now)));
    let sys_id = 30_000_142_u32;
    let station_id = 60_003_760_i64;
    let char_a = 90_000_001_i64;
    let char_b = 90_000_002_i64;
    let char_del = 90_991_003_i64;

    let ship_deleted = 840_101_i64;
    let ship_traded = 840_102_i64;
    let ship_escrowed = 840_103_i64;
    let ship_char_del = 840_104_i64;

    let km_before = ctx.db.with_mut_snapshot(|snap| {
        let mut tmpl = snap.characters[&char_a].clone();
        tmpl.character_id = char_del;
        tmpl.user_id = 1;
        tmpl.corporation_id = 1_000_009;
        tmpl.solar_system_id = sys_id;
        tmpl.station_id = None;
        tmpl.structure_id = None;
        tmpl.active_ship_id = ship_char_del;
        snap.characters.insert(char_del, tmpl);

        for (iid, owner_id, loc_id, flag) in [
            (ship_deleted, char_a, i64::from(sys_id), InventoryFlag::None),
            (ship_traded, char_a, station_id, InventoryFlag::Hangar),
            (ship_escrowed, char_a, station_id, InventoryFlag::Hangar),
            (ship_char_del, char_del, i64::from(sys_id), InventoryFlag::None),
        ] {
            snap.items.insert(
                iid,
                InventoryItemRecord {
                    item_id: iid,
                    type_id: 587,
                    owner_id,
                    location_id: loc_id,
                    flag,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        if let Some(ca) = snap.characters.get_mut(&char_a) {
            ca.solar_system_id = sys_id;
            ca.station_id = Some(station_id);
            ca.structure_id = None;
        }
        if let Some(cb) = snap.characters.get_mut(&char_b) {
            cb.solar_system_id = sys_id;
            cb.station_id = Some(station_id);
            cb.structure_id = None;
        }
        snap.killmails.len()
    });

    // Seed active self-destruct countdowns for all four ships.
    for (sid, cid) in [
        (ship_deleted, char_a),
        (ship_traded, char_a),
        (ship_escrowed, char_a),
        (ship_char_del, char_del),
    ] {
        eve_server::sp6_lifecycle::register_self_destruct_countdown(
            &ctx,
            sid,
            cid,
            sys_id,
            base_now,
            base_now + 120,
        );
    }
    assert_eq!(
        eve_server::services::npc_runtime_test_helpers::self_destruct_count(&ctx),
        4
    );

    // 1. Ship traded away via direct trade (`trademgr`): countdown row clears immediately.
    let mut sess_a = SessionState::new(501);
    sess_a.user_id = Some(1);
    sess_a.character_id = Some(char_a);
    sess_a.station_id = Some(station_id);
    sess_a.solar_system_id = Some(sys_id);
    let mut sess_b = SessionState::new(502);
    sess_b.user_id = Some(2);
    sess_b.character_id = Some(char_b);
    sess_b.station_id = Some(station_id);
    sess_b.solar_system_id = Some(sys_id);
    ctx.db
        .acquire_online_lock(1, 501, Some(char_a), false, base_now)
        .unwrap();
    ctx.db
        .acquire_online_lock(2, 502, Some(char_b), false, base_now)
        .unwrap();
    let empty_kw = HashMap::new();
    let init = wire_rpc(&ctx, &mut sess_a, "trademgr", None, "InitiateTrade", &[eve_proto::PyRep::Integer(char_b)], &empty_kw)
        .await
        .unwrap();
    let bid = eve_testkit::client_harness::extract_bound_id_from_wire_rep(&init)
        .expect("InitiateTrade bound id");
    let trade_id = wire_rpc(&ctx, &mut sess_a, "trademgr", None, "List", &[eve_proto::PyRep::Integer(bid as i64)], &empty_kw)
        .await
        .unwrap()
        .dict_get("tradeContainerID")
        .unwrap()
        .as_i64()
        .unwrap();
    wire_rpc(&ctx, &mut sess_a, "trademgr", None, "AddItem", &[
            eve_proto::PyRep::Integer(trade_id),
            eve_proto::PyRep::Integer(ship_traded),
            eve_proto::PyRep::Integer(1),
        ], &empty_kw)
    .await
    .unwrap();
    wire_rpc(&ctx, &mut sess_a, "trademgr", None, "MakeOffer", &[eve_proto::PyRep::Integer(trade_id), eve_proto::PyRep::Bool(true)], &empty_kw)
    .await
    .unwrap();
    let trade_res = wire_rpc(&ctx, &mut sess_b, "trademgr", None, "MakeOffer", &[eve_proto::PyRep::Integer(trade_id), eve_proto::PyRep::Bool(true)], &empty_kw)
        .await
        .unwrap();
    assert_eq!(
        trade_res
            .dict_get("completed")
            .and_then(eve_proto::PyRep::as_bool),
        Some(true)
    );
    assert!(
        !eve_server::services::npc_runtime_test_helpers::contains_self_destruct(
            &ctx,
            ship_traded
        )
    );

    // 2. Ship transferred via contract escrow (`settle_contract_escrow_items`): clears immediately.
    ctx.db.with_mut_snapshot(|snap| {
        let transferred = snap.settle_contract_escrow_items(
            990_001,
            &[ship_escrowed],
            char_b,
            station_id,
            Some(InventoryFlag::Hangar),
            false,
        );
        assert_eq!(transferred, vec![ship_escrowed]);
    });
    assert!(
        !eve_server::services::npc_runtime_test_helpers::contains_self_destruct(
            &ctx,
            ship_escrowed
        )
    );

    // 3. Character deleted while countdown runs (`DeleteCharacter`): clears immediately.
    let mut gm_sess = SessionState::new(501);
    gm_sess.user_id = Some(1);
    gm_sess.character_id = Some(char_a);
    gm_sess.role = eve_machonet::service_roles::ROLE_GML;
    let del_res = wire_rpc(&ctx, &mut gm_sess, "charUnboundMgr", None, "DeleteCharacter", &[eve_proto::PyRep::Integer(char_del)], &HashMap::new())
        .await
        .unwrap();
    assert_eq!(
        del_res.dict_get("deleted"),
        Some(&eve_proto::PyRep::Bool(true))
    );
    assert!(
        !eve_server::services::npc_runtime_test_helpers::contains_self_destruct(
            &ctx,
            ship_char_del
        )
    );

    // 4. Ship deleted directly from world items while countdown runs: next due scan prunes row
    //    and destroys nothing across the entire cluster.
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.remove(&ship_deleted);
    });
    ctx.advance_secs(125);
    on_advance_secs(&ctx, ctx.now_unix(), 1);

    assert_eq!(
        eve_server::services::npc_runtime_test_helpers::self_destruct_count(&ctx),
        0
    );
    ctx.db.with_snapshot(|snap| {
        assert!(snap.sp6_lifecycle.self_destructs.is_empty());
        assert_eq!(snap.killmails.len(), km_before);
        assert_eq!(snap.items.get(&ship_traded).map(|i| i.owner_id), Some(char_b));
        assert_eq!(snap.items.get(&ship_escrowed).map(|i| i.owner_id), Some(char_b));
    });
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn xmpp_chat_auth_acl_moderation_and_quasar_social_edges() {
    let ctx = test_ctx();
    let sys_id = 30_000_142u32;
    let con_id = ctx
        .sde
        .solar_systems
        .get(&sys_id)
        .map(|s| s.constellation_id)
        .unwrap_or(20_000_020);
    let reg_id = ctx
        .sde
        .solar_systems
        .get(&sys_id)
        .map(|s| s.region_id)
        .unwrap_or(10_000_002);

    let owner_id = 90_000_101i64;
    let other_id = 90_000_102i64;
    let corp_id = 98_000_101i64;
    let ally_id = 99_000_101i64;
    let fleet_id = 77_000_101i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(mut c) = snap.characters.values().next().cloned() {
            c.character_id = owner_id;
            c.solar_system_id = sys_id;
            c.corporation_id = corp_id;
            c.alliance_id = Some(ally_id);
            c.war_faction_id = Some(500_001);
            snap.characters.insert(owner_id, c.clone());
            c.character_id = other_id;
            c.solar_system_id = 30_002_187;
            c.corporation_id = corp_id + 1;
            c.alliance_id = None;
            c.war_faction_id = None;
            snap.characters.insert(other_id, c);
        }
        snap.fleets.insert(
            fleet_id,
            eve_db::FleetRecord {
                fleet_id,
                boss_id: owner_id,
                members: vec![owner_id],
                ..Default::default()
            },
        );
        snap.sessions.insert(
            1,
            eve_db::OnlineSessionRecord {
                session_id: 1,
                user_id: 101,
                username: "user_101".into(),
                character_id: Some(owner_id),
                connected_at_unix: 100,
                computer_hash: None,
            },
        );
    });

    let mut owner_sess = make_session(101, owner_id, sys_id, 88_300_001);
    owner_sess.corporation_id = Some(corp_id);
    owner_sess.alliance_id = Some(ally_id);
    owner_sess.fleet_id = Some(fleet_id);
    let mut other_sess = make_session(102, other_id, 30_002_187, 88_300_002);
    other_sess.corporation_id = Some(corp_id + 1);
    let kw = HashMap::new();

    // 1. Validate all channel-prefix ACL join checks (`solarsystemid2:`, `resourcewars:`, `constellationid:`, `regionid:`, `corpid:`, `allianceid:`, `fleetid:`, `factionid:`, `private:`)
    let valid_chans = [
        format!("solarsystemid2:{sys_id}"),
        format!("resourcewars:{sys_id}"),
        format!("constellationid:{con_id}"),
        format!("regionid:{reg_id}"),
        format!("corpid:{corp_id}"),
        format!("allianceid:{ally_id}"),
        format!("fleetid:{fleet_id}"),
        "factionid:500001".to_string(),
    ];
    for ch in &valid_chans {
        assert!(
            wire_rpc(&ctx, &mut owner_sess, "XmppChatMgr", None, "AddCharacterToChannel", &[PyRep::String(ch.clone())], &kw)
            .await
            .is_ok(),
            "owner should join {ch}"
        );
        assert!(
            wire_rpc(&ctx, &mut other_sess, "XmppChatMgr", None, "AddCharacterToChannel", &[PyRep::String(ch.clone())], &kw)
            .await
            .is_err(),
            "other should be denied {ch}"
        );
    }
    // Invalid numeric suffix on channel IDs
    for bad in [
        "resourcewars:bad",
        "constellationid:bad",
        "regionid:bad",
        "corpid:bad",
        "allianceid:bad",
        "fleetid:bad",
        "factionid:bad",
    ] {
        assert!(
            wire_rpc(&ctx, &mut owner_sess, "XmppChatMgr", None, "AddCharacterToChannel", &[PyRep::String(bad.into())], &kw)
            .await
            .is_err()
        );
    }

    // 2. Player-owned channel lifecycle: Create, GrantOwnership, SetMotd, GMMute/Unmute, Destroy
    let created = wire_rpc(&ctx, &mut owner_sess, "XmppChatMgr", None, "CreatePlayerOwnedChannel", &[
                PyRep::String("Ops Room".into()),
                PyRep::String("secret1".into()),
                PyRep::String("Welcome".into()),
            ], &kw)
        .await
        .unwrap();
    let chan_id = created
        .as_str()
        .unwrap()
        .to_string();

    // Non-owner cannot SetMotd or GrantChannelOwnership
    assert_eq!(
        wire_rpc(&ctx, &mut other_sess, "XmppChatMgr", None, "SetMotd", &[
                PyRep::String(chan_id.clone()),
                PyRep::String("Hacked".into())
            ], &kw)
        .await
        .unwrap_err()
        .code,
        "NotChannelOperator"
    );
    assert_eq!(
        wire_rpc(&ctx, &mut other_sess, "XmppChatMgr", None, "GrantChannelOwnership", &[PyRep::String(chan_id.clone()), PyRep::Integer(other_id)], &kw)
        .await
        .unwrap_err()
        .code,
        "NotChannelOwner"
    );
    // System channel ownership transfer denied
    assert_eq!(
        wire_rpc(&ctx, &mut owner_sess, "XmppChatMgr", None, "GrantChannelOwnership", &[
                PyRep::String(format!("solarsystemid2:{sys_id}")),
                PyRep::Integer(other_id)
            ], &kw)
        .await
        .unwrap_err()
        .code,
        "NotChannelOwner"
    );
    // Owner sets MOTD & grants ownership & unmutes/mutes
    assert!(
        wire_rpc(&ctx, &mut owner_sess, "XmppChatMgr", None, "SetMotd", &[
                PyRep::String(chan_id.clone()),
                PyRep::String("Fleet Up".into())
            ], &kw)
        .await
        .is_ok()
    );
    assert!(
        wire_rpc(&ctx, &mut owner_sess, "XmppChatMgr", None, "GMMute", &[
                PyRep::Integer(other_id),
                PyRep::String(chan_id.clone()),
                PyRep::Integer(120),
                PyRep::String("Spam".into())
            ], &kw)
        .await
        .is_ok()
    );
    assert!(
        wire_rpc(&ctx, &mut owner_sess, "XmppChatMgr", None, "GMUnmute", &[PyRep::Integer(other_id), PyRep::String(chan_id.clone())], &kw)
        .await
        .is_ok()
    );
    assert!(
        wire_rpc(&ctx, &mut owner_sess, "XmppChatMgr", None, "GrantChannelOwnership", &[PyRep::String(chan_id.clone()), PyRep::Integer(other_id)], &kw)
        .await
        .is_ok()
    );
    assert_eq!(
        wire_rpc(&ctx, &mut other_sess, "XmppChatMgr", None, "GetRookieChannel", &[], &kw)
        .await
        .is_ok(),
        true
    );

    // 3. Quasar social chat (`GetMembershipListRequest`, `BroadcastMessageRequest`, `admin.MuteRequest`)
    let descriptors = Arc::new(QuasarDescriptorRegistry::empty_with_builtins());
    let gw = PublicGatewayRouter::new(descriptors, Arc::clone(&ctx.db), Arc::clone(&ctx.sde));
    quasar_social_chat::register(&gw, Arc::clone(&ctx.db));

    let now = 1_700_200_000u64;
    let anon_sess = SessionState::new(999);
    let mut admin_sess = owner_sess.clone();
    admin_sess.role = service_roles::ROLE_ADMIN | service_roles::ROLE_PLAYER;

    // Missing active character -> 401
    let mem_req = EvePublicRequest {
        correlation_uuid: vec![1, 2, 3, 4],
        payload: Some(GoogleAny {
            type_url: format!(
                "{TYPE_GOOGLEAPIS_PREFIX}eve_public.chat.local.api.GetMembershipListRequest"
            ),
            value: Vec::new(),
        }),
        ..Default::default()
    };
    assert_eq!(
        gw.handle_public_request(&anon_sess, &mem_req, None, false, now)
            .status_code,
        401
    );
    assert_eq!(
        gw.handle_public_request(&owner_sess, &mem_req, None, false, now)
            .status_code,
        STATUS_OK
    );

    // BroadcastMessageRequest with valid text & MuteRequest errors + success
    let bcast_req = EvePublicRequest {
        correlation_uuid: vec![2, 2, 3, 4],
        payload: Some(
            eve_proto::pb::message("eve_public.chat.local.api.BroadcastMessageRequest")
                .set("message", "Fly safe")
                .must_to_any(),
        ),
        ..Default::default()
    };
    assert_eq!(
        gw.handle_public_request(&owner_sess, &bcast_req, None, false, now)
            .status_code,
        STATUS_OK
    );

    // MuteRequest: non-admin denied (403), invalid payload (400), missing char (404), valid mute (200)
    let mute_bad_req = EvePublicRequest {
        correlation_uuid: vec![3, 2, 3, 4],
        payload: Some(
            eve_proto::pb::message("eve_public.chat.local.api.admin.MuteRequest")
                .set("character.sequential", 0u32)
                .must_to_any(),
        ),
        ..Default::default()
    };
    assert_eq!(
        gw.handle_public_request(&owner_sess, &mute_bad_req, None, false, now)
            .status_code,
        STATUS_FORBIDDEN
    );
    assert_eq!(
        gw.handle_public_request(&admin_sess, &mute_bad_req, None, false, now)
            .status_code,
        STATUS_BAD_REQUEST
    );

    let mute_missing_req = EvePublicRequest {
        correlation_uuid: vec![4, 2, 3, 4],
        payload: Some(
            eve_proto::pb::message("eve_public.chat.local.api.admin.MuteRequest")
                .set("character.sequential", 999_999_888u32)
                .set("duration", GoogleDuration { seconds: 60, nanos: 0 })
                .must_to_any(),
        ),
        ..Default::default()
    };
    assert_eq!(
        gw.handle_public_request(&admin_sess, &mute_missing_req, None, false, now)
            .status_code,
        STATUS_NOT_FOUND
    );

    let mute_ok_req = EvePublicRequest {
        correlation_uuid: vec![5, 2, 3, 4],
        payload: Some(
            eve_proto::pb::message("eve_public.chat.local.api.admin.MuteRequest")
                .set("character.sequential", owner_id as u32)
                .set("duration", GoogleDuration { seconds: 120, nanos: 0 })
                .set("reason", "Test mute")
                .must_to_any(),
        ),
        ..Default::default()
    };
    assert_eq!(
        gw.handle_public_request(&admin_sess, &mute_ok_req, None, false, now)
            .status_code,
        STATUS_OK
    );
    // Muted character now fails BroadcastMessageRequest (403)
    assert_eq!(
        gw.handle_public_request(&owner_sess, &bcast_req, None, false, now)
            .status_code,
        STATUS_FORBIDDEN
    );
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn xmpp_chat_acl_invite_cspa_destroy_and_structure_edges() {
    let ctx = test_ctx();
    let sys_id = 30_000_142u32;
    let boss_id = 90_000_901i64;
    let wc_id = 90_000_902i64;
    let outsider_id = 90_000_903i64;
    let corp_id = 98_000_901i64;
    let ally_id = 99_000_901i64;
    let fleet_id = 77_000_901i64;
    let st_id = 1_030_000_901i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(mut c) = snap.characters.values().next().cloned() {
            c.character_id = boss_id;
            c.solar_system_id = sys_id;
            c.corporation_id = corp_id;
            c.alliance_id = Some(ally_id);
            c.fleet_id = Some(fleet_id);
            c.station_id = None;
            c.structure_id = Some(st_id);
            c.balance = IskCents::from_isk(100);
            snap.characters.insert(boss_id, c.clone());
            c.character_id = wc_id;
            c.structure_id = None;
            c.balance = IskCents::from_isk(10_000_000);
            snap.characters.insert(wc_id, c.clone());
            c.character_id = outsider_id;
            c.solar_system_id = 30_002_187;
            c.corporation_id = corp_id + 1;
            c.alliance_id = None;
            c.fleet_id = None;
            snap.characters.insert(outsider_id, c);
        }
        snap.corporations.insert(
            corp_id,
            { let mut __corp = eve_db::CorporationRecord::default(); __corp.corporation_id = corp_id; __corp.name = "Chat Corp".into(); __corp.ticker = "CHTC".into(); __corp.ceo_id = boss_id; __corp.alliance_id = Some(ally_id); __corp.ensure_wallet_divisions(); __corp },
        );
        snap.alliances.insert(
            ally_id,
            eve_db::AllianceRecord {
                alliance_id: ally_id,
                name: "Chat Ally".into(),
                short_name: "CHTA".into(),
                executor_corp_id: corp_id,
                member_corp_ids: [corp_id].into(),
            },
        );
        let mut md = HashMap::new();
        md.insert(
            wc_id,
            eve_db::FleetMemberRecord {
                character_id: wc_id,
                role: eve_db::FleetRole::WingCommander,
                wing_id: None,
                squad_id: None,
                takes_fleet_warp: true,
                accepts_regroup: true,
                accepts_conduit_jumps: true,
                job: 0,
                role_name: "Wing Commander".into(),
                join_time_unix: 1,
            },
        );
        snap.fleets.insert(
            fleet_id,
            eve_db::FleetRecord {
                fleet_id,
                boss_id,
                members: vec![boss_id, wc_id],
                member_details: md,
                ..Default::default()
            },
        );
        snap.character_cspa_charges
            .insert(outsider_id, IskCents::from_isk(50_000));
        snap.structures.insert(
            st_id,
            eve_db::UpwellStructureRecord {
                structure_id: st_id,
                type_id: 35832,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Fuel Struct".into(),
                state: "ShieldVulnerable".into(),
                fuel_blocks: 10,
                quantum_core_installed: true,
                ..Default::default()
            },
        );
        let fuel_item = 88_830_001i64;
        snap.items.insert(
            fuel_item,
            make_item(
                fuel_item,
                4247,
                corp_id,
                st_id,
                InventoryFlag::StructureFuel,
                10,
            ),
        );
    });

    let mut boss_sess = make_session(901, boss_id, sys_id, 88_830_901);
    boss_sess.corporation_id = Some(corp_id);
    boss_sess.alliance_id = Some(ally_id);
    boss_sess.fleet_id = Some(fleet_id);
    boss_sess.structure_id = Some(st_id);
    let mut wc_sess = make_session(902, wc_id, sys_id, 88_830_902);
    wc_sess.corporation_id = Some(corp_id);
    wc_sess.corp_role = corp_roles::ROLE_DIRECTOR;
    wc_sess.alliance_id = Some(ally_id);
    wc_sess.fleet_id = Some(fleet_id);
    let mut out_sess = make_session(903, outsider_id, 30_002_187, 88_830_903);
    out_sess.corporation_id = Some(corp_id + 1);
    let kw = HashMap::new();

    // 1. Invite CSPA insufficient funds -> wc pays CSPA -> blocked check
    assert_eq!(
        wire_rpc(&ctx, &mut boss_sess, "XmppChatMgr", None, "Invite", &[PyRep::Integer(outsider_id)], &kw)
        .await
        .unwrap_err()
        .code,
        "InsufficientFundsForCSPA"
    );
    assert!(
        wire_rpc(&ctx, &mut wc_sess, "XmppChatMgr", None, "Invite", &[PyRep::Integer(outsider_id)], &kw)
        .await
        .is_ok()
    );

    // 2a. Session-only ROLE_DIRECTOR without DB role must fail closed on corpid chat moderation.
    assert!(
        wire_rpc(&ctx, &mut wc_sess, "XmppChatMgr", None, "AddCharacterToChannel", &[PyRep::String(format!("corpid:{corp_id}"))], &kw)
        .await
        .is_ok()
    );
    assert_eq!(
        wire_rpc(&ctx, &mut wc_sess, "XmppChatMgr", None, "SetMotd", &[
                PyRep::String(format!("corpid:{corp_id}")),
                PyRep::String("Stale MOTD".into())
            ], &kw)
        .await
        .unwrap_err()
        .code,
        "NotChannelOperator"
    );
    // Grant DB ROLE_DIRECTOR and clear session.corp_role before org operator checks.
    wc_sess.corp_role = 0;
    ctx.db.with_mut_snapshot(|snap| {
        let corp = snap.corporations.get_mut(&corp_id).unwrap();
        corp.members.insert(wc_id);
        corp.member_roles.insert(wc_id, corp_roles::ROLE_DIRECTOR);
    });

    // 2. Dynamic org operator MOTD/AccessControl (`corpid:`, `allianceid:`, `fleetid:` via WingCommander & CEO) + SendMessage fanout + DestroyChannel guards
    for org_ch in [
        format!("corpid:{corp_id}"),
        format!("allianceid:{ally_id}"),
        format!("fleetid:{fleet_id}"),
    ] {
        assert!(
            wire_rpc(&ctx, &mut wc_sess, "XmppChatMgr", None, "AddCharacterToChannel", &[PyRep::String(org_ch.clone())], &kw)
            .await
            .is_ok()
        );
        assert!(
            wire_rpc(&ctx, &mut wc_sess, "XmppChatMgr", None, "SetMotd", &[
                    PyRep::String(org_ch.clone()),
                    PyRep::String("Fleet MOTD".into())
                ], &kw)
            .await
            .is_ok()
        );
        assert!(
            wire_rpc(&ctx, &mut wc_sess, "XmppChatMgr", None, "SendMessage", &[PyRep::String(org_ch.clone()), PyRep::String("Ping".into())], &kw)
            .await
            .is_ok()
        );
        assert_eq!(
            wire_rpc(&ctx, &mut out_sess, "XmppChatMgr", None, "SendMessage", &[
                    PyRep::String(org_ch.clone()),
                    PyRep::String("Intruder".into())
                ], &kw)
            .await
            .unwrap_err()
            .code,
            "ChannelAccessDenied"
        );
    }

    // ResyncSystemChannelAccess & EnsureResourceWarsChannelExists mismatch
    assert_eq!(
        wire_rpc(&ctx, &mut out_sess, "XmppChatMgr", None, "EnsureResourceWarsChannelExists", &[PyRep::String(format!("resourcewars:{sys_id}"))], &kw)
        .await
        .unwrap_err()
        .code,
        "ChannelAccessDenied"
    );
    assert!(
        wire_rpc(&ctx, &mut wc_sess, "XmppChatMgr", None, "ResyncSystemChannelAccess", &[PyRep::String(format!("solarsystemid2:{sys_id}"))], &kw)
        .await
        .is_ok()
    );

    // Create custom channel & DestroyChannel error + success
    let custom_ch = "channel:edge_test_chan".to_string();
    assert!(
        wire_rpc(&ctx, &mut wc_sess, "XmppChatMgr", None, "AddCharacterToChannel", &[PyRep::String(custom_ch.clone())], &kw)
        .await
        .is_ok()
    );
    assert_eq!(
        wire_rpc(&ctx, &mut out_sess, "XmppChatMgr", None, "GrantChannelOwnership", &[
                PyRep::String(custom_ch.clone()),
                PyRep::Integer(outsider_id)
            ], &kw)
        .await
        .unwrap_err()
        .code,
        "NotChannelOwner"
    );
    assert_eq!(
        wire_rpc(&ctx, &mut wc_sess, "XmppChatMgr", None, "GrantChannelOwnership", &[
                PyRep::String(format!("corpid:{corp_id}")),
                PyRep::Integer(outsider_id)
            ], &kw)
        .await
        .unwrap_err()
        .code,
        "NotChannelOwner"
    );
    assert!(
        wire_rpc(&ctx, &mut wc_sess, "XmppChatMgr", None, "GrantChannelOwnership", &[PyRep::String(custom_ch.clone()), PyRep::Integer(boss_id)], &kw)
        .await
        .is_ok()
    );
    assert!(
        wire_rpc(&ctx, &mut wc_sess, "LSC", None, "LeaveChannel", &[PyRep::String(custom_ch)], &kw)
        .await
        .is_ok()
    );

    // 3. Structure JettisonStructureFuel insufficient fuel + valid full drain
    boss_sess.corp_role = corp_roles::ROLE_DIRECTOR;
    assert_eq!(
        station_structure::handle(
            &ctx,
            &mut boss_sess,
            "structure",
            "JettisonStructureFuel",
            &[PyRep::Integer(4247), PyRep::Integer(50)],
            &kw
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "InsufficientStructureFuel"
    );
    assert!(
        station_structure::handle(
            &ctx,
            &mut boss_sess,
            "structure",
            "JettisonStructureFuel",
            &[PyRep::Integer(4247), PyRep::Integer(10)],
            &kw
        )
        .await
        .unwrap()
        .is_ok()
    );
}

