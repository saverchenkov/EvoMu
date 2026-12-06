//! Unit tests for the native V24.01 `machoNet` / `GPSTransport` TCP listener,
//! 4-step handshake authentication, `PingReq`, `CallReq` (`OID+` binding & error wrapping),
//! `DoDestinyUpdate` ballpark streaming, and concurrent-login session displacement (`macho_listener`).

#![forbid(unsafe_code)]

use super::*;
use eve_db::VirtualServerClock;
use eve_machonet::{
    placebo_crypto_hash, CryptoChallengePacket, CryptoHandshakeAck, CryptoHandshakeResult,
    CryptoRequestPacket, CryptoServerHandshake,
};
use std::io::Cursor;
use tokio::net::TcpListener;

async fn spawn_macho_test_server(ctx: Arc<ServerContext>) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind macho listener");
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let c = Arc::clone(&ctx);
            tokio::spawn(async move {
                let _ = handle_macho_client(stream, c).await;
            });
        }
    });
    addr
}

async fn connect_and_authenticate(
    addr: std::net::SocketAddr,
    username: &str,
    password: &str,
) -> (TcpStream, u64, u64) {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let _hello = read_framed_pyrep(&mut s).await.unwrap().unwrap();
    write_framed_pyrep(&mut s, &VersionExchange::default().to_pyrep())
        .await
        .unwrap();
    write_framed_pyrep(&mut s, &CryptoRequestPacket::placebo().to_pyrep())
        .await
        .unwrap();
    let cc_reply = read_framed_pyrep(&mut s).await.unwrap().unwrap();
    assert_eq!(cc_reply.as_str(), Some("OK CC"));

    let mut live_update_req = CryptoChallengePacket::new_password_login(username, password);
    live_update_req.user_password = None;
    write_framed_pyrep(&mut s, &live_update_req.to_pyrep())
        .await
        .unwrap();
    let _live_update_rsp = read_framed_pyrep(&mut s).await.unwrap().unwrap();

    let challenge_pkt = CryptoChallengePacket::new_password_login(username, password);
    write_framed_pyrep(&mut s, &challenge_pkt.to_pyrep())
        .await
        .unwrap();
    let srv_hs =
        CryptoServerHandshake::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap())
            .expect("decode CryptoServerHandshake");

    write_framed_pyrep(
        &mut s,
        &(CryptoHandshakeResult {
            challenge_response_hash: placebo_crypto_hash(&srv_hs.server_challenge),
            func_output: Vec::new(),
            func_result: PyRep::Integer(0),
        })
        .to_pyrep(),
    )
    .await
    .unwrap();

    let ack = CryptoHandshakeAck::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap())
        .expect("decode CryptoHandshakeAck");
    let init_pkt =
        MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
    assert_eq!(
        init_pkt.packet_type,
        MachoPacketType::SessionInitialStateNotification
    );
    let MachoAddress::Client { client_id, .. } = init_pkt.destination else {
        panic!("expected Client destination on SessionInitialStateNotification");
    };
    let sess_chg =
        MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
    assert_eq!(
        sess_chg.packet_type,
        MachoPacketType::SessionChangeNotification
    );
    (s, client_id, ack.user_id)
}

#[tokio::test]
async fn test_macho_frame_codec_bounds_and_invalid_frames() {
    // Empty EOF returns None
    let mut eof_cur = Cursor::new(Vec::<u8>::new());
    assert_eq!(read_framed_pyrep(&mut eof_cur).await.unwrap(), None);

    // Zero length frame rejected
    let mut zero_cur = Cursor::new(0u32.to_le_bytes().to_vec());
    assert!(read_framed_pyrep(&mut zero_cur).await.is_err());

    // Oversized frame rejected
    let mut over_cur = Cursor::new(((MAX_MACHO_FRAME_LEN + 1) as u32).to_le_bytes().to_vec());
    assert!(read_framed_pyrep(&mut over_cur).await.is_err());

    // Roundtrip write + read
    let mut rw_buf = Vec::new();
    let sample = PyRep::Tuple(vec![PyRep::Integer(42), PyRep::ascii_bytes("macho")]);
    write_framed_pyrep(&mut rw_buf, &sample).await.unwrap();
    let mut r_cur = Cursor::new(rw_buf);
    assert_eq!(read_framed_pyrep(&mut r_cur).await.unwrap(), Some(sample));
}

#[tokio::test]
async fn test_macho_auth_rejections_bans_and_shutdown_gate() {
    let ctx = Arc::new(ServerContext::new());
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let _banned_uid = ctx.db.provision_player_account("banned_user", "secret1");
    let _susp_uid = ctx.db.provision_player_account("susp_user", "secret2");
    let _gm_uid = ctx
        .db
        .provision_gm_account("gm_admin", "gm_secret", 90_000_099, "GM Tester");

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;

    // 1. Corrupt marshal bytes -> HANDSHAKE_INCOMPATIBLEPROTOCOL
    {
        let mut s = TcpStream::connect(addr).await.unwrap();
        let _hello = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        s.write_u32_le(4).await.unwrap();
        s.write_all(&[0xFF, 0xFF, 0xFF, 0xFF]).await.unwrap();
        let closed_rep = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        let closed = GPSTransportClosed::from_pyrep(&closed_rep).unwrap();
        assert_eq!(
            closed.reason_code.as_deref(),
            Some("HANDSHAKE_INCOMPATIBLEPROTOCOL")
        );
    }

    // 2. Wrong password -> LoginAuthFailed
    for (user, pass, expected_code) in [
        ("demo", "wrong-pass", "LoginAuthFailed"),
        ("banned_user", "secret1", "UserBanned"),
        ("susp_user", "secret2", "AccountSuspended"),
    ] {
        if user == "banned_user" {
            let _ = ctx.db.authenticate("banned_user", "secret1").unwrap();
            ctx.db
                .ban_account("banned_user", 1_800_086_400, "RMT")
                .unwrap();
        } else if user == "susp_user" {
            let _ = ctx.db.authenticate("susp_user", "secret2").unwrap();
            ctx.db
                .suspend_account("susp_user", 1_800_007_200, "Cooldown")
                .unwrap();
        }
        let mut s = TcpStream::connect(addr).await.unwrap();
        let _hello = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        write_framed_pyrep(&mut s, &VersionExchange::default().to_pyrep())
            .await
            .unwrap();
        write_framed_pyrep(&mut s, &CryptoRequestPacket::placebo().to_pyrep())
            .await
            .unwrap();
        let _ = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        let mut live_req = CryptoChallengePacket::new_password_login(user, pass);
        live_req.user_password = None;
        write_framed_pyrep(&mut s, &live_req.to_pyrep())
            .await
            .unwrap();
        let _ = read_framed_pyrep(&mut s).await.unwrap().unwrap();

        let chal = CryptoChallengePacket::new_password_login(user, pass);
        write_framed_pyrep(&mut s, &chal.to_pyrep()).await.unwrap();
        let closed_rep = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        let closed = GPSTransportClosed::from_pyrep(&closed_rep).unwrap();
        assert_eq!(closed.reason_code.as_deref(), Some(expected_code));
    }

    // 3. Shutdown rejects non-GM login (`ClusterShuttingDown`) while allowing GM login
    ctx.cluster_state.write().unwrap().shutdown_in_progress = true;
    {
        let mut s = TcpStream::connect(addr).await.unwrap();
        let _hello = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        write_framed_pyrep(&mut s, &VersionExchange::default().to_pyrep())
            .await
            .unwrap();
        write_framed_pyrep(&mut s, &CryptoRequestPacket::placebo().to_pyrep())
            .await
            .unwrap();
        let _ = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        let chal = CryptoChallengePacket::new_password_login("demo", "demo-secret");
        write_framed_pyrep(&mut s, &chal.to_pyrep()).await.unwrap();
        let closed = GPSTransportClosed::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap())
            .unwrap();
        assert_eq!(closed.reason_code.as_deref(), Some("ClusterShuttingDown"));
    }

    let (gm_stream, _gm_cid, _gm_uid) =
        connect_and_authenticate(addr, "gm_admin", "gm_secret").await;
    drop(gm_stream);
}

#[tokio::test]
async fn drain_pending_tick_frames_emits_service_call_for_target_fail_lock_target() {
    use crate::outbound_sequencer::{OutFrame, SessionWireState};
    use crate::router::NotificationTarget;

    let ctx = Arc::new(ServerContext::new());
    let char_id = 90_000_001_i64;
    let target_id = 881_002_i64;
    let client_id = 1_000_000_000_099_u64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = 30_000_142;
            ch.station_id = None;
            ch.structure_id = None;
        }
    });
    let mut session = SessionState::new(99);
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.live_notify_listener = true;
    ctx.db
        .acquire_online_lock(1, session.session_id, Some(char_id), true, ctx.now_unix_secs())
        .expect("acquire_online_lock");
    ctx.sync_session(&mut session);
    let _ = ctx.drain_notifications_for_char(char_id);

    let mut sys_rx = ctx.systems.get_or_spawn(30_000_142).subscribe();
    let mut subscribed_sys_id = Some(30_000_142);
    let mut wire_state = SessionWireState::new(session.session_id, client_id);
    let ep = wire_state.enter_space(Some(30_000_142));
    let _ = wire_state.accept_destiny_batch(crate::outbound_sequencer::DestinyBatch::new(
        ep,
        1,
        true,
        PyRep::Tuple(vec![PyRep::Tuple(vec![
            PyRep::Integer(1),
            PyRep::Tuple(vec![PyRep::String("SetState".into()), PyRep::Tuple(vec![])]),
        ])]),
    ));
    let mut deferred_ship_id = None;
    let mut wire_refs = CallReqWireRefs {
        client_id,
        sys_rx: &mut sys_rx,
        subscribed_sys_id: &mut subscribed_sys_id,
        wire_state: &mut wire_state,
        deferred_ship_id: &mut deferred_ship_id,
    };

    ctx.notify(
        NotificationTarget::Character(char_id),
        "FailLockTarget",
        "service:target",
        vec![PyRep::Integer(target_id)],
    );
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnTarget {
            scene: crate::router::notify_registry::BallparkScene::try_solar_system(30_000_142)
                .expect("non-zero scene"),
            what: "lost".into(),
            tid: target_id,
            reason: None,
        },
    );

    let (out_frames, wire_packets) =
        drain_pending_tick_frames_for_wire_session(&ctx, &mut session, &mut wire_refs);

    assert!(
        out_frames.iter().any(|frame| matches!(
            frame,
            OutFrame::ServiceCall { service, method, args }
                if service == "target"
                    && method == "FailLockTarget"
                    && args == &vec![PyRep::Integer(target_id)]
        )),
        "expected OutFrame::ServiceCall for service:target FailLockTarget, got {out_frames:?}"
    );
    assert!(
        out_frames.iter().any(|frame| matches!(
            frame,
            OutFrame::Notification { event, .. } if event == "OnTarget"
        )),
        "expected OutFrame::Notification for charid OnTarget, got {out_frames:?}"
    );

    let decoded: Vec<MachoPacket> = wire_packets
        .iter()
        .map(|p| MachoPacket::from_pyrep(p).expect("decode wire packet"))
        .collect();
    let expected_payload = PyRep::Tuple(vec![PyRep::Tuple(vec![
        PyRep::Integer(0),
        PyRep::SubStream(Box::new(PyRep::Tuple(vec![
            PyRep::Integer(1),
            PyRep::String("FailLockTarget".into()),
            PyRep::Tuple(vec![PyRep::Integer(target_id)]),
        ]))),
    ])]);
    assert!(
        decoded.iter().any(|pkt| {
            pkt.packet_type == MachoPacketType::Notification
                && matches!(
                    &pkt.destination,
                    MachoAddress::Client {
                        client_id: cid,
                        service: Some(svc),
                        ..
                    } if *cid == client_id && svc == "target"
                )
                && pkt.payload == expected_payload
        }),
        "expected wire Notification targeting client service 'target' with FailLockTarget, got {decoded:?}"
    );
}

#[tokio::test]
async fn test_1140_structure_dock_preserves_ship_id_and_station_machonet_hangar_flush() {
    let ctx = Arc::new(ServerContext::new());
    let client_id = 77_u64;
    let char_id = 90_000_001_i64;
    let ship_id = 200_114_001_i64;
    let sys_id = 30_000_142_u32;
    let station_id = 60_003_760_i64;
    let struct_id = 1_001_896_944_936_i64;

    let mut space_session = SessionState::new(1140);
    space_session.user_id = Some(1);
    space_session.character_id = Some(char_id);
    space_session.ship_id = Some(ship_id);
    space_session.solar_system_id = Some(sys_id);

    // 1. Upwell structure dock (`structure_id` set, `station_id` None) must preserve `shipid`
    //    immediately so `godma.Prime` -> `clientDogmaLocation._MakeShipActive` never sees None.
    let mut struct_docked = space_session.clone();
    struct_docked.structure_id = Some(struct_id);

    let mut deferred = None;
    let (sess_frame, flush_frame) = resolve_deferred_session_change_frame(
        &ctx,
        client_id,
        &space_session,
        &struct_docked,
        &mut deferred,
        false,
    );
    assert!(flush_frame.is_none());
    assert!(
        deferred.is_none(),
        "structure dock must not arm deferred_ship_id timer"
    );
    let wire_rep = sess_frame.expect("structureid session change frame");
    let pkt = MachoPacket::from_pyrep(&wire_rep).expect("decode SessionChange MachoPacket");
    let sc_map: std::collections::HashMap<String, (PyRep, PyRep)> =
        eve_machonet::SessionChange::from_pyrep(&pkt.payload)
            .expect("decode SessionChange payload")
            .changes
            .into_iter()
            .collect();
    assert_eq!(
        sc_map.get("structureid"),
        Some(&(PyRep::None, PyRep::Integer(struct_id)))
    );
    assert!(
        !sc_map.contains_key("shipid"),
        "structure dock SessionChange must preserve shipid without [ship_id, None]: {sc_map:?}"
    );

    // 2. NPC station dock (`station_id` set, `structure_id` None) retains `#1085` deferral, and
    //    live-wire bound `machoNet` calls backed by `invbroker` trigger early hangar flush.
    let mut station_docked = space_session.clone();
    station_docked.station_id = Some(station_id);
    let (st_frame, st_flush) = resolve_deferred_session_change_frame(
        &ctx,
        client_id,
        &space_session,
        &station_docked,
        &mut deferred,
        false,
    );
    assert!(st_flush.is_none());
    assert!(deferred.is_some());
    let st_pkt = MachoPacket::from_pyrep(&st_frame.expect("station session change"))
        .expect("decode station SessionChange MachoPacket");
    let st_map: std::collections::HashMap<String, (PyRep, PyRep)> =
        eve_machonet::SessionChange::from_pyrep(&st_pkt.payload)
            .expect("decode station SessionChange payload")
            .changes
            .into_iter()
            .collect();
    assert_eq!(
        st_map.get("shipid"),
        Some(&(PyRep::Integer(ship_id), PyRep::None))
    );

    let hangar_bid = 55_001_u64;
    let ship_bid = 55_002_u64;
    let dogma_bid = 55_003_u64;
    {
        let mut bounds = ctx.bound_objects.write().unwrap();
        for (bid, svc, obj_id) in [
            (hangar_bid, "invbroker", station_id),
            (ship_bid, "invbroker", ship_id),
            (dogma_bid, "dogmaIM", station_id),
        ] {
            bounds.insert(
                bid,
                crate::router::context::BoundObjectEntry {
                    bound_id: bid,
                    session_id: space_session.session_id,
                    user_id: 1,
                    character_id: char_id,
                    service: svc.into(),
                    object_id: obj_id,
                    oid_str: bid.to_string(),
                    ref_id: 0,
                    is_simulated_stub: false,
                },
            );
        }
    }

    assert!(is_dock_hangar_flush_rpc(
        &ctx,
        "machoNet",
        Some(hangar_bid),
        "List",
        &[],
        deferred
    ));
    assert!(is_dock_hangar_flush_rpc(
        &ctx,
        "machoNet",
        Some(hangar_bid),
        "GetSelfInvItem",
        &[],
        deferred
    ));
    assert!(is_dock_hangar_flush_rpc(
        &ctx,
        "invbroker",
        Some(hangar_bid),
        "ListByFlags",
        &[],
        deferred
    ));
    assert!(!is_dock_hangar_flush_rpc(
        &ctx,
        "machoNet",
        Some(ship_bid),
        "List",
        &[],
        deferred
    ));
    assert!(!is_dock_hangar_flush_rpc(
        &ctx,
        "machoNet",
        Some(dogma_bid),
        "List",
        &[],
        deferred
    ));
    assert!(!is_dock_hangar_flush_rpc(
        &ctx,
        "machoNet",
        Some(hangar_bid),
        "GetInventoryFromId",
        &[],
        deferred
    ));
}

#[tokio::test]
async fn test_1360_safe_logoff_stale_closer_does_not_clobber_active_character() {
    let ctx = ServerContext::new();
    let now_unix = 1_800_000_000_u64;
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(now_unix)));
    let sid = 77_001_u64;
    let active_char_id = 90_000_001_i64;
    let stale_char_id = 90_000_002_i64;
    ctx.db
        .acquire_online_lock(1, sid, Some(active_char_id), true, now_unix)
        .unwrap();

    let mut session = SessionState::new(sid);
    session.user_id = Some(1);
    session.character_id = Some(active_char_id);
    session.solar_system_id = Some(30_000_142);
    session.ship_id = Some(100_000_001);

    let mut sys_rx = Some(ctx.systems.get_or_spawn(30_000_142).subscribe());
    let mut notify_rx = ctx.notify_tx.subscribe();
    let mut subscribed_sys_id = Some(30_000_142);
    let mut wire_state = crate::outbound_sequencer::SessionWireState::new(sid, 1_000_000_000_001);
    let mut deferred_ship_id = None;
    let mut pending_dock = None;
    let mut safe_logoff_teardown = None;
    let (_client_rd, mut server_wr) = tokio::io::duplex(4096);

    // 1. Mismatched character id reason is ignored.
    {
        let mut wire = SafeLogoffWireContext {
            client_id: 1_000_000_000_001,
            sys_rx: &mut sys_rx,
            notify_rx: &mut notify_rx,
            subscribed_sys_id: &mut subscribed_sys_id,
            wire_state: &mut wire_state,
            deferred_ship_id: &mut deferred_ship_id,
            pending_dock: &mut pending_dock,
            safe_logoff_teardown: &mut safe_logoff_teardown,
        };
        handle_safe_logoff_to_charsel(
            &ctx,
            &mut session,
            &mut wire,
            &mut server_wr,
            Some(stale_char_id),
        )
        .await
        .unwrap();
    }
    assert_eq!(session.character_id, Some(active_char_id));
    assert_eq!(subscribed_sys_id, Some(30_000_142));
    assert!(safe_logoff_teardown.is_none());

    // 2. Late SafeLogoff signal after online lock was already re-acquired for active_char_id is ignored.
    {
        let mut wire = SafeLogoffWireContext {
            client_id: 1_000_000_000_001,
            sys_rx: &mut sys_rx,
            notify_rx: &mut notify_rx,
            subscribed_sys_id: &mut subscribed_sys_id,
            wire_state: &mut wire_state,
            deferred_ship_id: &mut deferred_ship_id,
            pending_dock: &mut pending_dock,
            safe_logoff_teardown: &mut safe_logoff_teardown,
        };
        handle_safe_logoff_to_charsel(
            &ctx,
            &mut session,
            &mut wire,
            &mut server_wr,
            Some(active_char_id),
        )
        .await
        .unwrap();
    }
    assert_eq!(session.character_id, Some(active_char_id));
    assert_eq!(subscribed_sys_id, Some(30_000_142));
}

fn test_1386_make_ping(client_id: u64, user_id: u64, call_id: u64) -> MachoPacket {
    MachoPacket {
        packet_type: MachoPacketType::PingReq,
        source: MachoAddress::Client {
            client_id,
            call_id,
            service: None,
        },
        destination: MachoAddress::Node {
            node_id: MACHO_PROXY_NODE_ID,
            service: None,
            call_id: 0,
        },
        user_id: Some(user_id),
        payload: PyRep::Tuple(vec![PyRep::List(Vec::new())]),
        named_payload: HashMap::new(),
    }
}

#[tokio::test]
async fn test_1386_displaced_safe_logoff_charsel_preserves_live_session_notifications() {
    let ctx = ServerContext::new();
    let now_unix = 1_800_000_000_u64;
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(now_unix)));
    let char_id = 90_000_001_i64;
    let user_id = ctx
        .db
        .with_snapshot(|snap| snap.characters.get(&char_id).unwrap().user_id);
    let stale_sid = 77_201_u64;
    let live_sid = 77_202_u64;

    ctx.db
        .acquire_online_lock(user_id, stale_sid, Some(char_id), true, now_unix)
        .unwrap();
    let displaced = ctx
        .db
        .acquire_online_lock(user_id, live_sid, Some(char_id), true, now_unix + 1)
        .unwrap()
        .expect("live_sid must displace stale_sid");
    ctx.disconnect_displaced_session(live_sid, &displaced);

    ctx.emit_typed(
        crate::router::NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnSafeLogoffActivated,
    );
    ctx.notify(
        crate::router::NotificationTarget::Character(char_id),
        "OnAccountChange",
        "charid",
        vec![
            PyRep::ascii_bytes("cash"),
            PyRep::Integer(1000),
            PyRep::Integer(555),
        ],
    );

    let mut stale_session = SessionState::new(stale_sid);
    stale_session.user_id = Some(user_id);
    stale_session.character_id = Some(char_id);
    stale_session.solar_system_id = Some(30_000_142);

    let (_sys_tx, raw_sys_rx) = tokio::sync::broadcast::channel(4);
    let mut sys_rx = Some(raw_sys_rx);
    let mut notify_rx = ctx.notify_tx.subscribe();
    let mut subscribed_sys_id = Some(30_000_142);
    let mut wire_state = crate::outbound_sequencer::SessionWireState::new(stale_sid, 1_000_000_000_001);
    let mut deferred_ship_id = None;
    let mut pending_dock = None;
    let mut safe_logoff_teardown = None;
    let (mut client_rd, mut server_wr) = tokio::io::duplex(4096);

    #[allow(clippy::too_many_arguments)]
    async fn call_charsel(
        ctx: &ServerContext,
        char_id: i64,
        session: &mut SessionState,
        sys_rx: &mut Option<tokio::sync::broadcast::Receiver<crate::system_actor::TickBroadcast>>,
        notify_rx: &mut tokio::sync::broadcast::Receiver<(
            i64,
            crate::router::PendingMachoNotification,
        )>,
        subscribed_sys_id: &mut Option<u32>,
        wire_state: &mut crate::outbound_sequencer::SessionWireState,
        deferred_ship_id: &mut Option<PendingDeferredShipId>,
        pending_dock: &mut Option<PendingDockCall>,
        safe_logoff_teardown: &mut Option<SafeLogoffTeardownGrace>,
        server_wr: &mut tokio::io::DuplexStream,
    ) -> bool {
        let mut wire = SafeLogoffWireContext {
            client_id: 1_000_000_000_001,
            sys_rx,
            notify_rx,
            subscribed_sys_id,
            wire_state,
            deferred_ship_id,
            pending_dock,
            safe_logoff_teardown,
        };
        handle_session_closer_event(
            ctx,
            session,
            &mut wire,
            server_wr,
            crate::router::SessionCloseEvent::SafeLogoffToCharsel {
                target_char_id: Some(char_id),
            },
        )
        .await
        .unwrap()
    }

    // 1. Live session owns online lock with character_id = Some(char_id).
    assert!(
        call_charsel(
            &ctx,
            char_id,
            &mut stale_session,
            &mut sys_rx,
            &mut notify_rx,
            &mut subscribed_sys_id,
            &mut wire_state,
            &mut deferred_ship_id,
            &mut pending_dock,
            &mut safe_logoff_teardown,
            &mut server_wr,
        )
        .await
    );
    // 2. Live session owns online lock at charsel (character_id = None).
    ctx.db
        .acquire_online_lock(user_id, live_sid, None, false, now_unix + 2)
        .unwrap();
    {
        let mut wire = SafeLogoffWireContext {
            client_id: 1_000_000_000_001,
            sys_rx: &mut sys_rx,
            notify_rx: &mut notify_rx,
            subscribed_sys_id: &mut subscribed_sys_id,
            wire_state: &mut wire_state,
            deferred_ship_id: &mut deferred_ship_id,
            pending_dock: &mut pending_dock,
            safe_logoff_teardown: &mut safe_logoff_teardown,
        };
        handle_safe_logoff_to_charsel(
            &ctx,
            &mut stale_session,
            &mut wire,
            &mut server_wr,
            Some(char_id),
        )
        .await
        .unwrap();
    }
    // 3. Even if live_sid releases its lock, revoked stale_sid must still not steal/clear notifs.
    ctx.db.release_online_lock(user_id, live_sid);
    assert!(
        call_charsel(
            &ctx,
            char_id,
            &mut stale_session,
            &mut sys_rx,
            &mut notify_rx,
            &mut subscribed_sys_id,
            &mut wire_state,
            &mut deferred_ship_id,
            &mut pending_dock,
            &mut safe_logoff_teardown,
            &mut server_wr,
        )
        .await
    );

    assert_eq!(stale_session.character_id, Some(char_id));
    assert_eq!(subscribed_sys_id, Some(30_000_142));
    drop(server_wr);
    assert!(
        read_framed_pyrep(&mut client_rd).await.unwrap().is_none(),
        "displaced/stale SafeLogoffCharsel must write zero frames"
    );

    let surviving = ctx.drain_notifications_for_char(char_id);
    assert!(
        surviving.iter().any(|n| n.event == "OnSafeLogoffActivated"),
        "OnSafeLogoffActivated must remain queued for live session: {surviving:?}"
    );
    assert!(
        surviving.iter().any(|n| n.event == "OnAccountChange"),
        "OnAccountChange must remain queued for live session: {surviving:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_bf1344_03_macho_handshake_telemetry_upgrade_and_disconnect_cleanup() {
    use crate::log_ring_buffer::{LogRingBuffer, LogRingLayer};
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    // 1. Direct build extraction across VersionExchange, CryptoChallengePacket, and MachoPacket wrappers.
    let stale_vx = VersionExchange {
        build_version: 3_600_000,
        ..VersionExchange::default()
    };
    assert_eq!(
        extract_handshake_client_build(&stale_vx.to_pyrep()),
        Some(3_600_000)
    );
    let ch = CryptoChallengePacket::new_password_login("demo", "demo-secret");
    assert_eq!(extract_handshake_client_build(&ch.to_pyrep()), Some(ch.boot_build));

    let ring = Arc::new(LogRingBuffer::new(128));
    let dispatch = tracing::Dispatch::new(
        tracing_subscriber::registry().with(LogRingLayer::new(Arc::clone(&ring))),
    );

    let ctx = Arc::new(ServerContext::with_repository(Arc::new(
        eve_db::WorldRepository::with_demo_seed(),
    )));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().unwrap();
    let accept_ctx = Arc::clone(&ctx);
    let accept_dispatch = dispatch.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let c = Arc::clone(&accept_ctx);
            let sub = accept_dispatch.clone();
            tokio::spawn(async move {
                let _ = handle_macho_client(stream, c).with_subscriber(sub).await;
            });
        }
    });

    // 2. Stale client handshake is rejected with Boot Build Mismatch and emits WARN telemetry.
    {
        let mut s = TcpStream::connect(addr).await.unwrap();
        let _hello = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        write_framed_pyrep(&mut s, &stale_vx.to_pyrep())
            .await
            .unwrap();
        let reply = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        let closed = GPSTransportClosed::from_pyrep(&reply).expect("expected GPSTransportClosed");
        assert!(
            closed.reason.contains("Boot Build Mismatch")
                || closed.reason_code.as_deref() == Some("HANDSHAKE_INCOMPATIBLEBUILD"),
            "unexpected closure: {closed:?}"
        );
    }
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let warn_lines = ring.snapshot_recent(50);
    assert!(
        warn_lines.iter().any(|l| {
            l.contains("WARN")
                && l.contains("Rejected MachoNet client handshake: Boot Build Mismatch")
                && l.contains("client_build=3600000")
        }),
        "expected Boot Build Mismatch WARN in {warn_lines:?}"
    );

    // 3. Seed prior mismatch & gateway count on user_id=1, plus pre-auth churn >512 sessions;
    //    then authenticate cleanly and verify reset + non-eviction + disconnect cleanup.
    ctx.flight_recorder.record_handshake_builds(
        80_001,
        Some(1),
        Some(3_600_000),
        eve_machonet::V24_BOOT_BUILD,
        true,
    );
    ctx.flight_recorder.record_gateway_request(Some(80_001), Some(1));

    let (sock, _client_id, uid) = connect_and_authenticate(addr, "demo", "demo-secret").await;
    assert_eq!(uid, 1);
    let active_sid = ctx
        .db
        .get_online_session(uid)
        .expect("online session active")
        .session_id;

    // Simulate >512 pre-auth rejections AFTER active_sid authenticated; must NOT evict active_sid.
    for junk_sid in 900_000..900_600 {
        ctx.flight_recorder.record_handshake_builds(
            junk_sid,
            None,
            Some(3_500_000),
            eve_machonet::V24_BOOT_BUILD,
            true,
        );
    }

    let live_tele = ctx.flight_recorder.get_session_telemetry(active_sid, Some(uid));
    assert_eq!(live_tele.gateway_request_count, 0);
    let live_hs = live_tele.handshake.expect("active session handshake preserved");
    assert_eq!(live_hs.client_boot_build, Some(eve_machonet::V24_BOOT_BUILD));
    assert_eq!(live_hs.build_mismatch, Some(false));

    // User-keyed lookup (session_id=0) also reflects clean reset after upgrade.
    let user_tele = ctx.flight_recorder.get_session_telemetry(0, Some(uid));
    assert_eq!(user_tele.gateway_request_count, 0);
    assert_eq!(
        user_tele.handshake.as_ref().and_then(|h| h.build_mismatch),
        Some(false)
    );

    // Drop client socket -> disconnect cleanup clears per-session telemetry maps.
    drop(sock);
    let mut cleaned = false;
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        let post = ctx.flight_recorder.get_session_telemetry(active_sid, None);
        if post.handshake.is_none()
            && post.server_request_count == 0
            && post.gateway_request_count == 0
        {
            cleaned = true;
            break;
        }
    }
    assert!(cleaned, "disconnect did not clear session telemetry for {active_sid}");
}

#[tokio::test]
async fn test_1386_safe_logoff_teardown_grace_expires_and_clears_temp_bindings() {
    let ctx = ServerContext::new();
    let now_unix = 1_800_000_000_u64;
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(now_unix)));
    let user_id = 1_u64;
    let sid = 88_138_699_u64;
    let char_id = 90_000_001_i64;
    ctx.db
        .acquire_online_lock(user_id, sid, None, true, now_unix)
        .unwrap();

    let mut session = SessionState::new(sid);
    session.user_id = Some(user_id);
    session.character_id = None;

    let skill_bid = 555_001_u64;
    let other_bid = 555_002_u64;
    {
        let mut bound = ctx.bound_objects.write().unwrap();
        bound.insert(
            skill_bid,
            crate::router::BoundObjectEntry {
                bound_id: skill_bid,
                session_id: sid,
                user_id,
                character_id: char_id,
                service: "skillMgr2".into(),
                object_id: char_id,
                oid_str: "555001".into(),
                ref_id: 0,
                is_simulated_stub: false,
            },
        );
        bound.insert(
            other_bid,
            crate::router::BoundObjectEntry {
                bound_id: other_bid,
                session_id: sid,
                user_id,
                character_id: 0,
                service: "publicGatewaySvc".into(),
                object_id: 0,
                oid_str: "555002".into(),
                ref_id: 0,
                is_simulated_stub: false,
            },
        );
    }

    // 1. Expired grace clears itself, rejects read-only RPC, purges temp skillMgr2 binding,
    //    and preserves unrelated charsel bindings.
    let mut expired = Some(SafeLogoffTeardownGrace {
        char_id,
        deadline: tokio::time::Instant::now(),
        temp_bindings_created: true,
    });
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    assert!(resolve_safe_logoff_teardown_grace(
        &ctx,
        &session,
        &mut expired,
        "account",
        None,
        "GetCashBalance",
        &[PyRep::Integer(0)],
        &HashMap::new(),
    )
    .is_none());
    assert!(expired.is_none());
    assert!(!ctx.bound_objects.read().unwrap().contains_key(&skill_bid));
    assert!(ctx.bound_objects.read().unwrap().contains_key(&other_bid));

    // 2. Active grace fails closed if another session displaces the account's online lock.
    ctx.db
        .acquire_online_lock(user_id, sid + 1, Some(char_id), true, now_unix + 1)
        .unwrap();
    let mut displaced = Some(SafeLogoffTeardownGrace {
        char_id,
        deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(10),
        temp_bindings_created: false,
    });
    assert!(resolve_safe_logoff_teardown_grace(
        &ctx,
        &session,
        &mut displaced,
        "accessGroupBookmarkMgr",
        None,
        "GetMyActiveBookmarks",
        &[],
        &HashMap::new(),
    )
    .is_none());
    assert!(displaced.is_none());
}

async fn test_1237_ping_sync(s: &mut TcpStream, client_id: u64, user_id: u64, call_id: u64) -> Vec<MachoPacket> {
    write_framed_pyrep(s, &test_1386_make_ping(client_id, user_id, call_id).to_pyrep())
        .await
        .unwrap();
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let rep = tokio::time::timeout(remaining, read_framed_pyrep(s))
            .await
            .expect("timed out waiting for PingRsp")
            .expect("read error waiting for PingRsp")
            .expect("socket closed before PingRsp");
        let pkt = MachoPacket::from_pyrep(&rep).expect("decode packet during Ping sync");
        if pkt.packet_type == MachoPacketType::PingRsp {
            return seen;
        }
        seen.push(pkt);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1237_preauth_and_charsel_connections_do_not_load_or_subscribe_jita() {
    let ctx = Arc::new(ServerContext::new());
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    ctx.db.provision_player_account("preauth_u1", "pw1");
    ctx.db.provision_player_account("preauth_u2", "pw2");
    let jita_id = 30_000_142_u32;

    assert!(
        !ctx.systems.is_system_loaded(jita_id),
        "fresh ServerContext must not pre-load Jita"
    );

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;

    // 1. Pre-auth TCP connection advancing into the main select! loop must NOT load Jita.
    let mut preauth_s = TcpStream::connect(addr).await.unwrap();
    let _hello = read_framed_pyrep(&mut preauth_s).await.unwrap().unwrap();
    write_framed_pyrep(&mut preauth_s, &VersionExchange::default().to_pyrep())
        .await
        .unwrap();
    write_framed_pyrep(&mut preauth_s, &CryptoRequestPacket::placebo().to_pyrep())
        .await
        .unwrap();
    let cc = read_framed_pyrep(&mut preauth_s).await.unwrap().unwrap();
    assert_eq!(cc.as_str(), Some("OK CC"));
    assert!(
        !ctx.systems.is_system_loaded(jita_id),
        "HP-10: pre-auth Macho TCP connection must NOT spawn or subscribe to Jita"
    );

    // 2. Authenticated connection at character selection must NOT load Jita.
    let (mut charsel_s, client_id, user_id) =
        connect_and_authenticate(addr, "preauth_u1", "pw1").await;
    let _ = test_1237_ping_sync(&mut charsel_s, client_id, user_id, 1).await;
    assert!(
        !ctx.systems.is_system_loaded(jita_id),
        "HP-10: authenticated charsel connection must NOT spawn or subscribe to Jita"
    );

    // 3. Once Jita IS loaded and hibernated, new pre-auth & charsel connections keep
    //    receiver_count() == 0 and do not wake Jita from LOD-0 hibernation.
    let jita = ctx.systems.get_or_spawn(jita_id);
    let _ = jita.step_manual(1.0).await.unwrap();
    assert_eq!(jita.event_tx.receiver_count(), 0);
    assert!(
        jita.is_hibernated(),
        "empty Jita with zero subscribers must hibernate after step"
    );

    let mut preauth_s2 = TcpStream::connect(addr).await.unwrap();
    let _hello2 = read_framed_pyrep(&mut preauth_s2).await.unwrap().unwrap();
    write_framed_pyrep(&mut preauth_s2, &VersionExchange::default().to_pyrep())
        .await
        .unwrap();
    write_framed_pyrep(&mut preauth_s2, &CryptoRequestPacket::placebo().to_pyrep())
        .await
        .unwrap();
    let cc2 = read_framed_pyrep(&mut preauth_s2).await.unwrap().unwrap();
    assert_eq!(cc2.as_str(), Some("OK CC"));
    assert_eq!(
        jita.event_tx.receiver_count(),
        0,
        "HP-10: pre-auth socket must not increment Jita tick receiver_count"
    );
    assert!(
        jita.is_hibernated(),
        "HP-10: pre-auth socket must not wake hibernated Jita"
    );

    let (mut charsel_s2, client_id2, user_id2) =
        connect_and_authenticate(addr, "preauth_u2", "pw2").await;
    let _ = test_1237_ping_sync(&mut charsel_s2, client_id2, user_id2, 1).await;
    assert_eq!(
        jita.event_tx.receiver_count(),
        0,
        "HP-10: charsel connection must not increment Jita tick receiver_count"
    );
    assert!(
        jita.is_hibernated(),
        "HP-10: charsel connection must not wake hibernated Jita"
    );
}

fn setup_upwell_docked_pilot(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: u32,
    struct_id: i64,
    nearby_ball_id: i64,
) -> (i64, crate::system_actor::SystemHandle) {
    let struct_pos = eve_destiny::DVec3::new(250_000.0, 0.0, 0.0);
    let mut ship_id = 0_i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(acc) = snap.accounts.get_mut("demo") {
            acc.role |= eve_machonet::service_roles::ROLE_GMS;
        }
        let ch = snap.characters.get_mut(&char_id).expect("pilot char");
        let corp_id = ch.corporation_id;
        ship_id = ch.active_ship_id;
        ch.solar_system_id = sys_id;
        ch.station_id = None;
        ch.structure_id = Some(struct_id);
        if let Some(ship_item) = snap.items.get_mut(&ship_id) {
            ship_item.location_id = struct_id;
            ship_item.flag = eve_db::InventoryFlag::Hangar;
        }
        snap.structures.insert(
            struct_id,
            eve_db::UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35832, // Astrahus
                solar_system_id: sys_id,
                owner_corp_id: corp_id,
                name: "GH1448 Test Astrahus".into(),
                position: struct_pos.to_array(),
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 500,
                shield_hp: 2_500_000.0,
                armor_hp: 2_500_000.0,
                hull_hp: 2_500_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
    });
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    // Keep nearby ball in space so SetState payloads include surrounding exterior objects.
    let _ = nearby_ball_id;
    (ship_id, sys_handle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1461_resync_structure_set_state_same_tick_watermark_seq_prevents_replay_and_loss() {
    let ctx = Arc::new(ServerContext::new());
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_144_u32;
    let struct_id = 1_040_001_461_404_i64;
    let char_id = 90_000_001_i64;
    let nearby_ball_id = 900_000_021_404_i64;
    let (_ship_id, sys_handle) =
        setup_upwell_docked_pilot(&ctx, char_id, sys_id, struct_id, nearby_ball_id);
    sys_handle
        .spawn_ball(eve_destiny::Ball {
            id: nearby_ball_id,
            type_id: 1230,
            position: eve_destiny::DVec3::new(254_000.0, 0.0, 0.0),
            velocity: eve_destiny::DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1.0e6,
            radius: 120.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await
        .unwrap();

    let mut sys_rx = sys_handle.subscribe();
    let mut wire_state = crate::outbound_sequencer::SessionWireState::new(1, 1);

    // Advance one full tick (`tick = 1`) and emit a second same-tick broadcast via
    // `flush_peer_observer_updates` so `broadcast_seq` advances while `tick` stays unchanged.
    let step1 = sys_handle.step_manual(1.0).await.unwrap();
    assert!(
        sys_handle
            .emit_observer_destiny_event(
                struct_id,
                eve_destiny::DestinyEvent::OnSlimItemChange {
                    ball_id: nearby_ball_id,
                },
            )
            .await
    );
    let flushed_pre = sys_handle.flush_peer_observer_updates(None).await.unwrap();
    assert!(flushed_pre >= 1);

    // 1. Pre-snapshot same-tick broadcast buffered in `sys_rx` (`<= watermark_seq`) must be
    //    discarded by `resync_structure_set_state_with_sys_rx` (zero duplicate replay).
    let resynced = resync_structure_set_state_with_sys_rx(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        sys_id,
        struct_id,
        &[struct_id],
        &mut wire_state,
    )
    .await
    .expect("structure SetState resync must succeed");
    assert_eq!(resynced.tick, step1.tick);
    assert!(
        resynced.post_batches.is_empty(),
        "same-tick pre-snapshot broadcast must not replay in post_batches"
    );

    // 2. When `broadcast_seq` advances on the SAME tick *after* `get_set_state_with_seq`,
    //    `WatermarkSeq` retains the post-snapshot same-tick broadcast while still discarding any
    //    `<= watermark_seq` broadcast at the same tick.
    let (snap_tick, _kv, _updates, watermark_seq) =
        sys_handle.get_set_state_with_seq(struct_id).await.unwrap();
    assert_eq!(snap_tick, step1.tick);
    assert!(
        sys_handle
            .emit_observer_destiny_event(
                struct_id,
                eve_destiny::DestinyEvent::OnSlimItemChange {
                    ball_id: nearby_ball_id,
                },
            )
            .await
    );
    let flushed_post = sys_handle.flush_peer_observer_updates(None).await.unwrap();
    assert!(flushed_post >= 1);

    let mut post_batches = Vec::new();
    let post_loss = drain_sys_rx_discarding_up_to_seq(
        &ctx,
        &mut sys_rx,
        sys_id,
        &[struct_id],
        wire_state.current_epoch(),
        watermark_seq,
        &mut post_batches,
    );
    assert!(!post_loss);
    assert_eq!(
        post_batches.len(),
        1,
        "post-snapshot same-tick broadcast (> watermark_seq) must not be dropped"
    );
    assert_eq!(post_batches[0].stamp, snap_tick as u32);

    // 3. Pre-watermark lag across >256 same-tick broadcasts must also resolve without stalling or
    //    replaying pre-snapshot events.
    for _ in 0..270 {
        assert!(
            sys_handle
                .emit_observer_destiny_event(
                    struct_id,
                    eve_destiny::DestinyEvent::OnSlimItemChange {
                        ball_id: nearby_ball_id,
                    },
                )
                .await
        );
        let _ = sys_handle.flush_peer_observer_updates(None).await.unwrap();
    }
    let lagged_resync = resync_structure_set_state_with_sys_rx(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        sys_id,
        struct_id,
        &[struct_id],
        &mut wire_state,
    )
    .await
    .expect("structure SetState resync must recover from pre-watermark same-tick lag");
    assert_eq!(lagged_resync.tick, snap_tick);
    assert!(
        lagged_resync.post_batches.is_empty(),
        "lagged pre-watermark same-tick broadcasts must not replay"
    );
}

#[tokio::test]
async fn test_1542_moon_extraction_decay_in_cold_system_performs_zero_cold_wakes() {
    use eve_db::{
        AsteroidRecord, InventoryFlag, InventoryItemRecord, MoonExtractionRecord,
        PersistedSpaceObjectMeta,
    };

    let ctx = Arc::new(ServerContext::new());
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let cold_sys_id = 30_000_144_u32;
    let char_id = 90_000_001_i64;
    let ast_id = 940_154_201_i64;
    let struct_id = 940_154_202_i64;
    let jetcan_id = 940_154_203_i64;
    let now = ctx.now_unix_secs();

    assert!(ctx.systems.get_handle(cold_sys_id).is_none());
    assert_eq!(
        ctx.systems.system_lifecycle_state(cold_sys_id),
        crate::system_actor::SystemLifecycleState::Cold
    );

    let moon_id = ctx
        .sde
        .celestials_in_system(cold_sys_id)
        .iter()
        .find(|c| c.group_id == 8)
        .map(|c| c.celestial_id as i64)
        .unwrap_or(40_009_049);

    ctx.db.with_mut_snapshot(|snap| {
        snap.asteroids.insert(
            ast_id,
            AsteroidRecord {
                asteroid_id: ast_id,
                solar_system_id: cold_sys_id,
                belt_id: moon_id,
                type_id: 45_490,
                quantity: 5_000,
                initial_quantity: 5_000,
                position: (1_000.0, 0.0, 0.0),
                radius: 500.0,
            },
        );
        snap.moon_extractions.insert(
            struct_id,
            MoonExtractionRecord {
                structure_id: struct_id,
                moon_id,
                extraction_start_unix: now.saturating_sub(10_000),
                chunk_arrival_unix: now.saturating_sub(5_000),
                natural_decay_unix: now + 3_600,
                status: "Fractured".to_string(),
                auto_fracture: false,
                event_id: 1,
                moon_ores: vec![(45_490, 1.0)],
                spawned_asteroid_ids: vec![ast_id],
            },
        );
        snap.items.insert(
            jetcan_id,
            InventoryItemRecord {
                item_id: jetcan_id,
                type_id: 23,
                owner_id: char_id,
                location_id: i64::from(cold_sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                dynamic_attributes: HashMap::new(),
                source_mutaplasmid_id: None,
                insured_payout_isk: 0.0,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
            },
        );
        snap.sp6_lifecycle.space_object_meta.insert(
            jetcan_id,
            PersistedSpaceObjectMeta {
                created_unix: Some(now),
                ..PersistedSpaceObjectMeta::default()
            },
        );
    });

    ctx.advance_secs(3_600);

    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.moon_extractions[&struct_id].status, "Decayed");
        assert!(snap.moon_extractions[&struct_id].spawned_asteroid_ids.is_empty());
        assert!(!snap.asteroids.contains_key(&ast_id));
        assert!(!snap.items.contains_key(&jetcan_id));
        assert!(!snap.sp6_lifecycle.space_object_meta.contains_key(&jetcan_id));
    });
    assert!(
        ctx.systems.get_handle(cold_sys_id).is_none(),
        "decayed moon extraction and jetcan in Cold system must not wake SystemActor"
    );
    assert_eq!(
        ctx.systems.system_lifecycle_state(cold_sys_id),
        crate::system_actor::SystemLifecycleState::Cold
    );
    assert!(
        ctx.systems
            .recent_lifecycle_transitions()
            .iter()
            .all(|tr| tr.solar_system_id != cold_sys_id),
        "cold system must record zero lifecycle transitions during moon extraction decay"
    );
}

#[tokio::test]
async fn test_1542_docked_wire_drain_and_post_rpc_never_wake_cold_system() {
    use crate::outbound_sequencer::{DestinyStream, SessionWireState};
    use crate::system_actor::SystemLifecycleState;

    let ctx = Arc::new(ServerContext::new());
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let cold_sys_id = 30_000_142_u32;
    let station_id = 60_003_760_i64;
    let struct_id = 1_040_001_542_001_i64;
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    let session_id = 154_201_u64;
    let client_id = 1_000_000_000_000_u64 + session_id;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = cold_sys_id;
            ch.station_id = Some(station_id);
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
        }
    });
    ctx.db
        .acquire_online_lock(1, session_id, Some(char_id), true, ctx.now_unix_secs())
        .expect("acquire_online_lock");

    assert!(ctx.systems.get_handle(cold_sys_id).is_none());
    assert_eq!(
        ctx.systems.system_lifecycle_state(cold_sys_id),
        SystemLifecycleState::Cold
    );

    // 1) `drain_pending_tick_frames_for_wire_session` on a stale in-space wire session whose DB
    //    character is docked (`was_in_space && !is_in_space`) must detach cleanly with 0 cold wakes.
    let mut session = SessionState::new(session_id);
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.solar_system_id = Some(cold_sys_id);
    session.station_id = None;
    session.structure_id = None;
    session.ship_id = Some(ship_id);
    session.live_notify_listener = true;

    let (_closed_tx, mut sys_rx) = tokio::sync::broadcast::channel(1);
    let mut subscribed_sys_id = Some(cold_sys_id);
    let mut wire_state = SessionWireState::new(session_id, client_id);
    let _ep = wire_state.enter_space(Some(cold_sys_id));
    let mut deferred_ship_id = None;
    {
        let mut wire_refs = CallReqWireRefs {
            client_id,
            sys_rx: &mut sys_rx,
            subscribed_sys_id: &mut subscribed_sys_id,
            wire_state: &mut wire_state,
            deferred_ship_id: &mut deferred_ship_id,
        };
        let _ = drain_pending_tick_frames_for_wire_session(&ctx, &mut session, &mut wire_refs);
    }
    assert_eq!(session.station_id, Some(station_id));
    assert!(subscribed_sys_id.is_none());
    assert!(matches!(wire_state.destiny, DestinyStream::Detached));
    assert!(ctx.systems.get_handle(cold_sys_id).is_none());
    assert_eq!(
        ctx.systems.system_lifecycle_state(cold_sys_id),
        SystemLifecycleState::Cold
    );

    // 2) Repeat `drain_pending_tick_frames_for_wire_session` while already docked (`!is_in_space`).
    {
        let mut wire_refs = CallReqWireRefs {
            client_id,
            sys_rx: &mut sys_rx,
            subscribed_sys_id: &mut subscribed_sys_id,
            wire_state: &mut wire_state,
            deferred_ship_id: &mut deferred_ship_id,
        };
        let _ = drain_pending_tick_frames_for_wire_session(&ctx, &mut session, &mut wire_refs);
    }
    assert!(ctx.systems.get_handle(cold_sys_id).is_none());

    let req_source = MachoAddress::Client {
        client_id,
        call_id: 1,
        service: None,
    };
    let account_dest = MachoAddress::Node {
        node_id: MACHO_PROXY_NODE_ID,
        service: Some("account".into()),
        call_id: 0,
    };
    let kw = HashMap::new();

    // 4) Structure-docked without View Outside (`was_in_space && !is_in_space` when View Outside
    //    was already unbootstrapped) also detaches cleanly on both drain and post-RPC paths.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = Some(struct_id);
        }
    });
    session.station_id = None;
    session.structure_id = Some(struct_id);
    let _ep3 = wire_state.enter_space(Some(cold_sys_id));
    subscribed_sys_id = Some(cold_sys_id);
    {
        let mut wire_refs = CallReqWireRefs {
            client_id,
            sys_rx: &mut sys_rx,
            subscribed_sys_id: &mut subscribed_sys_id,
            wire_state: &mut wire_state,
            deferred_ship_id: &mut deferred_ship_id,
        };
        let _ = drain_pending_tick_frames_for_wire_session(&ctx, &mut session, &mut wire_refs);
    }
    assert!(subscribed_sys_id.is_none());
    assert!(matches!(wire_state.destiny, DestinyStream::Detached));
    assert!(ctx.systems.get_handle(cold_sys_id).is_none());

    let struct_cash_out = {
        let mut wire_refs = CallReqWireRefs {
            client_id,
            sys_rx: &mut sys_rx,
            subscribed_sys_id: &mut subscribed_sys_id,
            wire_state: &mut wire_state,
            deferred_ship_id: &mut deferred_ship_id,
        };
        execute_call_req_wire(
            &ctx,
            &mut session,
            &mut wire_refs,
            &req_source,
            &account_dest,
            "account",
            None,
            "GetCashBalance",
            &[PyRep::Integer(0)],
            &kw,
        )
        .await
    };
    assert!(
        struct_cash_out.rpc_result.is_ok(),
        "structure-docked GetCashBalance must succeed: {:?}",
        struct_cash_out.rpc_result
    );
    assert!(
        ctx.systems.get_handle(cold_sys_id).is_none(),
        "docked RPCs and wire drain must never wake Cold solar system"
    );
    assert_eq!(
        ctx.systems.system_lifecycle_state(cold_sys_id),
        SystemLifecycleState::Cold
    );
    assert!(
        ctx.systems
            .recent_lifecycle_transitions()
            .iter()
            .all(|tr| tr.solar_system_id != cold_sys_id),
        "cold system must record zero lifecycle transitions for docked wire session"
    );
}

#[tokio::test]
async fn arch_933_t7kd_on_session_changed_wakeup_never_emits_standalone_notification() {
    use crate::outbound_sequencer::{OutFrame, SessionWireState};

    let ctx = Arc::new(ServerContext::new());
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_142_u32;
    let station_id = 60_003_760_i64;
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    let session_id = 933_704_u64;
    let client_id = 1_000_000_000_000_u64 + session_id;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
            ch.station_id = Some(station_id);
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
        }
    });
    ctx.db
        .acquire_online_lock(1, session_id, Some(char_id), true, ctx.now_unix_secs())
        .expect("acquire_online_lock");

    let mut session = SessionState::new(session_id);
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.solar_system_id = Some(sys_id);
    session.station_id = Some(station_id);
    session.ship_id = Some(ship_id);
    session.live_notify_listener = true;
    ctx.sync_session(&mut session);

    let (_closed_tx, mut sys_rx) = tokio::sync::broadcast::channel(1);
    let mut subscribed_sys_id = None;
    let mut wire_state = SessionWireState::new(session_id, client_id);
    let mut deferred_ship_id = None;

    // 1. Tick drain with OnSessionChanged queued when session matches DB: no standalone Notification
    //    and no empty SessionChangeNotification, while regular notifications pass through.
    ctx.notify(
        crate::router::NotificationTarget::Character(char_id),
        "OnSessionChanged",
        "charid",
        vec![],
    );
    ctx.notify(
        crate::router::NotificationTarget::Character(char_id),
        "OnSkillQueueChanged",
        "charid",
        vec![],
    );
    session
        .notifications
        .push(("OnSessionChanged".to_string(), vec![PyRep::None]));
    let (frames_noop, pkts_noop) = {
        let mut wire_refs = CallReqWireRefs {
            client_id,
            sys_rx: &mut sys_rx,
            subscribed_sys_id: &mut subscribed_sys_id,
            wire_state: &mut wire_state,
            deferred_ship_id: &mut deferred_ship_id,
        };
        drain_pending_tick_frames_for_wire_session(&ctx, &mut session, &mut wire_refs)
    };
    assert!(
        !frames_noop
            .iter()
            .any(|f| matches!(f, OutFrame::Notification { event, .. } if event == "OnSessionChanged")),
        "tick drain must never emit standalone OnSessionChanged notification: {frames_noop:?}"
    );
    assert!(
        !frames_noop
            .iter()
            .any(|f| matches!(f, OutFrame::SessionChange { .. })),
        "unchanged session must not emit empty SessionChangeNotification: {frames_noop:?}"
    );
    assert!(
        frames_noop
            .iter()
            .any(|f| matches!(f, OutFrame::Notification { event, .. } if event == "OnSkillQueueChanged")),
        "non-session notifications must pass through alongside intercepted OnSessionChanged: {frames_noop:?}"
    );
    assert!(
        pkts_noop.iter().all(|raw| {
            MachoPacket::from_pyrep(raw)
                .is_some_and(|p| p.packet_type != MachoPacketType::SessionChangeNotification)
        }),
        "no SessionChangeNotification packet expected when session did not change"
    );

    // 2. Tick drain when DB changed + OnSessionChanged wakeup: emits SessionChangeNotification, never Notification.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = 1_000_035;
        }
    });
    ctx.notify(
        crate::router::NotificationTarget::Character(char_id),
        "OnSessionChanged",
        "charid",
        vec![],
    );
    let (frames_chg, pkts_chg) = {
        let mut wire_refs = CallReqWireRefs {
            client_id,
            sys_rx: &mut sys_rx,
            subscribed_sys_id: &mut subscribed_sys_id,
            wire_state: &mut wire_state,
            deferred_ship_id: &mut deferred_ship_id,
        };
        drain_pending_tick_frames_for_wire_session(&ctx, &mut session, &mut wire_refs)
    };
    assert!(
        frames_chg
            .iter()
            .any(|f| matches!(f, OutFrame::SessionChange { .. })),
        "session change wakeup with DB diff must emit OutFrame::SessionChange: {frames_chg:?}"
    );
    assert!(
        !frames_chg
            .iter()
            .any(|f| matches!(f, OutFrame::Notification { event, .. } if event == "OnSessionChanged")),
        "tick drain must never emit standalone Notification(\"OnSessionChanged\"): {frames_chg:?}"
    );
    assert!(
        pkts_chg.iter().any(|raw| {
            MachoPacket::from_pyrep(raw)
                .is_some_and(|p| p.packet_type == MachoPacketType::SessionChangeNotification)
        }),
        "expected wire SessionChangeNotification packet"
    );

    // 3. Post-RPC drain with OnSessionChanged queued in both char queue and session.notifications.
    ctx.notify(
        crate::router::NotificationTarget::Character(char_id),
        "OnSessionChanged",
        "charid",
        vec![],
    );
    session
        .notifications
        .push(("OnSessionChanged".to_string(), vec![PyRep::None]));
    let req_source = MachoAddress::Client {
        client_id,
        call_id: 99,
        service: None,
    };
    let account_dest = MachoAddress::Node {
        node_id: MACHO_PROXY_NODE_ID,
        service: Some("account".into()),
        call_id: 0,
    };
    let kw = HashMap::new();
    let rpc_out = {
        let mut wire_refs = CallReqWireRefs {
            client_id,
            sys_rx: &mut sys_rx,
            subscribed_sys_id: &mut subscribed_sys_id,
            wire_state: &mut wire_state,
            deferred_ship_id: &mut deferred_ship_id,
        };
        execute_call_req_wire(
            &ctx,
            &mut session,
            &mut wire_refs,
            &req_source,
            &account_dest,
            "account",
            None,
            "GetCashBalance",
            &[PyRep::Integer(0)],
            &kw,
        )
        .await
    };
    assert!(rpc_out.rpc_result.is_ok());
    assert!(
        rpc_out.notifications.iter().all(|(ev, _)| ev != "OnSessionChanged"),
        "post-RPC drain must never emit standalone OnSessionChanged notification: {:?}",
        rpc_out.notifications
    );
    assert!(
        !rpc_out
            .out_frames
            .iter()
            .any(|f| matches!(f, OutFrame::Notification { event, .. } if event == "OnSessionChanged")),
        "post-RPC out_frames must never contain standalone Notification(\"OnSessionChanged\")"
    );
}

#[tokio::test]
async fn shutdown_gm_predicate_session_clear_preauth_no_system_spawn_and_typed_close_helpers() {
    use eve_machonet::service_roles;

    let ctx = Arc::new(ServerContext::new());

    // 1. Pre-auth TCP connection must NOT spawn any solar-system actor (no hardcoded Jita 30000142).
    assert!(ctx.systems.active_system_handles().is_empty());
    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    {
        let mut raw_stream = TcpStream::connect(addr).await.expect("connect pre-auth");
        let _server_hello = read_framed_pyrep(&mut raw_stream).await;
        assert!(
            ctx.systems.active_system_handles().is_empty(),
            "accepting a pre-auth TCP connection must not spawn any system actor"
        );
    }

    // 2. Unified GM shutdown predicate (`service_roles::has_gm_role`): GMH, GML, GMS, ADMIN,
    //    WORLDMOD accounts can all authenticate during shutdown while standard players are rejected.
    ctx.cluster_state.write().unwrap().shutdown_in_progress = true;
    let empty_kw = HashMap::new();
    for (uname, role_bit) in [
        ("shutdown_gmh", service_roles::ROLE_GMH),
        ("shutdown_gml", service_roles::ROLE_GML),
        ("shutdown_gms", service_roles::ROLE_GMS),
        ("shutdown_admin", service_roles::ROLE_ADMIN),
        ("shutdown_worldmod", service_roles::ROLE_WORLDMOD),
    ] {
        let uid = ctx.db.provision_player_account(uname, "pw-gm");
        ctx.db
            .set_account_role(uname, service_roles::ROLE_PLAYER_DEFAULT | role_bit)
            .expect("set role");

        // MachoNet TCP handshake accepts every canonical GM role bit during shutdown.
        let (sock, _cid, authed_uid) = connect_and_authenticate(addr, uname, "pw-gm").await;
        assert_eq!(authed_uid, uid);
        drop(sock);

        // `authentication.Login` RPC uses the exact same predicate.
        let mut rpc_sess = SessionState::new(93_100 + uid);
        let login_res = ctx
            .dispatch_rpc(
                &mut rpc_sess,
                "authentication",
                None,
                "Login",
                &[PyRep::String(uname.into()), PyRep::String("pw-gm".into())],
                &empty_kw,
                None,
            )
            .await;
        assert!(
            login_res.is_ok(),
            "authentication.Login must permit {uname} during shutdown: {login_res:?}"
        );
        ctx.db.release_online_lock(uid, rpc_sess.session_id);
    }

    // Standard player without any GM role bit is rejected during shutdown.
    let _player_uid = ctx.db.provision_player_account("shutdown_player", "pw-player");
    let mut player_sess = SessionState::new(93_299);
    let player_err = ctx
        .dispatch_rpc(
            &mut player_sess,
            "authentication",
            None,
            "Login",
            &[
                PyRep::String("shutdown_player".into()),
                PyRep::String("pw-player".into()),
            ],
            &empty_kw,
            None,
        )
        .await
        .expect_err("non-GM player login must fail during shutdown");
    assert_eq!(player_err.code, "ClusterShuttingDown");
    ctx.cluster_state.write().unwrap().shutdown_in_progress = false;

    // 3. `SessionState::clear_character()` clears every character-scoped field consistently
    //    while preserving account-level attributes.
    let mut full_sess = SessionState::new(93_300);
    full_sess.user_id = Some(42);
    full_sess.role = service_roles::ROLE_PLAYER_DEFAULT;
    full_sess.language_id = "DE".to_string();
    full_sess.address = "127.0.0.1:45000".to_string();
    full_sess.character_id = Some(90_000_001);
    full_sess.corporation_id = Some(98_000_001);
    full_sess.alliance_id = Some(99_000_001);
    full_sess.station_id = Some(60_003_760);
    full_sess.structure_id = Some(1_000_000_001_001);
    full_sess.solar_system_id = Some(30_000_142);
    full_sess.constellation_id = Some(20_000_020);
    full_sess.region_id = Some(10_000_002);
    full_sess.ship_id = Some(100_000_001);
    full_sess.race_id = Some(1);
    full_sess.bloodline_id = Some(1);
    full_sess.gender_id = Some(1);
    full_sess.corp_role = 1;
    full_sess.corp_account_key = 1003;
    full_sess.fleet_id = Some(777);
    full_sess.war_faction_id = Some(500_001);

    full_sess.clear_character();
    assert_eq!(full_sess.user_id, Some(42));
    assert_eq!(full_sess.role, service_roles::ROLE_PLAYER_DEFAULT);
    assert_eq!(full_sess.language_id, "DE");
    assert_eq!(full_sess.address, "127.0.0.1:45000");
    assert_eq!(full_sess.character_id, None);
    assert_eq!(full_sess.corporation_id, None);
    assert_eq!(full_sess.alliance_id, None);
    assert_eq!(full_sess.station_id, None);
    assert_eq!(full_sess.structure_id, None);
    assert_eq!(full_sess.solar_system_id, None);
    assert_eq!(full_sess.constellation_id, None);
    assert_eq!(full_sess.region_id, None);
    assert_eq!(full_sess.ship_id, None);
    assert_eq!(full_sess.race_id, None);
    assert_eq!(full_sess.bloodline_id, None);
    assert_eq!(full_sess.gender_id, None);
    assert_eq!(full_sess.corp_role, 0);
    assert_eq!(full_sess.corp_account_key, 1000);
    assert_eq!(full_sess.fleet_id, None);
    assert_eq!(full_sess.war_faction_id, None);

    // 4. Typed `SessionCloseEvent` decoding & `GPSTransportClosed::is_build_mismatch` (no string-substring checks).
    assert_eq!(
        crate::router::SessionCloseEvent::from_wire_signal(
            "SafeLogoffCharsel".into(),
            "90000001".into()
        ),
        crate::router::SessionCloseEvent::SafeLogoffToCharsel {
            target_char_id: Some(90_000_001)
        }
    );
    assert_eq!(
        crate::router::SessionCloseEvent::from_wire_signal(
            "SafeLogoffCharsel".into(),
            "not-an-int".into()
        ),
        crate::router::SessionCloseEvent::SafeLogoffToCharsel {
            target_char_id: None
        }
    );
    assert_eq!(
        crate::router::SessionCloseEvent::from_wire_signal("SafeLogoff".into(), "done".into()),
        crate::router::SessionCloseEvent::SafeLogoffDisconnect {
            reason: "done".into()
        }
    );
    assert_eq!(
        crate::router::SessionCloseEvent::from_wire_signal("ACL_DISPLACED".into(), "dup".into()),
        crate::router::SessionCloseEvent::Displaced {
            reason: "dup".into()
        }
    );
    assert!(GPSTransportClosed::new("old build", GPSTransportClosed::CODE_HANDSHAKE_INCOMPATIBLE_BUILD).is_build_mismatch());
    assert!(
        !GPSTransportClosed::new("Boot Build Mismatch text with unrelated code", "LoginAuthFailed")
            .is_build_mismatch(),
        "is_build_mismatch must inspect typed reason_code rather than matching reason substring"
    );

    // 5. Shared `extract_rpc_call_id` helper prefers non-zero destination call_id and falls back to source.
    let dest_nz = MachoAddress::Node {
        node_id: 1,
        service: Some("beyonce".into()),
        call_id: 55,
    };
    let dest_zero = MachoAddress::Node {
        node_id: 1,
        service: Some("beyonce".into()),
        call_id: 0,
    };
    let src_nz = MachoAddress::Client {
        client_id: 99,
        call_id: 77,
        service: None,
    };
    let bcast = MachoAddress::Broadcast {
        broadcast_id: "DoDestinyUpdate".into(),
        narrowcast: Vec::new(),
        id_type: "solarsystemid2".into(),
    };
    assert_eq!(extract_rpc_call_id(&dest_nz, &src_nz), 55);
    assert_eq!(extract_rpc_call_id(&dest_zero, &src_nz), 77);
    assert_eq!(extract_rpc_call_id(&bcast, &bcast), 0);
}
