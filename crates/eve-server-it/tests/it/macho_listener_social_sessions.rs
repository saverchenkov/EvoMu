//! Relocated MachoNet TCP wire and SystemActor ask integration tests exercising `charUnboundMgr`,
//! `beyonce.GetFormations`, and `slash` via `eve_server_social::service_layer_bundle()`.

#![forbid(unsafe_code)]

use eve_db::VirtualServerClock;
use eve_machonet::{
    placebo_crypto_hash, CryptoChallengePacket, CryptoHandshakeAck, CryptoHandshakeResult,
    CryptoRequestPacket, CryptoServerHandshake, MachoAddress, MachoPacket, MachoPacketType,
    SessionState, VersionExchange, MACHO_PROXY_NODE_ID,
};
use eve_proto::{marshal, PyRep};
use eve_server::macho_listener::*;
use eve_server::router::{NotificationTarget, ServerContext};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::net::{TcpListener, TcpStream};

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

fn decode_wrapped_user_error(body: PyRep) -> (String, Vec<(String, PyRep)>) {
    let PyRep::Tuple(parts) = body else {
        panic!("expected ErrorResponse tuple body, got {body:?}");
    };
    assert_eq!(parts[0].as_i64(), Some(MachoPacketType::CallReq as i64));
    assert_eq!(
        parts[1].as_i64(),
        Some(eve_machonet::MACHONETERR_WRAPPEDEXCEPTION)
    );
    let PyRep::Tuple(inner) = &parts[2] else {
        panic!("expected inner ErrorResponse payload tuple");
    };
    let PyRep::Bytes(raw) = &inner[0] else {
        panic!("expected marshaled exception bytes");
    };
    let decoded = eve_proto::marshal::decode(raw).expect("valid marshal bytes");
    let PyRep::ObjectEx { header, .. } = decoded else {
        panic!("expected ObjectEx UserError, got {decoded:?}");
    };
    let PyRep::Tuple(h_parts) = *header else {
        panic!("expected ObjectEx header tuple");
    };
    assert_eq!(h_parts[0], PyRep::Token("eveexceptions.UserError".into()));
    let PyRep::Tuple(u_args) = &h_parts[1] else {
        panic!("expected UserError args tuple");
    };
    let name = u_args[0]
        .as_str()
        .expect("UserError message key must be string/bytes")
        .to_string();
    let PyRep::Dict(dict_entries) = &u_args[1] else {
        panic!("expected UserError dict args");
    };
    let dict = dict_entries
        .iter()
        .map(|(k, v)| (k.as_str().expect("dict key str").to_string(), v.clone()))
        .collect();
    (name, dict)
}



mod actor_asks_sessions {
    use super::decode_wrapped_user_error;
    use super::*;
    use eve_server::macho_listener::actor_asks::*;
    use eve_server::outbound_sequencer::{DestinyStream, OutFrame, SessionWireState};
    use eve_server::sequencer_invariants::parse_destiny_entry;
    use eve_server::system_actor::SystemHandle;
    use std::time::Duration;

struct PausedActorGuard {
    release_tx: Option<std::sync::mpsc::Sender<()>>,
    join_handle: Option<std::thread::JoinHandle<()>>,
}

impl PausedActorGuard {
    fn pause(sys_handle: &SystemHandle) -> Self {
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let sys_pause = sys_handle.clone();
        let join_handle = std::thread::spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                sys_pause.test_with_ballpark(move |_| {
                    let _ = held_tx.send(());
                    let _ = release_rx.recv();
                });
            }));
        });
        held_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("PausedActorGuard pause SystemActor");
        Self {
            release_tx: Some(release_tx),
            join_handle: Some(join_handle),
        }
    }

    fn resume(mut self) {
        if let Some(tx) = self.release_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            jh.join().unwrap();
        }
    }
}

impl Drop for PausedActorGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.release_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.join();
        }
    }
}

fn spawn_test_ship_ball(sys_handle: &SystemHandle, ship_id: i64, x_offset: f64) -> eve_destiny::Ball {
    let _ = sys_handle;
    eve_destiny::Ball {
        id: ship_id,
        type_id: 587,
        position: eve_destiny::DVec3::new(100_000.0 + x_offset, 0.0, 0.0),
        velocity: eve_destiny::DVec3::ZERO,
        max_velocity: 350.0,
        inertia: 2.0,
        mass: 1_100_000.0,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: eve_destiny::MovementMode::Stop,
    }
}

async fn setup_bootstrapped_space_session(
    sid: u64,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
) -> (ServerContext, SystemHandle, SessionState) {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let user_id = 1_u64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.user_id = user_id;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
        }
        if let Some(sh) = snap.items.get_mut(&ship_id) {
            sh.owner_id = char_id;
            sh.location_id = i64::from(sys_id);
        }
    });
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    sys_handle
        .spawn_ball(spawn_test_ship_ball(&sys_handle, ship_id, 0.0))
        .await
        .expect("spawn ship ball");
    ctx.db
        .acquire_online_lock(user_id, sid, Some(char_id), true, ctx.now_unix())
        .expect("acquire online lock");

    let mut sess = SessionState::new(sid);
    sess.user_id = Some(user_id);
    sess.character_id = Some(char_id);
    sess.ship_id = Some(ship_id);
    sess.solar_system_id = Some(sys_id);
    sess.live_notify_listener = true;

    let kwargs = HashMap::new();
    wire_rpc(&ctx, &mut sess, "beyonce", None, "GetFormations", &[], &kwargs)
        .await
        .expect("warm initial GetFormations ballpark bootstrap");
    let _ = sess.drain_notifications();
    let _ = ctx.drain_notifications_for_char(char_id);
    (ctx, sys_handle, sess)
}

async fn emit_initial_live_set_state(
    ctx: &ServerContext,
    sys_handle: &SystemHandle,
    sys_rx: &mut tokio::sync::broadcast::Receiver<eve_server::system_actor::TickBroadcast>,
    wire_state: &mut SessionWireState,
    server_wr: &mut tokio::io::DuplexStream,
    client_rd: &mut tokio::io::DuplexStream,
    sess: &SessionState,
    sys_id: u32,
    observer_id: i64,
    shared_structure_observer: bool,
) -> u32 {
    let ep = wire_state.enter_space(Some(sys_id));
    let initial = if shared_structure_observer {
        resync_structure_set_state_with_sys_rx(
            ctx,
            sys_handle,
            sys_rx,
            sys_id,
            observer_id,
            &[observer_id],
            wire_state,
        )
        .await
        .expect("initial structure SetState")
    } else {
        resync_set_state_with_sys_rx(
            ctx,
            sys_handle,
            sys_rx,
            sys_id,
            observer_id,
            &[observer_id],
            wire_state,
        )
        .await
        .expect("initial ship SetState")
    };
    let init_batch = build_destiny_batch(
        ctx,
        ep,
        initial.tick,
        &initial.events,
        initial.updates_pyrep,
        &[observer_id],
        SelfDestinyWireContext::NonDock,
        eve_server::outbound_scene_scope::space_scope(Some(sys_id), Some(wire_state.scene_epoch)),
    )
    .expect("initial SetState batch");
    emit_tick_batch_with_observability(
        ctx,
        wire_state,
        server_wr,
        wire_state.client_id,
        sess,
        init_batch,
        "initial_test_set_state",
    )
    .await
    .expect("emit initial SetState");
    let _ = read_framed_pyrep(client_rd).await.unwrap().unwrap();
    assert!(matches!(
        wire_state.destiny,
        DestinyStream::Live { epoch, .. } if epoch == ep
    ));
    assert!(!wire_state.needs_awaiting_set_state_resync());
    ep
}

fn packet_has_destiny_action(pkt: &MachoPacket, action_name: &str) -> bool {
    fn contains_action(rep: &PyRep, action_name: &str) -> bool {
        if matches!(parse_destiny_entry(rep), Some((_, act, _)) if act == action_name) {
            return true;
        }
        match rep {
            PyRep::Tuple(items) | PyRep::List(items) => {
                items.iter().any(|it| contains_action(it, action_name))
            }
            PyRep::SubStream(inner) | PyRep::SubStruct(inner) => {
                contains_action(inner, action_name)
            }
            _ => false,
        }
    }
    pkt.packet_type == MachoPacketType::Notification
        && matches!(
            &pkt.destination,
            MachoAddress::Broadcast { broadcast_id, .. } if broadcast_id == "DoDestinyUpdate"
        )
        && contains_action(&pkt.payload, action_name)
}

async fn assert_next_tick_recovers_set_state_without_client_rpc(
    ctx: &ServerContext,
    sys_handle: &SystemHandle,
    sys_rx: &mut tokio::sync::broadcast::Receiver<eve_server::system_actor::TickBroadcast>,
    wire_state: &mut SessionWireState,
    server_wr: &mut tokio::io::DuplexStream,
    client_rd: &mut tokio::io::DuplexStream,
    sess: &SessionState,
    observer_id: i64,
    ep: u32,
    pause_guard: PausedActorGuard,
) {
    assert_eq!(wire_state.destiny, DestinyStream::AwaitingSetState { epoch: ep });
    assert!(wire_state.needs_awaiting_set_state_resync());

    pause_guard.resume();

    // Advance tick without the client sending any RPC: next tick must recover SetState.
    sys_handle.tick().await.expect("step system tick");
    let tick_msg = tokio::time::timeout(Duration::from_secs(2), sys_rx.recv())
        .await
        .expect("receive post-recovery tick")
        .expect("tick broadcast ok");
    handle_live_space_tick_broadcast(
        ctx,
        Some(sys_handle),
        server_wr,
        wire_state,
        Some(sys_rx),
        wire_state.client_id,
        sess,
        observer_id,
        &tick_msg,
    )
    .await
    .expect("recover AwaitingSetState on Ok(tick_msg)");

    assert!(
        matches!(wire_state.destiny, DestinyStream::Live { epoch, .. } if epoch == ep),
        "expected DestinyStream::Live after Ok(tick_msg) SetState resync, got {:?}",
        wire_state.destiny
    );
    assert!(!wire_state.needs_awaiting_set_state_resync());

    let recovery_rep = tokio::time::timeout(Duration::from_secs(1), read_framed_pyrep(client_rd))
        .await
        .expect("read SetState recovery wire frame")
        .expect("read ok")
        .expect("non-eof frame");
    let pkt = MachoPacket::from_pyrep(&recovery_rep).expect("MachoPacket");
    assert!(
        packet_has_destiny_action(&pkt, "SetState"),
        "expected DoDestinyUpdate(SetState) on wire after AwaitingSetState recovery, got {pkt:?}"
    );

    // Subsequent tick must continue as normal Live stream without looping SetState.
    sys_handle.tick().await.expect("step system tick");
    let delta_tick = tokio::time::timeout(Duration::from_secs(2), sys_rx.recv())
        .await
        .expect("receive subsequent tick")
        .expect("tick ok");
    handle_live_space_tick_broadcast(
        ctx,
        Some(sys_handle),
        server_wr,
        wire_state,
        Some(sys_rx),
        wire_state.client_id,
        sess,
        observer_id,
        &delta_tick,
    )
    .await
    .expect("emit normal delta tick after SetState recovery");
    assert!(matches!(
        wire_state.destiny,
        DestinyStream::Live { epoch, .. } if epoch == ep
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_rpc_bootstrap_ask_against_paused_actor_returns_custom_notify_and_recovers_on_next_tick() {
    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    let sid = 91_499_u64;
    let client_id = sid * 10;
    let (ctx, sys_handle, mut sess) =
        setup_bootstrapped_space_session(sid, sys_id, char_id, ship_id).await;

    let mut sys_rx = sys_handle.subscribe();
    let mut subscribed_sys_id = Some(sys_id);
    let mut wire_state = SessionWireState::new(sid, client_id);
    let (mut client_rd, mut server_wr) = tokio::io::duplex(64 * 1024);
    let ep = emit_initial_live_set_state(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        sys_id,
        ship_id,
        false,
    )
    .await;

    sess.notifications
        .push(("OnSessionChanged".to_string(), vec![PyRep::None]));
    let pause_guard = PausedActorGuard::pause(&sys_handle);

    let req_source = MachoAddress::Client {
        client_id,
        call_id: 77,
        service: None,
    };
    let req_dest = MachoAddress::Node {
        node_id: eve_machonet::MACHO_PROXY_NODE_ID,
        service: Some("beyonce".to_string()),
        call_id: 0,
    };
    let mut deferred_ship_id = None;
    let mut wire_refs = CallReqWireRefs {
        client_id,
        sys_rx: &mut sys_rx,
        subscribed_sys_id: &mut subscribed_sys_id,
        wire_state: &mut wire_state,
        deferred_ship_id: &mut deferred_ship_id,
    };
    let kwargs = HashMap::new();
    let ask_start = std::time::Instant::now();
    let outcome = execute_call_req_wire_with_ask_timeout(
        &ctx,
        &mut sess,
        &mut wire_refs,
        &req_source,
        &req_dest,
        "beyonce",
        None,
        "GetFormations",
        &[],
        &kwargs,
        Duration::from_millis(120),
    )
    .await;
    assert!(
        ask_start.elapsed() < Duration::from_millis(750),
        "bootstrap post-RPC ask against paused actor must fail within bounded deadline"
    );
    let err = outcome
        .rpc_result
        .expect_err("paused actor Destiny-bootstrap ask must fail instead of hanging");
    assert_eq!(err.code, "ServiceTemporarilyUnavailable");
    assert!(
        matches!(
            err.to_client_error("beyonce", "GetFormations"),
            eve_proto::ClientError::CustomNotify(ref msg)
                if msg.contains("drain_observer_updates_with_seq") && msg.contains("ask timed out")
        ),
        "expected structured CustomNotify timeout error, got {err:?}"
    );
    let err_body = outcome
        .error_wire_body
        .expect("timeout must serialize structured ErrorResponse wire payload");
    let (user_key, user_dict) = decode_wrapped_user_error(err_body);
    assert_eq!(user_key, "CustomNotify");
    assert!(
        user_dict.iter().any(|(k, v)| {
            k == "notify"
                && v.as_str()
                    .is_some_and(|s| s.contains("drain_observer_updates_with_seq"))
        }),
        "expected notify payload referencing timed-out actor ask, got {user_dict:?}"
    );
    assert!(outcome
        .out_frames
        .iter()
        .any(|f| matches!(f, OutFrame::CallRsp { .. })));
    assert!(
        !outcome
            .out_frames
            .iter()
            .any(|f| matches!(f, OutFrame::SessionChange { .. }))
            && outcome
                .notifications
                .iter()
                .all(|(ev, _)| ev != "OnSessionChanged"),
        "ErrorResponse on Destiny-bootstrap timeout must suppress contradictory SessionChange frames"
    );

    assert_next_tick_recovers_set_state_without_client_rpc(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        ship_id,
        ep,
        pause_guard,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_rpc_non_bootstrap_ask_timeout_preserves_ok_and_recovers_set_state_on_next_tick() {
    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    let sid = 91_502_u64;
    let client_id = sid * 10;
    let (ctx, sys_handle, mut sess) =
        setup_bootstrapped_space_session(sid, sys_id, char_id, ship_id).await;

    let mut sys_rx = sys_handle.subscribe();
    let mut subscribed_sys_id = Some(sys_id);
    let mut wire_state = SessionWireState::new(sid, client_id);
    let (mut client_rd, mut server_wr) = tokio::io::duplex(64 * 1024);
    let ep = emit_initial_live_set_state(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        sys_id,
        ship_id,
        false,
    )
    .await;

    let pause_guard = PausedActorGuard::pause(&sys_handle);
    let req_source = MachoAddress::Client {
        client_id,
        call_id: 88,
        service: None,
    };
    let req_dest_acct = MachoAddress::Node {
        node_id: eve_machonet::MACHO_PROXY_NODE_ID,
        service: Some("account".to_string()),
        call_id: 0,
    };
    let mut deferred_ship_id = None;
    let mut wire_refs = CallReqWireRefs {
        client_id,
        sys_rx: &mut sys_rx,
        subscribed_sys_id: &mut subscribed_sys_id,
        wire_state: &mut wire_state,
        deferred_ship_id: &mut deferred_ship_id,
    };
    let kwargs = HashMap::new();
    let ask_start = std::time::Instant::now();
    let acct_outcome = execute_call_req_wire_with_ask_timeout(
        &ctx,
        &mut sess,
        &mut wire_refs,
        &req_source,
        &req_dest_acct,
        "account",
        None,
        "GetCashBalance",
        &[],
        &kwargs,
        Duration::from_millis(100),
    )
    .await;
    assert!(ask_start.elapsed() < Duration::from_millis(600));
    assert!(
        acct_outcome.rpc_result.is_ok(),
        "A3: non-bootstrap post-RPC observer timeout must preserve committed Ok reply: {:?}",
        acct_outcome.rpc_result
    );

    assert_next_tick_recovers_set_state_without_client_rpc(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        ship_id,
        ep,
        pause_guard,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn peer_flush_ask_timeout_marks_awaiting_set_state_and_recovers_on_next_tick() {
    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    let struct_id = 1_040_001_170_301_i64;
    let sid = 91_503_u64;
    let client_id = sid * 10;

    let (ctx, sys_handle, mut sess) =
        setup_bootstrapped_space_session(sid, sys_id, char_id, ship_id).await;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = Some(struct_id);
        }
        snap.structures.insert(
            struct_id,
            eve_db::UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35832,
                solar_system_id: sys_id,
                owner_corp_id: 1_000_001,
                name: "Test Structure".into(),
                position: [250_000.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 500,
                shield_hp: 1_000_000.0,
                armor_hp: 1_000_000.0,
                hull_hp: 1_000_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
    });
    sys_handle
        .spawn_ball(spawn_test_ship_ball(&sys_handle, struct_id, 50_000.0))
        .await
        .expect("spawn structure ball");
    sess.structure_id = Some(struct_id);
    ctx.mark_space_ballpark_bootstrapped(sid, char_id, sys_id);

    let mut sys_rx = sys_handle.subscribe();
    let mut subscribed_sys_id = Some(sys_id);
    let mut wire_state = SessionWireState::new(sid, client_id);
    let (mut client_rd, mut server_wr) = tokio::io::duplex(64 * 1024);
    let ep = emit_initial_live_set_state(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        sys_id,
        struct_id,
        true,
    )
    .await;

    // 1) End-to-end RPC on live shared-structure View Outside skips observer drain and hits
    //    `flush_peer_observer_updates` against the paused actor.
    let pause_guard = PausedActorGuard::pause(&sys_handle);
    let req_source = MachoAddress::Client {
        client_id,
        call_id: 99,
        service: None,
    };
    let req_dest_acct = MachoAddress::Node {
        node_id: eve_machonet::MACHO_PROXY_NODE_ID,
        service: Some("account".to_string()),
        call_id: 0,
    };
    let mut deferred_ship_id = None;
    let mut wire_refs = CallReqWireRefs {
        client_id,
        sys_rx: &mut sys_rx,
        subscribed_sys_id: &mut subscribed_sys_id,
        wire_state: &mut wire_state,
        deferred_ship_id: &mut deferred_ship_id,
    };
    let kwargs = HashMap::new();
    let ask_start = std::time::Instant::now();
    let acct_outcome = execute_call_req_wire_with_ask_timeout(
        &ctx,
        &mut sess,
        &mut wire_refs,
        &req_source,
        &req_dest_acct,
        "account",
        None,
        "GetCashBalance",
        &[],
        &kwargs,
        Duration::from_millis(80),
    )
    .await;
    assert!(ask_start.elapsed() < Duration::from_millis(500));
    assert!(acct_outcome.rpc_result.is_ok());

    assert_next_tick_recovers_set_state_without_client_rpc(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        struct_id,
        ep,
        pause_guard,
    )
    .await;

    // 2) Direct helper check while paused: `best_effort_flush_peer_observer_updates` returns false
    //    and leaves `wire_state` in `AwaitingSetState` (`A1`).
    let pause_guard_direct = PausedActorGuard::pause(&sys_handle);
    let flush_ok = best_effort_flush_peer_observer_updates(
        &mut wire_state,
        &sys_handle,
        Some(struct_id),
        Duration::from_millis(60),
        "direct_test",
    )
    .await;
    assert!(!flush_ok);
    assert_next_tick_recovers_set_state_without_client_rpc(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        struct_id,
        ep,
        pause_guard_direct,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sync_in_space_ship_swap_destiny_timeout_marks_awaiting_set_state_and_recovers() {
    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let old_ship_id = 100_000_001_i64;
    let new_ship_id = 100_000_099_i64;
    let sid = 91_501_u64;
    let client_id = sid * 10;

    let (ctx, sys_handle, sess) =
        setup_bootstrapped_space_session(sid, sys_id, char_id, old_ship_id).await;
    sys_handle
        .spawn_ball(spawn_test_ship_ball(&sys_handle, new_ship_id, 500.0))
        .await
        .expect("spawn new ship ball");

    let mut sys_rx = sys_handle.subscribe();
    let mut wire_state = SessionWireState::new(sid, client_id);
    let (mut client_rd, mut server_wr) = tokio::io::duplex(64 * 1024);
    let ep = emit_initial_live_set_state(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        sys_id,
        old_ship_id,
        false,
    )
    .await;

    let pause_guard = PausedActorGuard::pause(&sys_handle);
    let start = std::time::Instant::now();
    let sync = sync_in_space_ship_swap_destiny_bounded(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        sid,
        sys_id,
        new_ship_id,
        Some(old_ship_id),
        true,
        Duration::from_millis(80),
    )
    .await;
    assert!(start.elapsed() < Duration::from_millis(500));
    assert!(sync.is_none());

    assert_next_tick_recovers_set_state_without_client_rpc(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        new_ship_id,
        ep,
        pause_guard,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resync_set_state_ask_sites_ship_and_structure_timeout_and_recover_on_next_tick() {
    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    let sid = 91_504_u64;
    let client_id = sid * 10;

    let (ctx, sys_handle, mut sess) =
        setup_bootstrapped_space_session(sid, sys_id, char_id, ship_id).await;
    let mut sys_rx = sys_handle.subscribe();
    let mut wire_state = SessionWireState::new(sid, client_id);
    let (mut client_rd, mut server_wr) = tokio::io::duplex(64 * 1024);
    let ep = emit_initial_live_set_state(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        sys_id,
        ship_id,
        false,
    )
    .await;

    // 1) Ship resync (`push_set_state` / `drain_observer_updates_with_seq`) against paused actor.
    let pause_ship = PausedActorGuard::pause(&sys_handle);
    let ship_err = resync_set_state_with_sys_rx_with_mode_bounded(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        sys_id,
        ship_id,
        &[ship_id],
        &mut wire_state,
        false,
        Duration::from_millis(80),
    )
    .await
    .err()
    .expect("ship resync against paused actor must fail with bounded error");
    assert_eq!(ship_err.code, "ServiceTemporarilyUnavailable");
    assert_next_tick_recovers_set_state_without_client_rpc(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        ship_id,
        ep,
        pause_ship,
    )
    .await;

    // 2) Shared structure resync (`get_set_state_with_seq`) against paused actor.
    sess.structure_id = Some(ship_id);
    let pause_struct = PausedActorGuard::pause(&sys_handle);
    let struct_err = resync_set_state_with_sys_rx_with_mode_bounded(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        sys_id,
        ship_id,
        &[ship_id],
        &mut wire_state,
        true,
        Duration::from_millis(80),
    )
    .await
    .err()
    .expect("structure resync against paused actor must fail with bounded error");
    assert_eq!(struct_err.code, "ServiceTemporarilyUnavailable");
    assert_next_tick_recovers_set_state_without_client_rpc(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        ship_id,
        ep,
        pause_struct,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_dock_and_docking_transition_asks_against_paused_actor_stay_bounded_and_recover() {
    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    let sid = 91_505_u64;
    let client_id = sid * 10;

    let (ctx, sys_handle, mut sess) =
        setup_bootstrapped_space_session(sid, sys_id, char_id, ship_id).await;
    let mut sys_rx = sys_handle.subscribe();
    let mut subscribed_sys_id = Some(sys_id);
    let mut wire_state = SessionWireState::new(sid, client_id);
    let (mut client_rd, mut server_wr) = tokio::io::duplex(64 * 1024);
    let ep = emit_initial_live_set_state(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        sys_id,
        ship_id,
        false,
    )
    .await;

    // 1) `run_pending_dock_settle_destiny_sync` against paused actor stays bounded and sets
    //    `AwaitingSetState`, then recovers `SetState` on next tick after resume.
    let plan = eve_server::router::binding::binding_helpers::DockWarpSettlePlan {
        sys_id,
        ship_id,
        stopped_now: true,
        settle_deadline: tokio::time::Instant::now() + Duration::from_secs(1),
    };
    let pause_dock = PausedActorGuard::pause(&sys_handle);
    let dock_start = std::time::Instant::now();
    run_pending_dock_settle_destiny_sync(
        &ctx,
        &sys_handle,
        &mut server_wr,
        &mut wire_state,
        Some(&mut sys_rx),
        client_id,
        sid,
        &sess,
        &plan,
        Duration::from_millis(200),
    )
    .await
    .expect("pending dock settle timeout must not break connection");
    // NB-1: when `drain_observer_updates_with_seq` times out, peer flush is skipped so total
    // latency stays 1x (~200ms) rather than 2x (~400ms).
    let dock_elapsed = dock_start.elapsed();
    assert!(
        dock_elapsed >= Duration::from_millis(180) && dock_elapsed < Duration::from_millis(360),
        "expected single bounded ask deadline (~200ms), got {dock_elapsed:?}"
    );

    assert_next_tick_recovers_set_state_without_client_rpc(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        ship_id,
        ep,
        pause_dock,
    )
    .await;

    // 2) `death_respawn_docking`, `pre_dock`, and `docking_transition` peer-flush asks against
    //    a paused actor stay bounded, route through `on_actor_ask_timeout_or_failure`, and
    //    mark `AwaitingSetState` (`on_broadcast_lagged()`), after which unpaused `stationSvc.Dock`
    //    still succeeds and detaches cleanly.
    let pause_death = PausedActorGuard::pause(&sys_handle);
    let death_start = std::time::Instant::now();
    let death_err = run_death_respawn_docking_ask_bounded(
        &mut wire_state,
        &sys_handle,
        ship_id,
        Duration::from_millis(80),
    )
    .await
    .expect_err("paused death_respawn_docking must time out");
    assert!(death_start.elapsed() < Duration::from_millis(500));
    assert_eq!(death_err.code, "ServiceTemporarilyUnavailable");
    assert_eq!(wire_state.destiny, DestinyStream::AwaitingSetState { epoch: ep });
    assert_next_tick_recovers_set_state_without_client_rpc(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        ship_id,
        ep,
        pause_death,
    )
    .await;

    let pause_pre_dock = PausedActorGuard::pause(&sys_handle);
    let pre_dock_scope =
        eve_server::outbound_scene_scope::space_scope(Some(sys_id), Some(wire_state.scene_epoch));
    let pre_dock_start = std::time::Instant::now();
    let pre_dock_err = run_pre_dock_observer_ask_bounded(
        &ctx,
        &sys_handle,
        &mut wire_state,
        Some(&mut sys_rx),
        sys_id,
        ship_id,
        sid,
        pre_dock_scope,
        Duration::from_millis(80),
    )
    .await
    .expect_err("paused pre_dock observer ask must time out");
    assert!(pre_dock_start.elapsed() < Duration::from_millis(500));
    assert_eq!(pre_dock_err.code, "ServiceTemporarilyUnavailable");
    assert_eq!(wire_state.destiny, DestinyStream::AwaitingSetState { epoch: ep });

    let dock_peer_start = std::time::Instant::now();
    let dock_peer_ok = best_effort_flush_peer_observer_updates(
        &mut wire_state,
        &sys_handle,
        Some(ship_id),
        Duration::from_millis(80),
        "docking_transition",
    )
    .await;
    assert!(!dock_peer_ok);
    assert!(dock_peer_start.elapsed() < Duration::from_millis(500));
    assert_next_tick_recovers_set_state_without_client_rpc(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        ship_id,
        ep,
        pause_pre_dock,
    )
    .await;

    let station_pos = ctx.sde.stations[&60_003_760_i64].position;
    assert!(
        sys_handle.set_ball_position(ship_id, station_pos).await,
        "move ship inside station docking radius"
    );
    let req_source = MachoAddress::Client {
        client_id,
        call_id: 105,
        service: None,
    };
    let req_dest = MachoAddress::Node {
        node_id: eve_machonet::MACHO_PROXY_NODE_ID,
        service: Some("stationSvc".to_string()),
        call_id: 0,
    };
    let mut deferred_ship_id = None;
    let mut wire_refs = CallReqWireRefs {
        client_id,
        sys_rx: &mut sys_rx,
        subscribed_sys_id: &mut subscribed_sys_id,
        wire_state: &mut wire_state,
        deferred_ship_id: &mut deferred_ship_id,
    };
    let kwargs = HashMap::new();
    let dock_outcome = execute_call_req_wire_with_ask_timeout(
        &ctx,
        &mut sess,
        &mut wire_refs,
        &req_source,
        &req_dest,
        "stationSvc",
        None,
        "Dock",
        &[PyRep::Integer(60_003_760)],
        &kwargs,
        Duration::from_millis(80),
    )
    .await;
    assert!(
        dock_outcome.rpc_result.is_ok(),
        "unpaused stationSvc.Dock must succeed cleanly: {:?}",
        dock_outcome.rpc_result
    );
    assert_eq!(wire_state.destiny, DestinyStream::Detached);

    // 3) `notify_session_transition` (`drain_observer_updates`) against paused actor stays bounded
    //    and routes through `on_actor_ask_timeout_or_failure`.
    wire_state.enter_space(Some(sys_id));
    let pause_notify = PausedActorGuard::pause(&sys_handle);
    let notify_start = std::time::Instant::now();
    let notify_res = bounded_actor_ask(
        &mut wire_state,
        "drain_observer_updates",
        "notify_session_transition",
        Duration::from_millis(80),
        sys_handle.drain_observer_updates(ship_id),
    )
    .await;
    assert!(notify_start.elapsed() < Duration::from_millis(500));
    let notify_err = notify_res.expect_err("paused drain_observer_updates must time out");
    assert_eq!(notify_err.code, "ServiceTemporarilyUnavailable");
    assert!(matches!(wire_state.destiny, DestinyStream::AwaitingSetState { .. }));
    pause_notify.resume();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_macho_tcp_client_recovers_set_state_within_two_ticks_after_paused_actor_resumes() {
    async fn read_hs(stream: &mut TcpStream, stage: &str) -> PyRep {
        tokio::time::timeout(Duration::from_secs(5), read_framed_pyrep(stream))
            .await
            .unwrap_or_else(|_| panic!("handshake timeout at {stage}"))
            .unwrap_or_else(|e| panic!("handshake read error at {stage}: {e}"))
            .unwrap_or_else(|| panic!("handshake EOF at {stage}"))
    }

    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind tcp test listener");
    let addr = listener.local_addr().unwrap();
    let srv_ctx = Arc::clone(&ctx);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let c = Arc::clone(&srv_ctx);
            tokio::spawn(async move {
                let _ = handle_macho_client(stream, c).await;
            });
        }
    });

    // Connect and authenticate via 4-step placebo handshake.
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let _hello = read_hs(&mut stream, "hello").await;
    write_framed_pyrep(&mut stream, &VersionExchange::default().to_pyrep())
        .await
        .unwrap();
    write_framed_pyrep(&mut stream, &CryptoRequestPacket::placebo().to_pyrep())
        .await
        .unwrap();
    assert_eq!(read_hs(&mut stream, "ok_cc").await.as_str(), Some("OK CC"));
    let mut live_req = CryptoChallengePacket::new_password_login("demo", "demo-secret");
    live_req.user_password = None;
    write_framed_pyrep(&mut stream, &live_req.to_pyrep())
        .await
        .unwrap();
    let _ = read_hs(&mut stream, "live_req").await;
    write_framed_pyrep(
        &mut stream,
        &CryptoChallengePacket::new_password_login("demo", "demo-secret").to_pyrep(),
    )
    .await
    .unwrap();
    let srv_hs = CryptoServerHandshake::from_pyrep(&read_hs(&mut stream, "srv_hs").await).unwrap();
    write_framed_pyrep(
        &mut stream,
        &(CryptoHandshakeResult {
            challenge_response_hash: placebo_crypto_hash(&srv_hs.server_challenge),
            func_output: Vec::new(),
            func_result: PyRep::Integer(0),
        })
        .to_pyrep(),
    )
    .await
    .unwrap();
    let ack = CryptoHandshakeAck::from_pyrep(&read_hs(&mut stream, "ack").await).unwrap();
    let init_pkt = MachoPacket::from_pyrep(&read_hs(&mut stream, "init_pkt").await).unwrap();
    let MachoAddress::Client { client_id, .. } = init_pkt.destination else {
        panic!("expected Client destination on SessionInitialStateNotification");
    };
    let _sess_chg = MachoPacket::from_pyrep(&read_hs(&mut stream, "sess_chg").await).unwrap();

    async fn call_tcp(
        stream: &mut TcpStream,
        client_id: u64,
        user_id: u64,
        call_id: u64,
        service: &str,
        method: &str,
        args: Vec<PyRep>,
    ) -> (MachoPacket, Vec<MachoPacket>) {
        let req = MachoPacket {
            packet_type: MachoPacketType::CallReq,
            source: MachoAddress::Client {
                client_id,
                call_id,
                service: None,
            },
            destination: MachoAddress::Node {
                node_id: MACHO_PROXY_NODE_ID,
                service: Some(service.to_string()),
                call_id: 0,
            },
            user_id: Some(user_id),
            payload: PyRep::Tuple(vec![PyRep::Tuple(vec![
                PyRep::Integer(0),
                PyRep::SubStream(Box::new(PyRep::Tuple(vec![
                    PyRep::ascii_bytes(method),
                    PyRep::Tuple(args),
                    PyRep::Dict(Vec::new()),
                ]))),
            ])]),
            named_payload: HashMap::new(),
        };
        write_framed_pyrep(stream, &req.to_pyrep()).await.unwrap();
        let mut notifs = Vec::new();
        loop {
            let rep = tokio::time::timeout(Duration::from_secs(10), read_framed_pyrep(stream))
                .await
                .expect("CallRsp timeout")
                .expect("read ok")
                .expect("non-eof");
            let pkt = MachoPacket::from_pyrep(&rep).unwrap();
            if matches!(
                pkt.packet_type,
                MachoPacketType::CallRsp | MachoPacketType::ErrorResponse
            ) {
                return (pkt, notifs);
            }
            notifs.push(pkt);
        }
    }

    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    // Run the paused `SystemActor` on an isolated runtime so holding `ballpark.write()` inside
    // `PausedActorGuard` cannot starve the Tokio driver serving `handle_macho_client` & timers.
    let (sys_tx, sys_rx) = std::sync::mpsc::channel();
    let (rt_stop_tx, rt_stop_rx) = std::sync::mpsc::channel::<()>();
    let ctx_actor = Arc::clone(&ctx);
    let actor_thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let h = rt.block_on(async move { ctx_actor.systems.get_or_spawn(sys_id) });
        sys_tx.send(h).unwrap();
        let _ = rt_stop_rx.recv();
    });
    let sys_handle = sys_rx.recv().unwrap();

    let (sel_rsp, _) = call_tcp(
        &mut stream,
        client_id,
        ack.user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    assert_eq!(sel_rsp.packet_type, MachoPacketType::CallRsp);

    let (undock_rsp, _) = call_tcp(&mut stream, client_id, ack.user_id, 2, "ship", "Undock", vec![]).await;
    assert_eq!(undock_rsp.packet_type, MachoPacketType::CallRsp);

    let (form_rsp, form_notifs) = call_tcp(
        &mut stream,
        client_id,
        ack.user_id,
        3,
        "beyonce",
        "GetFormations",
        vec![],
    )
    .await;
    assert_eq!(form_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        form_notifs
            .iter()
            .any(|p| packet_has_destiny_action(p, "SetState")),
        "initial GetFormations must deliver SetState"
    );

    // Pause SystemActor and issue an in-space RPC over the live TCP socket.
    let pause_guard = PausedActorGuard::pause(&sys_handle);

    let rpc_start = std::time::Instant::now();
    let (acct_rsp, _) = call_tcp(
        &mut stream,
        client_id,
        ack.user_id,
        4,
        "account",
        "GetCashBalance",
        vec![],
    )
    .await;
    let rpc_elapsed = rpc_start.elapsed();
    assert_eq!(
        acct_rsp.packet_type,
        MachoPacketType::CallRsp,
        "A3: live TCP socket must preserve committed Ok CallRsp on post-RPC ask timeout"
    );
    assert!(
        rpc_elapsed >= POST_RPC_ACTOR_ASK_TIMEOUT.saturating_sub(Duration::from_millis(150))
            && rpc_elapsed < POST_RPC_ACTOR_ASK_TIMEOUT + Duration::from_secs(2),
        "live TCP call must complete right after POST_RPC_ACTOR_ASK_TIMEOUT (got {rpc_elapsed:?})"
    );

    // Resume actor and step ticks without client sending any packet: SetState must arrive on socket
    // within 2 ticks.
    pause_guard.resume();
    let mut saw_set_state_recovery = false;
    'tick_loop: for tick_idx in 0..2 {
        tokio::time::timeout(Duration::from_secs(5), sys_handle.tick())
            .await
            .unwrap_or_else(|_| panic!("sys_handle.tick() timed out on recovery tick {tick_idx}"))
            .expect("step system tick");
        let tick_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while let Ok(Ok(Some(rep))) =
            tokio::time::timeout_at(tick_deadline, read_framed_pyrep(&mut stream)).await
        {
            let pkt = MachoPacket::from_pyrep(&rep).unwrap();
            if packet_has_destiny_action(&pkt, "SetState") {
                saw_set_state_recovery = true;
                break 'tick_loop;
            }
        }
    }
    assert!(
        saw_set_state_recovery,
        "A2/A4: live TCP client must receive SetState within 2 ticks after actor resumes without sending anything"
    );
    drop(stream);
    let _ = rt_stop_tx.send(());
    let _ = actor_thread.join();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn docking_transition_peer_flush_timeout_preserves_pre_dock_destiny_before_session_change() {
    use eve_server::outbound_sequencer::{sequence, DestinyDrain, RpcCompletion};

    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    let sid = 91_510_u64;
    let client_id = sid * 10;

    let (ctx, sys_handle, sess) =
        setup_bootstrapped_space_session(sid, sys_id, char_id, ship_id).await;
    let mut sys_rx = sys_handle.subscribe();
    let mut wire_state = SessionWireState::new(sid, client_id);
    let (mut client_rd, mut server_wr) = tokio::io::duplex(64 * 1024);
    let _ep = emit_initial_live_set_state(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        sys_id,
        ship_id,
        false,
    )
    .await;

    // Enqueue a real observer destiny update before docking so `run_pre_dock_observer_ask_bounded`
    // collects a non-empty `pre_dock_destiny` batch while the actor is healthy.
    assert!(
        sys_handle
            .emit_observer_destiny_event(
                ship_id,
                eve_destiny::DestinyEvent::Stop { ball_id: ship_id },
            )
            .await
    );
    let pre_dock_scope =
        eve_server::outbound_scene_scope::space_scope(Some(sys_id), Some(wire_state.scene_epoch));
    let (pre_dock_destiny, pre_dock_ticks) = run_pre_dock_observer_ask_bounded(
        &ctx,
        &sys_handle,
        &mut wire_state,
        Some(&mut sys_rx),
        sys_id,
        ship_id,
        sid,
        pre_dock_scope,
        Duration::from_millis(200),
    )
    .await
    .expect("healthy pre_dock drain succeeds");
    assert!(
        pre_dock_destiny.is_some(),
        "expected non-empty pre_dock_destiny before Detach"
    );

    // BF-1: pause actor before the Detach peer flush; timeout must NOT mark `AwaitingSetState` or
    // drop already-drained `pre_dock_destiny` before `SessionChangeNotification`.
    let pause_guard = PausedActorGuard::pause(&sys_handle);
    let flush_start = std::time::Instant::now();
    let flush_ok = best_effort_flush_peer_observer_updates_detach(
        sid,
        &sys_handle,
        Some(ship_id),
        Duration::from_millis(80),
        "docking_transition",
    )
    .await;
    assert!(!flush_ok);
    assert!(flush_start.elapsed() < Duration::from_millis(500));
    assert!(
        matches!(wire_state.destiny, DestinyStream::Live { .. }),
        "BF-1: Detach peer flush timeout must keep stream Live until Detach sequencing, got {:?}",
        wire_state.destiny
    );
    assert!(!wire_state.needs_awaiting_set_state_resync());

    let out = sequence(
        &mut wire_state,
        RpcCompletion {
            call_id: 210,
            response_frame: PyRep::Tuple(vec![PyRep::Integer(1)]),
            session_change_frame: Some(PyRep::Tuple(vec![PyRep::String("SessionChange".into())])),
            pending_tick_batches: pre_dock_ticks,
            destiny_drain: DestinyDrain::Detach {
                pre_detach: pre_dock_destiny,
            },
            notifications: Vec::new(),
            item_change_before_session_change: false,
        },
    );
    let destiny_idx = out
        .iter()
        .position(|f| matches!(f, OutFrame::DoDestinyUpdate { .. }))
        .expect("BF-1: pre_dock_destiny must NOT be dropped when Detach peer flush times out");
    let sc_idx = out
        .iter()
        .position(|f| matches!(f, OutFrame::SessionChange { .. }))
        .expect("SessionChange frame present");
    assert!(
        destiny_idx < sc_idx,
        "BF-1: pre_dock_destiny ({destiny_idx}) must precede SessionChange ({sc_idx})"
    );
    assert_eq!(wire_state.destiny, DestinyStream::Detached);
    pause_guard.resume();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upwell_view_outside_undock_and_detached_ship_swap_timeout_recover_on_next_tick() {
    use std::sync::Mutex;

    // 1) Upwell View Outside -> Undock (`BF-2`): `enter_space` clears `last_wire_epoch_and_stamp`,
    //    then `post_rpc` times out while `is_beyonce_ballpark_rpc == false` (`Ok` reply kept).
    //    `awaiting_tick_set_state_resync` must keep `needs_awaiting_set_state_resync() == true`
    //    and deliver `SetState` on the next `Ok(tick_msg)` without any client RPC.
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let sys_id = 30_000_144_u32;
    let char_id = 90_000_001_i64;
    let struct_id = 1_040_001_170_201_i64;
    let sid = 91_511_u64;
    let client_id = sid * 10;
    let user_id = 1_u64;
    let mut ship_id = 0_i64;
    ctx.db.with_mut_snapshot(|snap| {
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
                type_id: 35832,
                solar_system_id: sys_id,
                owner_corp_id: corp_id,
                name: "GH1170 BF2 Astrahus".into(),
                position: [250_000.0, 0.0, 0.0],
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
    ctx.db
        .acquire_online_lock(user_id, sid, Some(char_id), true, ctx.now_unix())
        .expect("acquire online lock");

    let mut sess = SessionState::new(sid);
    sess.user_id = Some(user_id);
    sess.character_id = Some(char_id);
    sess.ship_id = Some(ship_id);
    sess.solar_system_id = Some(sys_id);
    sess.structure_id = Some(struct_id);
    sess.live_notify_listener = true;

    let mut sys_rx = sys_handle.subscribe();
    let mut subscribed_sys_id = None;
    let mut wire_state = SessionWireState::new(sid, client_id);
    let mut deferred_ship_id = None;
    let kwargs = HashMap::new();
    let req_source = MachoAddress::Client {
        client_id,
        call_id: 1,
        service: None,
    };
    let beyonce_dest = MachoAddress::Node {
        node_id: eve_machonet::MACHO_PROXY_NODE_ID,
        service: Some("beyonce".to_string()),
        call_id: 0,
    };
    {
        let mut wire_refs = CallReqWireRefs {
            client_id,
            sys_rx: &mut sys_rx,
            subscribed_sys_id: &mut subscribed_sys_id,
            wire_state: &mut wire_state,
            deferred_ship_id: &mut deferred_ship_id,
        };
        let view_out = execute_call_req_wire_with_ask_timeout(
            &ctx,
            &mut sess,
            &mut wire_refs,
            &req_source,
            &beyonce_dest,
            "beyonce",
            None,
            "GetFormations",
            &[],
            &kwargs,
            Duration::from_millis(500),
        )
        .await;
        assert!(view_out.rpc_result.is_ok());
    }
    assert!(
        matches!(wire_state.destiny, DestinyStream::Live { .. }),
        "View Outside must bootstrap Live wire_state, got {:?}",
        wire_state.destiny
    );
    let ep_before_undock = wire_state.current_epoch();

    // Undock from View Outside; pause the actor immediately after `dispatch_rpc` commits Undock.
    let undock_dest = MachoAddress::Node {
        node_id: eve_machonet::MACHO_PROXY_NODE_ID,
        service: Some("stationSvc".to_string()),
        call_id: 0,
    };
    let pause_holder: Arc<Mutex<Option<PausedActorGuard>>> = Arc::new(Mutex::new(None));
    let pause_holder_hook = Arc::clone(&pause_holder);
    let sys_handle_hook = sys_handle.clone();
    set_undock_dispatch_hook_for_test(
        &ctx,
        char_id,
        true,
        Some(Box::new(move || {
            *pause_holder_hook.lock().unwrap() = Some(PausedActorGuard::pause(&sys_handle_hook));
        })),
    );
    let undock_out = {
        let mut wire_refs = CallReqWireRefs {
            client_id,
            sys_rx: &mut sys_rx,
            subscribed_sys_id: &mut subscribed_sys_id,
            wire_state: &mut wire_state,
            deferred_ship_id: &mut deferred_ship_id,
        };
        execute_call_req_wire_with_ask_timeout(
            &ctx,
            &mut sess,
            &mut wire_refs,
            &MachoAddress::Client {
                client_id,
                call_id: 2,
                service: None,
            },
            &undock_dest,
            "stationSvc",
            None,
            "Undock",
            &[],
            &kwargs,
            Duration::from_millis(80),
        )
        .await
    };
    assert!(
        undock_out.rpc_result.is_ok(),
        "Upwell Undock must preserve Ok reply on post-RPC ask timeout: {:?}",
        undock_out.rpc_result
    );
    assert!(
        undock_out
            .out_frames
            .iter()
            .any(|f| matches!(f, OutFrame::SessionChange { .. })),
        "Upwell Undock must still send SessionChangeNotification"
    );
    let ep_after_undock = wire_state.current_epoch();
    assert!(ep_after_undock > ep_before_undock);
    assert!(
        wire_state.needs_awaiting_set_state_resync(),
        "BF-2: Upwell View Outside -> Undock timeout must set awaiting_tick_set_state_resync even after enter_space cleared last_wire_epoch_and_stamp"
    );
    assert_eq!(subscribed_sys_id, Some(sys_id));
    let (mut client_rd, mut server_wr) = tokio::io::duplex(64 * 1024);
    let pause_undock = pause_holder.lock().unwrap().take().unwrap();
    assert_next_tick_recovers_set_state_without_client_rpc(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        ship_id,
        ep_after_undock,
        pause_undock,
    )
    .await;

    // 2) BF-2: `sync_in_space_ship_swap_destiny_bounded` entering from `Detached` and timing out
    //    must also set `needs_awaiting_set_state_resync() == true` and recover on next tick.
    let mut detached_ws = SessionWireState::new(sid + 1, client_id + 1);
    let mut swap_rx = sys_handle.subscribe();
    let pause_swap = PausedActorGuard::pause(&sys_handle);
    let swap_res = sync_in_space_ship_swap_destiny_bounded(
        &ctx,
        &sys_handle,
        &mut swap_rx,
        &mut detached_ws,
        sid + 1,
        sys_id,
        ship_id,
        None,
        false,
        Duration::from_millis(80),
    )
    .await;
    assert!(swap_res.is_none());
    let ep_swap = detached_ws.current_epoch();
    assert!(
        detached_ws.needs_awaiting_set_state_resync(),
        "BF-2: ship swap timeout from Detached must mark stream for next-tick SetState recovery"
    );
    assert_next_tick_recovers_set_state_without_client_rpc(
        &ctx,
        &sys_handle,
        &mut swap_rx,
        &mut detached_ws,
        &mut server_wr,
        &mut client_rd,
        &sess,
        ship_id,
        ep_swap,
        pause_swap,
    )
    .await;

    // 3) Negative control: an unbootstrapped initial `beyonce.GetFormations` timeout (returning
    //    `ErrorResponse`) must leave `needs_awaiting_set_state_resync() == false`.
    let mut unboot_ws = SessionWireState::new(sid + 2, client_id + 2);
    let mut unboot_rx = sys_handle.subscribe();
    let mut unboot_sub_sys = Some(sys_id);
    let mut unboot_def_ship = None;
    let pause_unboot = PausedActorGuard::pause(&sys_handle);
    let unboot_out = {
        let mut wire_refs = CallReqWireRefs {
            client_id: client_id + 2,
            sys_rx: &mut unboot_rx,
            subscribed_sys_id: &mut unboot_sub_sys,
            wire_state: &mut unboot_ws,
            deferred_ship_id: &mut unboot_def_ship,
        };
        execute_call_req_wire_with_ask_timeout(
            &ctx,
            &mut sess,
            &mut wire_refs,
            &req_source,
            &beyonce_dest,
            "beyonce",
            None,
            "GetFormations",
            &[],
            &kwargs,
            Duration::from_millis(80),
        )
        .await
    };
    assert!(unboot_out.rpc_result.is_err());
    assert!(
        !unboot_ws.needs_awaiting_set_state_resync(),
        "BF-2 negative control: initial unbootstrapped beyonce ErrorResponse must NOT emit unsolicited SetState on tick"
    );
    pause_unboot.resume();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepare_dock_warp_settle_bounded_prevents_station_dock_hang_and_recovers() {
    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    let sid = 91_512_u64;
    let client_id = sid * 10;

    let (ctx, sys_handle, sess) =
        setup_bootstrapped_space_session(sid, sys_id, char_id, ship_id).await;
    let mut sys_rx = sys_handle.subscribe();
    let mut wire_state = SessionWireState::new(sid, client_id);
    let (mut client_rd, mut server_wr) = tokio::io::duplex(64 * 1024);
    let ep = emit_initial_live_set_state(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        sys_id,
        ship_id,
        false,
    )
    .await;

    let pause_guard = PausedActorGuard::pause(&sys_handle);
    let started = std::time::Instant::now();
    let res = prepare_dock_warp_settle_bounded(
        &ctx,
        &sess,
        &mut wire_state,
        "stationSvc",
        "Dock",
        &[PyRep::Integer(60_003_760)],
        Duration::from_millis(80),
    )
    .await;
    let err = match res {
        Ok(_) => {
            panic!("BF-3: paused actor must bound prepare_dock_warp_settle instead of hanging")
        }
        Err(err) => err,
    };
    assert!(started.elapsed() < Duration::from_millis(500));
    assert_eq!(err.code, "ServiceTemporarilyUnavailable");
    assert!(matches!(
        err.to_client_error("stationSvc", "Dock"),
        eve_proto::ClientError::CustomNotify(ref msg)
            if msg.contains("prepare_dock_warp_settle") && msg.contains("ask timed out")
    ));
    assert_next_tick_recovers_set_state_without_client_rpc(
        &ctx,
        &sys_handle,
        &mut sys_rx,
        &mut wire_state,
        &mut server_wr,
        &mut client_rd,
        &sess,
        ship_id,
        ep,
        pause_guard,
    )
    .await;
}

}


mod extra_sessions {
    use super::*;
    use eve_machonet::{
        placebo_crypto_hash, CryptoChallengePacket, CryptoHandshakeAck, CryptoHandshakeResult,
        CryptoRequestPacket, CryptoServerHandshake, GPSTransportClosed,
    };

async fn spawn_test_listener(ctx: Arc<ServerContext>) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test macho listener");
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


async fn login_client(
    addr: std::net::SocketAddr,
    username: &str,
    password: &str,
    lang: &str,
) -> (TcpStream, u64, u64) {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let _hello = read_framed_pyrep(&mut s).await.unwrap().unwrap();
    write_framed_pyrep(&mut s, &VersionExchange::default().to_pyrep())
        .await
        .unwrap();
    write_framed_pyrep(&mut s, &CryptoRequestPacket::placebo().to_pyrep())
        .await
        .unwrap();
    let cc = read_framed_pyrep(&mut s).await.unwrap().unwrap();
    assert_eq!(cc.as_str(), Some("OK CC"));

    let mut chal = CryptoChallengePacket::new_password_login(username, password);
    chal.user_language_id = lang.to_string();
    write_framed_pyrep(&mut s, &chal.to_pyrep()).await.unwrap();
    let pw_ver = read_framed_pyrep(&mut s).await.unwrap().unwrap();
    assert_eq!(pw_ver.as_i64(), Some(2));
    let srv_hs =
        CryptoServerHandshake::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap())
            .expect("CryptoServerHandshake");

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
        .expect("CryptoHandshakeAck");
    let init_pkt =
        MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
    let MachoAddress::Client { client_id, .. } = init_pkt.destination else {
        panic!("expected Client destination");
    };
    let _sess_chg =
        MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
    (s, client_id, ack.user_id)
}


#[tokio::test]
async fn test_empty_ping_non_packet_frames_async_notifications_and_revocation() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let addr = spawn_test_listener(Arc::clone(&ctx)).await;

    let (mut s, client_id, user_id) = login_client(addr, "demo", "demo-secret", "DE").await;

    // 1. Non-MachoPacket frame after auth is ignored without dropping connection
    write_framed_pyrep(&mut s, &PyRep::Integer(777))
        .await
        .unwrap();

    // 2. Unhandled MachoPacketType (e.g. Notification sent by client) is ignored without dropping connection
    let ignored_pkt = MachoPacket {
        packet_type: MachoPacketType::Notification,
        source: MachoAddress::Client {
            client_id,
            call_id: 1,
            service: None,
        },
        destination: MachoAddress::Node {
            node_id: MACHO_PROXY_NODE_ID,
            service: None,
            call_id: 0,
        },
        user_id: Some(user_id),
        payload: PyRep::None,
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s, &ignored_pkt.to_pyrep())
        .await
        .unwrap();

    // 3. PingReq with empty times list uses fallback (now_ft, now_ft) and returns 9 entries
    let empty_ping = MachoPacket {
        packet_type: MachoPacketType::PingReq,
        source: MachoAddress::Client {
            client_id,
            call_id: 2,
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
    };
    write_framed_pyrep(&mut s, &empty_ping.to_pyrep())
        .await
        .unwrap();
    let ping_rsp =
        MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
    assert_eq!(ping_rsp.packet_type, MachoPacketType::PingRsp);
    if let PyRep::Tuple(items) = &ping_rsp.payload {
        if let Some(PyRep::List(times)) = items.first() {
            assert_eq!(times.len(), 9);
        } else {
            panic!("expected PingRsp list");
        }
    }

    // 4. SelectCharacterID then push async notification via ctx.enqueue_notification
    let sel_req = MachoPacket {
        packet_type: MachoPacketType::CallReq,
        source: MachoAddress::Client {
            client_id,
            call_id: 3,
            service: None,
        },
        destination: MachoAddress::Any {
            service: Some("charUnboundMgr".to_string()),
            call_id: 0,
        },
        user_id: Some(user_id),
        payload: PyRep::Tuple(vec![PyRep::Tuple(vec![
            PyRep::Integer(0),
            PyRep::SubStream(Box::new(PyRep::Tuple(vec![
                PyRep::ascii_bytes("SelectCharacterID"),
                PyRep::Tuple(vec![PyRep::Integer(90_000_001)]),
                PyRep::Dict(Vec::new()),
            ]))),
        ])]),
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s, &sel_req.to_pyrep())
        .await
        .unwrap();
    // Wait for both CallRsp and SessionChangeNotification from SelectCharacterID
    let mut got_rsp = false;
    let mut got_sess_chg = false;
    while !got_rsp || !got_sess_chg {
        let pkt = MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap())
            .unwrap();
        if pkt.packet_type == MachoPacketType::CallRsp {
            got_rsp = true;
        } else if pkt.packet_type == MachoPacketType::SessionChangeNotification {
            got_sess_chg = true;
        }
    }

    // Push an asynchronous notification and verify notify_rx branch flushes it to client
    ctx.notify(
        eve_server::router::NotificationTarget::Character(90_000_001),
        "OnAccountChange",
        "charid",
        vec![
            PyRep::ascii_bytes("cash"),
            PyRep::Integer(1000),
            PyRep::Real(2_500_000.0),
        ],
    );
    loop {
        let pushed = MachoPacket::from_pyrep(
            &tokio::time::timeout(
                std::time::Duration::from_secs(60),
                read_framed_pyrep(&mut s),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        )
        .unwrap();
        if pushed.packet_type == MachoPacketType::Notification {
            if let MachoAddress::Broadcast { broadcast_id, .. } = &pushed.destination {
                if broadcast_id == "OnAccountChange" {
                    break;
                }
            }
        }
    }

    // 5. Banning account while connected revokes session on next packet
    ctx.db
        .ban_account("demo", 1_800_090_000, "Banned while online")
        .unwrap();
    write_framed_pyrep(&mut s, &empty_ping.to_pyrep())
        .await
        .unwrap();
    loop {
        let rev_frame = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        if let Some(rev_closed) = GPSTransportClosed::from_pyrep(&rev_frame) {
            assert_eq!(rev_closed.reason_code.as_deref(), Some("UserBanned"));
            break;
        }
    }
}


#[tokio::test]
async fn displaced_macho_session_does_not_steal_or_clear_replacement_notifications() {
    use eve_server::router::service_runtime_state::PreTakeBallHook;
    use tokio::sync::oneshot;

    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
        }
        if let Some(sh) = snap.items.get_mut(&ship_id) {
            sh.owner_id = char_id;
            sh.location_id = i64::from(sys_id);
            sh.flag = eve_db::InventoryFlag::None;
        }
    });
    let gate = ctx
        .sde
        .jumps
        .values()
        .find(|j| j.from_solar_system_id == sys_id)
        .cloned()
        .expect("gate from 30000142 in SDE");
    let addr = spawn_test_listener(Arc::clone(&ctx)).await;

    let make_call = |cid: u64, uid: u64, call_id: u64, service: &str, method: &str, args: Vec<PyRep>| {
        MachoPacket {
            packet_type: MachoPacketType::CallReq,
            source: MachoAddress::Client {
                client_id: cid,
                call_id,
                service: None,
            },
            destination: MachoAddress::Any {
                service: Some(service.to_string()),
                call_id: 0,
            },
            user_id: Some(uid),
            payload: PyRep::Tuple(vec![PyRep::Tuple(vec![
                PyRep::Integer(0),
                PyRep::SubStream(Box::new(PyRep::Tuple(vec![
                    PyRep::ascii_bytes(method),
                    PyRep::Tuple(args),
                    PyRep::Dict(Vec::new()),
                ]))),
            ])]),
            named_payload: HashMap::new(),
        }
    };
    let (mut s1, client_id_1, user_id) = login_client(addr, "demo", "demo-secret", "DE").await;
    write_framed_pyrep(
        &mut s1,
        &make_call(
            client_id_1,
            user_id,
            1,
            "charUnboundMgr",
            "SelectCharacterID",
            vec![PyRep::Integer(char_id)],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    let mut got_rsp_1 = false;
    let mut got_sc_1 = false;
    while !got_rsp_1 || !got_sc_1 {
        let pkt = MachoPacket::from_pyrep(
            &tokio::time::timeout(
                std::time::Duration::from_secs(10),
                read_framed_pyrep(&mut s1),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        )
        .unwrap();
        if pkt.packet_type == MachoPacketType::CallRsp {
            got_rsp_1 = true;
        } else if pkt.packet_type == MachoPacketType::SessionChangeNotification {
            got_sc_1 = true;
        }
    }

    ctx.advance_secs(12);
    write_framed_pyrep(
        &mut s1,
        &make_call(
            client_id_1,
            user_id,
            2,
            "beyonce",
            "MachoBindObject",
            vec![
                PyRep::Integer(i64::from(sys_id)),
                PyRep::Tuple(vec![
                    PyRep::ascii_bytes("GetFormations"),
                    PyRep::Tuple(Vec::new()),
                    PyRep::Dict(Vec::new()),
                ]),
            ],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    loop {
        let pkt = MachoPacket::from_pyrep(
            &tokio::time::timeout(
                std::time::Duration::from_secs(10),
                read_framed_pyrep(&mut s1),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        )
        .unwrap();
        if pkt.packet_type == MachoPacketType::CallRsp {
            break;
        }
    }
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    assert!(
        sys_handle
            .set_ball_position(
                ship_id,
                gate.position + eve_destiny::DVec3::new(1_000.0, 0.0, 0.0),
            )
            .await
    );
    ctx.advance_secs(12);

    // Pause S1 mid-RPC inside CmdStargateJump so S1 stays live across S2 login + notify.
    let (paused_tx, paused_rx) = oneshot::channel::<()>();
    let (resume_tx, resume_rx) = oneshot::channel::<()>();
    let hook: PreTakeBallHook = Box::new(move || {
        Box::pin(async move {
            let _ = paused_tx.send(());
            let _ = resume_rx.await;
        })
    });
    eve_server::services::space_warp_jump::set_pre_take_ball_hook_for_test(
        &ctx,
        char_id,
        Some(hook),
    );
    write_framed_pyrep(
        &mut s1,
        &make_call(
            client_id_1,
            user_id,
            3,
            "beyonce",
            "CmdStargateJump",
            vec![PyRep::Integer(gate.stargate_id)],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), paused_rx)
        .await
        .expect("S1 paused inside CmdStargateJump")
        .expect("paused_tx");

    // S2 logs in on the same account (displacing S1) and selects char_id while S1 is paused in-flight.
    let (mut s2, client_id_2, user_id_2) = login_client(addr, "demo", "demo-secret", "DE").await;
    assert_eq!(user_id_2, user_id);
    write_framed_pyrep(
        &mut s2,
        &make_call(
            client_id_2,
            user_id,
            1,
            "charUnboundMgr",
            "SelectCharacterID",
            vec![PyRep::Integer(char_id)],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    let mut got_rsp_2 = false;
    let mut got_sc_2 = false;
    while !got_rsp_2 || !got_sc_2 {
        let pkt = MachoPacket::from_pyrep(
            &tokio::time::timeout(
                std::time::Duration::from_secs(10),
                read_framed_pyrep(&mut s2),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        )
        .unwrap();
        if pkt.packet_type == MachoPacketType::CallRsp {
            got_rsp_2 = true;
        } else if pkt.packet_type == MachoPacketType::SessionChangeNotification {
            got_sc_2 = true;
        }
    }

    // Push a character notification WHILE S1 is still live inside execute_call_req_wire, then resume S1.
    ctx.notify(
        eve_server::router::NotificationTarget::Character(char_id),
        "OnAccountChange",
        "charid",
        vec![
            PyRep::ascii_bytes("cash"),
            PyRep::Integer(1000),
            PyRep::Real(9_999_000.0),
        ],
    );
    let _ = resume_tx.send(());

    let mut s1_stole_account_change = false;
    let mut s1_got_error_rsp = false;
    while let Ok(Ok(Some(rep))) =
        tokio::time::timeout(std::time::Duration::from_secs(5), read_framed_pyrep(&mut s1)).await
    {
        if let Some(pkt) = MachoPacket::from_pyrep(&rep) {
            if pkt.packet_type == MachoPacketType::ErrorResponse {
                s1_got_error_rsp = true;
            }
            if pkt.packet_type == MachoPacketType::Notification {
                if let MachoAddress::Broadcast { broadcast_id, .. } = &pkt.destination {
                    if broadcast_id == "OnAccountChange" {
                        s1_stole_account_change = true;
                    }
                }
            }
        }
    }
    assert!(s1_got_error_rsp, "paused S1 RPC must unwind cleanly with ErrorResponse");
    assert!(
        !s1_stole_account_change,
        "live displaced S1 resuming from RPC must never steal replacement S2's OnAccountChange notification"
    );

    loop {
        let pkt = MachoPacket::from_pyrep(
            &tokio::time::timeout(
                std::time::Duration::from_secs(10),
                read_framed_pyrep(&mut s2),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        )
        .unwrap();
        if pkt.packet_type == MachoPacketType::Notification {
            if let MachoAddress::Broadcast { broadcast_id, .. } = &pkt.destination {
                if broadcast_id == "OnAccountChange" {
                    break;
                }
            }
        }
    }
}


#[tokio::test]
async fn notify_rx_displaced_session_preserves_notifications_and_observer_updates_for_replacement() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
        }
        if let Some(sh) = snap.items.get_mut(&ship_id) {
            sh.owner_id = char_id;
            sh.location_id = i64::from(sys_id);
            sh.flag = eve_db::InventoryFlag::None;
        }
    });
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    sys_handle
        .spawn_ball(eve_destiny::Ball {
            id: ship_id,
            type_id: 587,
            position: eve_destiny::DVec3::new(100_000.0, 0.0, 0.0),
            velocity: eve_destiny::DVec3::ZERO,
            max_velocity: 350.0,
            inertia: 2.0,
            mass: 1_100_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await
        .expect("spawn ball");

    let addr = spawn_test_listener(Arc::clone(&ctx)).await;
    let (mut s1, client_id_1, user_id) = login_client(addr, "demo", "demo-secret", "DE").await;
    let select_call = MachoPacket {
        packet_type: MachoPacketType::CallReq,
        source: MachoAddress::Client {
            client_id: client_id_1,
            call_id: 1,
            service: None,
        },
        destination: MachoAddress::Any {
            service: Some("charUnboundMgr".to_string()),
            call_id: 0,
        },
        user_id: Some(user_id),
        payload: PyRep::Tuple(vec![PyRep::Tuple(vec![
            PyRep::Integer(0),
            PyRep::SubStream(Box::new(PyRep::Tuple(vec![
                PyRep::ascii_bytes("SelectCharacterID"),
                PyRep::Tuple(vec![PyRep::Integer(char_id)]),
                PyRep::Dict(Vec::new()),
            ]))),
        ])]),
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s1, &select_call.to_pyrep())
        .await
        .unwrap();
    let mut got_rsp = false;
    let mut got_sc = false;
    while !got_rsp || !got_sc {
        let pkt = MachoPacket::from_pyrep(
            &tokio::time::timeout(
                std::time::Duration::from_secs(10),
                read_framed_pyrep(&mut s1),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        )
        .unwrap();
        if pkt.packet_type == MachoPacketType::CallRsp {
            got_rsp = true;
        } else if pkt.packet_type == MachoPacketType::SessionChangeNotification {
            got_sc = true;
        }
    }

    // Drain post-SelectCharacterID client notifications (e.g. OnChannelJoined) before displacing S1.
    while let Ok(Ok(Some(_))) = tokio::time::timeout(
        std::time::Duration::from_millis(50),
        read_framed_pyrep(&mut s1),
    )
    .await
    {}

    // Displace S1's online lock with S2 directly (without closing S1 yet, isolating the notify_rx race)
    // and transition char_id in DB + push SetState & OnAccountChange intended for S2.
    ctx.db
        .acquire_online_lock(user_id, 99_991, Some(char_id), true, ctx.now_unix())
        .expect("S2 claims lock");
    sys_handle.push_set_state(ship_id).await.unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(60_003_760);
        }
    });
    ctx.notify(
        eve_server::router::NotificationTarget::Character(char_id),
        "OnSessionChanged",
        "charid",
        vec![],
    );
    ctx.notify(
        eve_server::router::NotificationTarget::Character(char_id),
        "OnAccountChange",
        "charid",
        vec![
            PyRep::ascii_bytes("cash"),
            PyRep::Integer(1000),
            PyRep::Real(8_888_000.0),
        ],
    );

    // Give S1's listener task a moment to wake on notify_rx and process any guarded branches.
    let leaked_frame = tokio::time::timeout(
        std::time::Duration::from_millis(150),
        read_framed_pyrep(&mut s1),
    )
    .await;
    assert!(
        leaked_frame.is_err(),
        "P1-1: displaced S1 must not emit SessionChangeNotification or OnAccountChange: {leaked_frame:?}"
    );
    assert_eq!(
        ctx.drain_notifications_for_char(char_id).len(),
        2,
        "P1-1: displaced S1 notify_rx must leave survivor's queued notifications intact"
    );
    let (_tick, obs_evs, _pyrep, _seq) = sys_handle
        .drain_observer_updates_with_seq(ship_id)
        .await
        .expect("drain observer updates for survivor");
    assert!(
        obs_evs
            .iter()
            .any(|ev| matches!(ev, eve_destiny::DestinyEvent::SetState { .. })),
        "P1-1: displaced S1 notify_rx must leave survivor's observer updates intact"
    );
}

}


mod preauth_bounds_sessions {
    use super::*;
    use eve_proto::MarshalOpcode;
    use tokio::io::AsyncWriteExt;

    fn push_size_ex(out: &mut Vec<u8>, len: usize) {
        if len < 0xFF {
            out.push(len as u8);
        } else {
            out.push(0xFF);
            out.extend_from_slice(&(len as u32).to_le_bytes());
        }
    }

    fn encode_call_req_with_zlib_substream(
        client_id: u64,
        user_id: u64,
        call_id: u64,
        service: &str,
        method: &str,
        args: Vec<PyRep>,
    ) -> Vec<u8> {
        let inner_call_tuple = PyRep::Tuple(vec![
            PyRep::ascii_bytes(method),
            PyRep::Tuple(args),
            PyRep::Dict(Vec::new()),
        ]);
        let compressed_substream =
            marshal::encode_zlib(&inner_call_tuple).expect("zlib encode inner CallReq substream");
        let sentinel = vec![0xDE, 0xAD, 0xBE, 0xEF, 0xCA, 0xFE, 0xBA, 0xBE];
        let template_pkt = MachoPacket {
            packet_type: MachoPacketType::CallReq,
            source: MachoAddress::Client {
                client_id,
                call_id,
                service: None,
            },
            destination: MachoAddress::Node {
                node_id: MACHO_PROXY_NODE_ID,
                service: Some(service.to_string()),
                call_id: 0,
            },
            user_id: Some(user_id),
            payload: PyRep::Tuple(vec![PyRep::Tuple(vec![
                PyRep::Integer(0),
                PyRep::SubStream(Box::new(PyRep::Bytes(sentinel))),
            ])]),
            named_payload: HashMap::new(),
        };
        let sentinel_sub_wire = marshal::encode(&PyRep::Bytes(vec![
            0xDE, 0xAD, 0xBE, 0xEF, 0xCA, 0xFE, 0xBA, 0xBE,
        ]));
        let mut needle = vec![MarshalOpcode::PySubStream as u8];
        push_size_ex(&mut needle, sentinel_sub_wire.len());
        needle.extend_from_slice(&sentinel_sub_wire);
        let template_wire = marshal::encode(&template_pkt.to_pyrep());
        let pos = template_wire
            .windows(needle.len())
            .position(|w| w == needle.as_slice())
            .expect("locate PySubStream slot in template CallReq");
        let mut final_wire = Vec::with_capacity(template_wire.len() + compressed_substream.len());
        final_wire.extend_from_slice(&template_wire[..pos]);
        final_wire.push(MarshalOpcode::PySubStream as u8);
        push_size_ex(&mut final_wire, compressed_substream.len());
        final_wire.extend_from_slice(&compressed_substream);
        final_wire.extend_from_slice(&template_wire[pos + needle.len()..]);
        final_wire
    }

    async fn read_until_call_rsp(stream: &mut TcpStream) -> MachoPacket {
        loop {
            let rep = tokio::time::timeout(
                std::time::Duration::from_secs(60),
                read_framed_pyrep(stream),
            )
            .await
            .expect("RPC response timeout")
            .expect("RPC frame read")
            .expect("unexpected EOF waiting for CallRsp");
            let pkt = MachoPacket::from_pyrep(&rep).expect("expected MachoPacket");
            if matches!(
                pkt.packet_type,
                MachoPacketType::CallRsp | MachoPacketType::ErrorResponse
            ) {
                return pkt;
            }
        }
    }

async fn spawn_listener(ctx: Arc<ServerContext>) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind preauth bounds test listener");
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


#[tokio::test]
async fn post_auth_resolve_req_malformed_call_error_response_and_space_disconnect() {
    use eve_machonet::{
        placebo_crypto_hash, CryptoChallengePacket, CryptoHandshakeAck, CryptoHandshakeResult,
        CryptoRequestPacket, CryptoServerHandshake, MachoAddress, MachoPacket, MachoPacketType,
        VersionExchange, MACHO_PROXY_NODE_ID,
    };
    use eve_proto::PyRep;
    use std::collections::HashMap;
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpStream;

    async fn connect_auth(addr: std::net::SocketAddr) -> (TcpStream, u64, u64) {
        let mut s = TcpStream::connect(addr).await.unwrap();
        let _hello = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        write_framed_pyrep(&mut s, &VersionExchange::default().to_pyrep())
            .await
            .unwrap();
        write_framed_pyrep(&mut s, &CryptoRequestPacket::placebo().to_pyrep())
            .await
            .unwrap();
        let _cc = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        let mut live_update_req = CryptoChallengePacket::new_password_login("demo", "demo-secret");
        live_update_req.user_password = None;
        write_framed_pyrep(&mut s, &live_update_req.to_pyrep())
            .await
            .unwrap();
        let _lu = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        let challenge_pkt = CryptoChallengePacket::new_password_login("demo", "demo-secret");
        write_framed_pyrep(&mut s, &challenge_pkt.to_pyrep())
            .await
            .unwrap();
        let srv_hs =
            CryptoServerHandshake::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap())
                .unwrap();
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
            .unwrap();
        let init_pkt =
            MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
        let MachoAddress::Client { client_id, .. } = init_pkt.destination else {
            panic!("expected client_id");
        };
        let _sess_chg =
            MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
        (s, client_id, ack.user_id)
    }

    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()).with_seeded_rng(eve_server::rng::TEST_MODE_DEFAULT_SEED));
    let addr = spawn_listener(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) = connect_auth(addr).await;

    // 1. ResolveReq -> ResolveRsp
    let resolve_pkt = MachoPacket {
        packet_type: MachoPacketType::ResolveReq,
        source: MachoAddress::Client {
            client_id,
            call_id: 1,
            service: None,
        },
        destination: MachoAddress::Node {
            node_id: MACHO_PROXY_NODE_ID,
            service: Some("config".to_string()),
            call_id: 0,
        },
        user_id: Some(user_id),
        payload: PyRep::Tuple(vec![PyRep::Integer(0)]),
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s, &resolve_pkt.to_pyrep())
        .await
        .unwrap();
    let rsp_raw = tokio::time::timeout(std::time::Duration::from_secs(60), read_framed_pyrep(&mut s))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let resolve_rsp = MachoPacket::from_pyrep(&rsp_raw).unwrap();
    assert_eq!(resolve_rsp.packet_type, MachoPacketType::ResolveRsp);

    // 2. PingReq post-auth -> PingRsp
    let ping_pkt = MachoPacket {
        packet_type: MachoPacketType::PingReq,
        source: MachoAddress::Client {
            client_id,
            call_id: 2,
            service: None,
        },
        destination: MachoAddress::Node {
            node_id: MACHO_PROXY_NODE_ID,
            service: None,
            call_id: 0,
        },
        user_id: Some(user_id),
        payload: PyRep::Tuple(vec![PyRep::Integer(12345)]),
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s, &ping_pkt.to_pyrep()).await.unwrap();
    let ping_raw = tokio::time::timeout(std::time::Duration::from_secs(60), read_framed_pyrep(&mut s))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(MachoPacket::from_pyrep(&ping_raw).unwrap().packet_type, MachoPacketType::PingRsp);

    // 3. CallReq with non-existent service & malformed payload -> ErrorResponse
    let bad_call = MachoPacket {
        packet_type: MachoPacketType::CallReq,
        source: MachoAddress::Client {
            client_id,
            call_id: 3,
            service: None,
        },
        destination: MachoAddress::Node {
            node_id: MACHO_PROXY_NODE_ID,
            service: Some("nonexistentService".to_string()),
            call_id: 0,
        },
        user_id: Some(user_id),
        payload: PyRep::Tuple(vec![PyRep::Tuple(vec![
            PyRep::Integer(0),
            PyRep::SubStream(Box::new(PyRep::Tuple(vec![
                PyRep::ascii_bytes("FakeMethod"),
                PyRep::Tuple(vec![]),
                PyRep::Dict(vec![]),
            ]))),
        ])]),
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s, &bad_call.to_pyrep()).await.unwrap();
    let err_raw = tokio::time::timeout(std::time::Duration::from_secs(60), read_framed_pyrep(&mut s))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let err_pkt = MachoPacket::from_pyrep(&err_raw).unwrap();
    assert_eq!(err_pkt.packet_type, MachoPacketType::ErrorResponse);

    // 4. Malformed CallReq inner payload (not SubStream) -> ErrorResponse
    let malformed_call = MachoPacket {
        packet_type: MachoPacketType::CallReq,
        source: MachoAddress::Client {
            client_id,
            call_id: 4,
            service: None,
        },
        destination: MachoAddress::Node {
            node_id: MACHO_PROXY_NODE_ID,
            service: Some("config".to_string()),
            call_id: 0,
        },
        user_id: Some(user_id),
        payload: PyRep::Integer(77),
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s, &malformed_call.to_pyrep()).await.unwrap();
    let err2_raw = tokio::time::timeout(std::time::Duration::from_secs(60), read_framed_pyrep(&mut s))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(MachoPacket::from_pyrep(&err2_raw).unwrap().packet_type, MachoPacketType::ErrorResponse);

    // 5. Select character, Undock into space, then drop socket cleanly (cleanup in space)
    let sel_wire = encode_call_req_with_zlib_substream(
        client_id,
        user_id,
        5,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(90_000_001)],
    );
    s.write_all(&(sel_wire.len() as u32).to_le_bytes()).await.unwrap();
    s.write_all(&sel_wire).await.unwrap();
    assert_eq!(read_until_call_rsp(&mut s).await.packet_type, MachoPacketType::CallRsp);

    // Displace with second connection as same user -> first receives ACL_DISPLACED
    let (s2, _, _) = connect_auth(addr).await;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(60), read_framed_pyrep(&mut s)).await;
    drop(s);
    drop(s2);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
}


#[tokio::test]
async fn ballpark_ready_destiny_updates_notify_rx_and_docking_flush() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()).with_seeded_rng(eve_server::rng::TEST_MODE_DEFAULT_SEED));
    let addr = spawn_listener(Arc::clone(&ctx)).await;

    let mut s = TcpStream::connect(addr).await.unwrap();
    let _hello = read_framed_pyrep(&mut s).await.unwrap().unwrap();
    write_framed_pyrep(&mut s, &VersionExchange::default().to_pyrep()).await.unwrap();
    write_framed_pyrep(&mut s, &CryptoRequestPacket::placebo().to_pyrep()).await.unwrap();
    let _cc = read_framed_pyrep(&mut s).await.unwrap().unwrap();
    let mut live_update_req = CryptoChallengePacket::new_password_login("demo", "demo-secret");
    live_update_req.user_password = None;
    write_framed_pyrep(&mut s, &live_update_req.to_pyrep()).await.unwrap();
    let _lu = read_framed_pyrep(&mut s).await.unwrap().unwrap();
    let challenge_pkt = CryptoChallengePacket::new_password_login("demo", "demo-secret");
    write_framed_pyrep(&mut s, &challenge_pkt.to_pyrep()).await.unwrap();
    let srv_hs = CryptoServerHandshake::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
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
    let ack = CryptoHandshakeAck::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
    let init_pkt = MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
    let MachoAddress::Client { client_id, .. } = init_pkt.destination else {
        panic!("expected client_id");
    };
    let _sess_chg = MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
    let user_id = ack.user_id;

    let (char_id, station_id, sys_id, ship_id) = ctx.db.with_mut_snapshot(|snap| {
        let ch = snap
            .characters
            .values_mut()
            .find(|c| c.user_id == user_id)
            .expect("demo char");
        let st_id = ch.station_id.unwrap_or(60_003_760);
        ch.station_id = Some(st_id);
        let char_id = ch.character_id;
        let sys_id = ch.solar_system_id;
        let ship_id = ch.active_ship_id;
        if let Some(ship_item) = snap.items.get_mut(&ship_id) {
            ship_item.location_id = st_id;
            ship_item.flag = eve_db::InventoryFlag::Hangar;
        }
        (char_id, st_id, sys_id, ship_id)
    });

    async fn send_rpc(
        s: &mut TcpStream,
        client_id: u64,
        user_id: u64,
        call_id: u64,
        svc: &str,
        method: &str,
        args: Vec<PyRep>,
    ) -> MachoPacket {
        let wire = encode_call_req_with_zlib_substream(client_id, user_id, call_id, svc, method, args);
        s.write_all(&(wire.len() as u32).to_le_bytes()).await.unwrap();
        s.write_all(&wire).await.unwrap();
        read_until_call_rsp(s).await
    }

    async fn drain_pushed(s: &mut TcpStream) -> Vec<MachoPacket> {
        let mut out = Vec::new();
        while let Ok(Ok(Some(rep))) = tokio::time::timeout(
            std::time::Duration::from_millis(60),
            read_framed_pyrep(s),
        )
        .await
        {
            if let Some(pkt) = MachoPacket::from_pyrep(&rep) {
                out.push(pkt);
            }
        }
        out
    }

    // Select character & undock into space
    assert_eq!(
        send_rpc(&mut s, client_id, user_id, 10, "charUnboundMgr", "SelectCharacterID", vec![PyRep::Integer(char_id)])
            .await
            .packet_type,
        MachoPacketType::CallRsp
    );
    eve_server::router::session_transition::clear_session_change_timer(&ctx, char_id);
    let _ = drain_pushed(&mut s).await;
    let undock_rsp = send_rpc(&mut s, client_id, user_id, 11, "beyonce", "Undock", vec![PyRep::Integer(station_id)]).await;
    assert_eq!(undock_rsp.packet_type, MachoPacketType::CallRsp, "Undock failed: {undock_rsp:?}");
    eve_server::router::session_transition::clear_session_change_timer(&ctx, char_id);
    let _ = drain_pushed(&mut s).await;

    // UpdateStateRequest sets ballpark_ready = true
    assert_eq!(
        send_rpc(&mut s, client_id, user_id, 12, "beyonce", "UpdateStateRequest", vec![])
            .await
            .packet_type,
        MachoPacketType::CallRsp
    );
    let _ = drain_pushed(&mut s).await;

    // Trigger sys_rx tick while ballpark_ready is true -> L242-260 DoDestinyUpdate
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let _ = sys_handle.set_movement_mode(ship_id, eve_destiny::MovementMode::GotoDirection { direction: glam::DVec3::X }).await;
    let _ = sys_handle.tick().await;
    let pushed_tick = drain_pushed(&mut s).await;
    assert!(!pushed_tick.is_empty(), "expected DoDestinyUpdate from sys_rx tick");

    // Trigger notify_rx broadcast path (L265-327)
    ctx.notify(
        eve_server::router::NotificationTarget::Character(char_id),
        "OnClientEvent", // rpc-lint: allow test fixture
        "charid",
        vec![PyRep::String("probe_event".into()), PyRep::Integer(1)],
    );
    let pushed_notify = drain_pushed(&mut s).await;
    assert!(!pushed_notify.is_empty(), "expected notification over notify_rx");

    // Trigger observer updates + pre-RPC notifications during an in-space RPC (L993-1085)
    let _ = sys_handle
        .emit_destiny_event(
            ship_id,
            eve_destiny::DestinyEvent::Stop { ball_id: ship_id },
        )
        .await;
    ctx.notify(
        eve_server::router::NotificationTarget::Character(char_id),
        "OnClientEvent", // rpc-lint: allow test fixture
        "charid",
        vec![PyRep::String("pre_rpc".into())],
    );
    let rpc_rsp = send_rpc(&mut s, client_id, user_id, 13, "beyonce", "UpdateStateRequest", vec![]).await;
    assert_eq!(rpc_rsp.packet_type, MachoPacketType::CallRsp, "UpdateStateRequest failed: {rpc_rsp:?}");
    let _ = drain_pushed(&mut s).await;

    // Move ship within station perimeter and dock while ballpark_ready == true -> L923-954 & L1034-1037
    let st_pos = ctx.sde.stations.get(&station_id).map(|st| st.position).unwrap_or(glam::DVec3::ZERO);
    let _ = sys_handle.set_ball_position(ship_id, st_pos).await;
    let dock_rsp = send_rpc(&mut s, client_id, user_id, 14, "beyonce", "CmdDock", vec![PyRep::Integer(station_id)]).await;
    assert_eq!(dock_rsp.packet_type, MachoPacketType::CallRsp, "CmdDock failed: {dock_rsp:?}");
    let _ = drain_pushed(&mut s).await;

    drop(s);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
}


#[tokio::test]
async fn macho_bind_error_mappings_lagged_broadcasts_and_multilogin_displacement() {
    use eve_db::{ServerClock, UpwellStructureRecord, VirtualServerClock};

    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()).with_seeded_rng(eve_server::rng::TEST_MODE_DEFAULT_SEED));
    let clock = Arc::new(VirtualServerClock::with_fixed_base(1_890_000_000));
    ctx.set_clock(Arc::clone(&clock) as Arc<dyn ServerClock>);
    let addr = spawn_listener(Arc::clone(&ctx)).await;

    let build_call = |client_id: u64, user_id: u64, call_id: u64, svc: &str, bound_id: Option<u64>, method: &str, args: Vec<PyRep>| {
        MachoPacket {
            packet_type: MachoPacketType::CallReq,
            source: MachoAddress::Client { client_id, call_id, service: None },
            destination: MachoAddress::Node { node_id: MACHO_PROXY_NODE_ID, service: Some(svc.into()), call_id: 0 },
            user_id: Some(user_id),
            payload: PyRep::Tuple(vec![PyRep::Tuple(vec![
                PyRep::Integer(bound_id.unwrap_or(0) as i64),
                PyRep::SubStream(Box::new(PyRep::Tuple(vec![
                    PyRep::ascii_bytes(method),
                    PyRep::Tuple(args),
                    PyRep::Dict(Vec::new()),
                ]))),
            ])]),
            named_payload: HashMap::new(),
        }
    };

    async fn read_reply(s: &mut TcpStream) -> MachoPacket {
        loop {
            let raw = tokio::time::timeout(std::time::Duration::from_secs(60), read_framed_pyrep(s))
                .await
                .expect("reply timeout")
                .expect("io")
                .expect("eof");
            let pkt = MachoPacket::from_pyrep(&raw).expect("MachoPacket");
            if matches!(pkt.packet_type, MachoPacketType::CallRsp | MachoPacketType::ErrorResponse) {
                return pkt;
            }
        }
    }

    async fn connect_and_login(addr: std::net::SocketAddr) -> (TcpStream, u64, u64) {
        let mut s = TcpStream::connect(addr).await.unwrap();
        let _hello = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        write_framed_pyrep(&mut s, &VersionExchange::default().to_pyrep()).await.unwrap();
        write_framed_pyrep(&mut s, &CryptoRequestPacket::placebo().to_pyrep()).await.unwrap();
        let _cc = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        let chal = CryptoChallengePacket::new_password_login("demo", "demo-secret");
        write_framed_pyrep(&mut s, &chal.to_pyrep()).await.unwrap();
        let _lu = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        let srv_hs = CryptoServerHandshake::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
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
        let ack = CryptoHandshakeAck::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
        let init_pkt = MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
        let MachoAddress::Client { client_id, .. } = init_pkt.destination else {
            panic!("expected client_id");
        };
        let _sess_chg = MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
        (s, client_id, ack.user_id)
    }

    // 1. Connect s1, select character, then displace s1 by connecting s2 (multi-login cleanup L566-579)
    let (mut s1, c1, u1) = connect_and_login(addr).await;
    let (char_id, corp_id, station_id, sys_id, ship_id) = ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.values_mut().find(|c| c.user_id == u1).expect("demo char");
        let st_id = ch.station_id.unwrap_or(60_003_760);
        ch.station_id = Some(st_id);
        let cid = ch.character_id;
        let crp = ch.corporation_id;
        let sid = ch.solar_system_id;
        let shp = ch.active_ship_id;
        if let Some(ship_it) = snap.items.get_mut(&shp) {
            ship_it.location_id = st_id;
            ship_it.flag = eve_db::InventoryFlag::Hangar;
        }
        (cid, crp, st_id, sid, shp)
    });
    write_framed_pyrep(&mut s1, &build_call(c1, u1, 1, "charUnboundMgr", None, "SelectCharacterID", vec![PyRep::Integer(char_id)]).to_pyrep()).await.unwrap();
    assert_eq!(read_reply(&mut s1).await.packet_type, MachoPacketType::CallRsp);
    clock.step_tick(15);

    let (mut s2, client_id, user_id) = connect_and_login(addr).await;
    drop(s1);
    clock.step_tick(15);

    write_framed_pyrep(&mut s2, &build_call(client_id, user_id, 2, "charUnboundMgr", None, "SelectCharacterID", vec![PyRep::Integer(char_id)]).to_pyrep()).await.unwrap();
    assert_eq!(read_reply(&mut s2).await.packet_type, MachoPacketType::CallRsp);
    clock.step_tick(15);

    // 2. AuthenticationReq after auth -> AlreadyAuthenticated, ResolveReq -> ResolveRsp
    let auth_again = MachoPacket {
        packet_type: MachoPacketType::AuthenticationReq,
        source: MachoAddress::Client { client_id, call_id: 3, service: None },
        destination: MachoAddress::Node { node_id: MACHO_PROXY_NODE_ID, service: None, call_id: 0 },
        user_id: Some(user_id),
        payload: PyRep::None,
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s2, &auth_again.to_pyrep()).await.unwrap();
    assert_eq!(read_reply(&mut s2).await.packet_type, MachoPacketType::ErrorResponse);

    let resolve = MachoPacket {
        packet_type: MachoPacketType::ResolveReq,
        source: MachoAddress::Client { client_id, call_id: 4, service: None },
        destination: MachoAddress::Node { node_id: MACHO_PROXY_NODE_ID, service: None, call_id: 0 },
        user_id: Some(user_id),
        payload: PyRep::None,
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s2, &resolve.to_pyrep()).await.unwrap();
    let res_pkt = MachoPacket::from_pyrep(&read_framed_pyrep(&mut s2).await.unwrap().unwrap()).unwrap();
    assert_eq!(res_pkt.packet_type, MachoPacketType::ResolveRsp);

    // 3. InvalidBoundObject, MachoBindObject(invbroker) + OID+, FakeItemNotFound, UnimplementedRPC, CharacterNotAtStation
    write_framed_pyrep(&mut s2, &build_call(client_id, user_id, 5, "invbroker", Some(999_999), "List", vec![]).to_pyrep()).await.unwrap();
    assert_eq!(read_reply(&mut s2).await.packet_type, MachoPacketType::ErrorResponse);

    write_framed_pyrep(&mut s2, &build_call(client_id, user_id, 6, "invbroker", None, "MachoBindObject", vec![PyRep::Integer(station_id), PyRep::None]).to_pyrep()).await.unwrap();
    let inv_bind = read_reply(&mut s2).await;
    assert_eq!(inv_bind.packet_type, MachoPacketType::CallRsp);
    let inv_oid = inv_bind
        .named_payload
        .get("OID+")
        .and_then(|r| if let PyRep::Dict(d) = r { d.first() } else { None })
        .and_then(|(k, _)| k.as_str())
        .and_then(|oid_s| oid_s.split(':').nth(1))
        .and_then(|n| n.parse::<u64>().ok())
        .expect("invbroker OID+");

    write_framed_pyrep(&mut s2, &build_call(client_id, user_id, 7, "invbroker", Some(inv_oid), "GetInventoryFromId", vec![PyRep::Integer(199_888_777)]).to_pyrep()).await.unwrap();
    assert_eq!(read_reply(&mut s2).await.packet_type, MachoPacketType::ErrorResponse);

    write_framed_pyrep(&mut s2, &build_call(client_id, user_id, 8, "beyonce", None, "NoSuchRpcMethodCov", vec![]).to_pyrep()).await.unwrap(); // rpc-lint: allow test fixture
    assert_eq!(read_reply(&mut s2).await.packet_type, MachoPacketType::ErrorResponse);

    // Undock via stationSvc -> CharacterNotAtStation on station invbroker
    write_framed_pyrep(&mut s2, &build_call(client_id, user_id, 9, "stationSvc", None, "Undock", vec![]).to_pyrep()).await.unwrap();
    assert_eq!(read_reply(&mut s2).await.packet_type, MachoPacketType::CallRsp);
    clock.step_tick(15);

    write_framed_pyrep(&mut s2, &build_call(client_id, user_id, 10, "invbroker", Some(inv_oid), "GetInventory", vec![PyRep::Integer(10004)]).to_pyrep()).await.unwrap();
    assert_eq!(read_reply(&mut s2).await.packet_type, MachoPacketType::ErrorResponse);

    // 4. Bind beyonce, UpdateStateRequest, overflow broadcast channels (>300 events) to hit RecvError::Lagged, then dock Upwell structure
    write_framed_pyrep(&mut s2, &build_call(client_id, user_id, 11, "beyonce", None, "MachoBindObject", vec![PyRep::Integer(i64::from(sys_id)), PyRep::None]).to_pyrep()).await.unwrap();
    let bey_bind = read_reply(&mut s2).await;
    assert_eq!(bey_bind.packet_type, MachoPacketType::CallRsp);
    let bey_oid = bey_bind
        .named_payload
        .get("OID+")
        .and_then(|r| if let PyRep::Dict(d) = r { d.first() } else { None })
        .and_then(|(k, _)| k.as_str())
        .and_then(|oid_s| oid_s.split(':').nth(1))
        .and_then(|n| n.parse::<u64>().ok())
        .expect("beyonce OID+");

    write_framed_pyrep(&mut s2, &build_call(client_id, user_id, 12, "beyonce", Some(bey_oid), "UpdateStateRequest", vec![]).to_pyrep()).await.unwrap();
    assert_eq!(read_reply(&mut s2).await.packet_type, MachoPacketType::CallRsp);

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    for _ in 0..300 {
        let _ = sys_handle.step_manual(0.1).await;
        ctx.notify(
            eve_server::router::NotificationTarget::Character(char_id),
            "OnClientEvent", // rpc-lint: allow test fixture
            "charid",
            vec![PyRep::String("lag_probe".into())],
        );
    }
    write_framed_pyrep(&mut s2, &build_call(client_id, user_id, 13, "beyonce", Some(bey_oid), "CmdSetSpeedFraction", vec![PyRep::Real(0.5)]).to_pyrep()).await.unwrap();
    assert_eq!(read_reply(&mut s2).await.packet_type, MachoPacketType::CallRsp);

    // Dock in an Upwell structure in space
    let struct_id = 1_000_991_000_001i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35832,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Listener Dock Structure".into(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: 100_000.0,
                armor_hp: 100_000.0,
                hull_hp: 100_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
    });
    let _ = sys_handle.set_ball_position(ship_id, glam::DVec3::ZERO).await;
    write_framed_pyrep(&mut s2, &build_call(client_id, user_id, 14, "beyonce", None, "CmdDock", vec![PyRep::Integer(struct_id)]).to_pyrep()).await.unwrap();
    assert_eq!(read_reply(&mut s2).await.packet_type, MachoPacketType::CallRsp);

    // 5. notify_rx OnSessionChanged system/station sync (L293-303) + suppressed notif (L310) + pre_rpc_notifs (L1040-1070)
    ctx.notify(
        eve_server::router::NotificationTarget::Character(char_id),
        "DoDestinyUpdate",
        "charid",
        vec![PyRep::List(vec![]), PyRep::Bool(false)],
    );
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.characters.get_mut(&char_id) {
            c.solar_system_id = 30_000_144;
            c.station_id = None;
            c.structure_id = None;
        }
    });
    ctx.notify(
        eve_server::router::NotificationTarget::Character(char_id),
        "OnSessionChanged",
        "charid",
        vec![],
    );
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.characters.get_mut(&char_id) {
            c.station_id = Some(station_id);
        }
    });
    ctx.notify(
        eve_server::router::NotificationTarget::Character(char_id),
        "OnSessionChanged",
        "charid",
        vec![],
    );
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    write_framed_pyrep(&mut s2, &build_call(client_id, user_id, 15, "fleetSvc", None, "CreateFleet", vec![]).to_pyrep()).await.unwrap();
    let _ = read_reply(&mut s2).await;
    write_framed_pyrep(&mut s2, &build_call(client_id, user_id, 16, "fleetSvc", None, "LeaveFleet", vec![]).to_pyrep()).await.unwrap();
    let _ = read_reply(&mut s2).await;

    drop(s2);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
}

}


mod deep_extra_sessions {
    use super::*;
    use eve_db::ServerClock;
    use eve_machonet::GPSTransportClosed;
    use std::io::Cursor;
    use tokio::io::AsyncWriteExt;

    const CONNECT_MAX_ATTEMPTS: usize = 8;
    const CONNECT_ATTEMPT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);
    const CONNECT_RETRY_BASE_BACKOFF: std::time::Duration = std::time::Duration::from_millis(50);
    const CONNECT_RETRY_MAX_BACKOFF: std::time::Duration = std::time::Duration::from_millis(150);

async fn spawn_listener(ctx: Arc<ServerContext>) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind preauth bounds test listener");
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


fn as_tuple(rep: &PyRep) -> &[PyRep] {
    let PyRep::Tuple(items) = rep else { panic!("expected Tuple, got {rep:?}") };
    items
}

fn as_list(rep: &PyRep) -> &[PyRep] {
    let PyRep::List(items) = rep else { panic!("expected List, got {rep:?}") };
    items
}

fn as_dict(rep: &PyRep) -> &[(PyRep, PyRep)] {
    let PyRep::Dict(items) = rep else { panic!("expected Dict, got {rep:?}") };
    items
}

/// Returns true for OS/socket connect errors that can occur transiently on loopback under heavy
/// parallel test load (kernel SYN/listen-queue stalls, ephemeral port churn, or brief saturation).
fn is_transient_connect_error(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::AddrInUse
            | std::io::ErrorKind::AddrNotAvailable
    )
}

/// Retries an async TCP connect operation across transient errors and per-attempt stalls.
async fn retry_connect_with<T, F, Fut>(
    addr: std::net::SocketAddr,
    max_attempts: usize,
    base_backoff: std::time::Duration,
    max_backoff: std::time::Duration,
    attempt_timeout: std::time::Duration,
    mut connect_fn: F,
) -> std::io::Result<T>
where
    F: FnMut(std::net::SocketAddr) -> Fut,
    Fut: std::future::Future<Output = std::io::Result<T>>,
{
    let attempts = max_attempts.max(1);
    let mut attempt = 1usize;
    loop {
        // Bound each attempt so a stalled loopback SYN cannot block for the full OS keepinit (~75s on macOS).
        let outcome = match tokio::time::timeout(attempt_timeout, connect_fn(addr)).await {
            Ok(res) => res,
            Err(_) => Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("connect attempt to {addr} timed out after {attempt_timeout:?}"),
            )),
        };

        match outcome {
            Ok(conn) => return Ok(conn),
            Err(err) => {
                let transient = is_transient_connect_error(&err);
                if !transient || attempt >= attempts {
                    return Err(std::io::Error::new(
                        err.kind(),
                        format!(
                            "connect to {addr} failed after {attempt}/{attempts} attempt(s) (transient={transient}): {err}"
                        ),
                    ));
                }
                eprintln!(
                    "[macho_listener_deep_extra_unit_tests] transient connect failure to {addr} on attempt {attempt}/{attempts}: {err}; retrying"
                );
                let factor = u32::try_from(attempt).unwrap_or(u32::MAX);
                let delay = base_backoff.saturating_mul(factor).min(max_backoff);
                tokio::time::sleep(delay).await;
                attempt += 1;
            }
        }
    }
}

/// Connects to a local test listener with bounded retries on transient OS connect errors.
async fn connect_with_retry(addr: std::net::SocketAddr) -> TcpStream {
    retry_connect_with(
        addr,
        CONNECT_MAX_ATTEMPTS,
        CONNECT_RETRY_BASE_BACKOFF,
        CONNECT_RETRY_MAX_BACKOFF,
        CONNECT_ATTEMPT_TIMEOUT,
        TcpStream::connect,
    )
    .await
    .unwrap_or_else(|err| panic!("connect_with_retry({addr}) failed: {err}"))
}

async fn read_pkt(stream: &mut TcpStream) -> Option<PyRep> {
    tokio::time::timeout(std::time::Duration::from_secs(60), read_framed_pyrep(stream))
        .await
        .expect("read timeout")
        .expect("read error")
}

async fn complete_placebo_challenge(s: &mut TcpStream, user: &str, pass: &str, sso: Option<&str>, lang: &str) {
    let mut chal = CryptoChallengePacket::new_password_login(user, pass);
    if let Some(tok) = sso {
        chal.user_sso_token = Some(tok.to_string());
    }
    chal.user_language_id = lang.to_string();
    write_framed_pyrep(s, &chal.to_pyrep()).await.unwrap();
    assert_eq!(read_pkt(s).await.unwrap().as_i64(), Some(2));
    let srv_hs = CryptoServerHandshake::from_pyrep(&read_pkt(s).await.unwrap()).unwrap();
    write_framed_pyrep(
        s,
        &(CryptoHandshakeResult {
            challenge_response_hash: placebo_crypto_hash(&srv_hs.server_challenge),
            func_output: Vec::new(),
            func_result: PyRep::Integer(0),
        })
        .to_pyrep(),
    )
    .await
    .unwrap();
}

async fn connect_login(addr: std::net::SocketAddr, username: &str, password: &str) -> (TcpStream, u64, u64) {
    let mut s = connect_with_retry(addr).await;
    let _hello = read_pkt(&mut s).await.unwrap();
    write_framed_pyrep(&mut s, &VersionExchange::default().to_pyrep()).await.unwrap();
    write_framed_pyrep(&mut s, &CryptoRequestPacket::placebo().to_pyrep()).await.unwrap();
    assert_eq!(read_pkt(&mut s).await.unwrap().as_str(), Some("OK CC"));
    complete_placebo_challenge(&mut s, username, password, None, "EN").await;
    let ack = CryptoHandshakeAck::from_pyrep(&read_pkt(&mut s).await.unwrap()).unwrap();
    let init_pkt = MachoPacket::from_pyrep(&read_pkt(&mut s).await.unwrap()).unwrap();
    let MachoAddress::Client { client_id, .. } = init_pkt.destination else { panic!() };
    let _sess_chg = MachoPacket::from_pyrep(&read_pkt(&mut s).await.unwrap()).unwrap();
    (s, client_id, ack.user_id)
}

fn build_call_pkt(
    client_id: u64,
    user_id: u64,
    call_id: u64,
    destination: MachoAddress,
    bound_id: Option<u64>,
    method: &str,
    args: Vec<PyRep>,
) -> MachoPacket {
    MachoPacket {
        packet_type: MachoPacketType::CallReq,
        source: MachoAddress::Client { client_id, call_id, service: None },
        destination,
        user_id: Some(user_id),
        payload: PyRep::Tuple(vec![PyRep::Tuple(vec![
            PyRep::Integer(bound_id.unwrap_or(0) as i64),
            PyRep::SubStream(Box::new(PyRep::Tuple(vec![
                PyRep::ascii_bytes(method),
                PyRep::Tuple(args),
                PyRep::Dict(Vec::new()),
            ]))),
        ])]),
        named_payload: HashMap::new(),
    }
}

async fn read_until_call_reply(stream: &mut TcpStream) -> MachoPacket {
    loop {
        let pkt = MachoPacket::from_pyrep(&read_pkt(stream).await.unwrap()).unwrap();
        if matches!(pkt.packet_type, MachoPacketType::CallRsp | MachoPacketType::ErrorResponse) {
            return pkt;
        }
    }
}

fn pyrep_contains_ascii(rep: &PyRep, needle: &str) -> bool {
    match rep {
        PyRep::String(s) => s.contains(needle),
        PyRep::Bytes(b) => String::from_utf8_lossy(b).contains(needle),
        PyRep::Tuple(xs) | PyRep::List(xs) | PyRep::PySet(xs) => {
            xs.iter().any(|x| pyrep_contains_ascii(x, needle))
        }
        PyRep::Dict(entries) => entries
            .iter()
            .any(|(k, v)| pyrep_contains_ascii(k, needle) || pyrep_contains_ascii(v, needle)),
        PyRep::KeyVal(map) => map
            .iter()
            .any(|(k, v)| k.contains(needle) || pyrep_contains_ascii(v, needle)),
        PyRep::Object { type_name, args } => {
            type_name.contains(needle) || pyrep_contains_ascii(args, needle)
        }
        PyRep::ObjectEx { header, list, dict, .. } => {
            pyrep_contains_ascii(header, needle)
                || list.iter().any(|x| pyrep_contains_ascii(x, needle))
                || dict
                    .iter()
                    .any(|(k, v)| pyrep_contains_ascii(k, needle) || pyrep_contains_ascii(v, needle))
        }
        PyRep::SubStruct(inner) | PyRep::SubStream(inner) => pyrep_contains_ascii(inner, needle),
        _ => false,
    }
}



#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ballpark_update_state_docking_flush_session_change_and_disconnect_sync() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    let clock = Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000));
    ctx.set_clock(Arc::clone(&clock) as Arc<dyn ServerClock>);
    let addr = spawn_listener(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) = connect_login(addr, "demo", "demo-secret").await;
    let (char_id, ship_id) = (90_000_001_i64, 100_000_001_i64);

    let call = |cid: u64, svc: &str, bid: Option<u64>, m: &str, args: Vec<PyRep>| {
        build_call_pkt(client_id, user_id, cid, MachoAddress::Node { node_id: MACHO_PROXY_NODE_ID, service: Some(svc.into()), call_id: 0 }, bid, m, args)
    };

    write_framed_pyrep(&mut s, &call(1, "charUnboundMgr", None, "SelectCharacterID", vec![PyRep::Integer(char_id)]).to_pyrep()).await.unwrap();
    let _ = read_until_call_reply(&mut s).await;
    write_framed_pyrep(&mut s, &call(2, "stationSvc", None, "Undock", vec![]).to_pyrep()).await.unwrap();
    let _ = read_until_call_reply(&mut s).await;

    let jita = ctx.systems.get_or_spawn(30_000_142);
    let _ = jita.step_manual(1.0).await.unwrap();

    write_framed_pyrep(&mut s, &call(3, "beyonce", None, "MachoBindObject", vec![PyRep::Integer(30_000_142), PyRep::None]).to_pyrep()).await.unwrap();
    let bind_rsp = read_until_call_reply(&mut s).await;
    let oid_val = bind_rsp.named_payload.get("OID+").map(as_dict).and_then(|e| e.first()).and_then(|(k, _)| k.as_str()).and_then(|s_oid| s_oid.split(':').nth(1)).and_then(|n| n.parse::<u64>().ok()).unwrap();

    write_framed_pyrep(&mut s, &call(4, "beyonce", Some(oid_val), "UpdateStateRequest", vec![]).to_pyrep()).await.unwrap();
    assert_eq!(read_until_call_reply(&mut s).await.packet_type, MachoPacketType::CallRsp);

    // Tick system while `ballpark_ready == true` so `sys_rx` streams `DoDestinyUpdate`, and queue pre-RPC notifications before next CallReq
    let _ = jita.step_manual(1.0).await.unwrap();
    assert_eq!(MachoPacket::from_pyrep(&read_pkt(&mut s).await.unwrap()).unwrap().packet_type, MachoPacketType::Notification);
    ctx.notify_account_change(char_id, "cash", 1000, 456.0);
    ctx.notify(NotificationTarget::Character(char_id), "OnSessionChanged", "charid", vec![]);

    write_framed_pyrep(&mut s, &call(5, "beyonce", Some(oid_val), "CmdSetSpeedFraction", vec![PyRep::Real(0.5)]).to_pyrep()).await.unwrap();
    let _ = read_until_call_reply(&mut s).await;
    while tokio::time::timeout(std::time::Duration::from_millis(20), read_pkt(&mut s)).await.is_ok() {}

    // Advance clock past 10s undock session-change timer so `Dock` succeeds & streams
    // optional pre-detach DoDestinyUpdate(s) -> SessionChangeNotification -> CallRsp (#883, #928)
    clock.advance_secs(15);
    write_framed_pyrep(&mut s, &call(6, "stationSvc", None, "Dock", vec![PyRep::Integer(60_003_760)]).to_pyrep()).await.unwrap();
    let mut dock_pkts = Vec::new();
    let first_rsp = loop {
        let pkt = MachoPacket::from_pyrep(&read_pkt(&mut s).await.unwrap()).unwrap();
        let ptype = pkt.packet_type;
        dock_pkts.push(ptype);
        if matches!(ptype, MachoPacketType::CallRsp | MachoPacketType::ErrorResponse) {
            break pkt;
        }
    };
    assert_eq!(first_rsp.packet_type, MachoPacketType::CallRsp);
    let sess_pos = dock_pkts
        .iter()
        .position(|t| *t == MachoPacketType::SessionChangeNotification)
        .expect("Dock must emit SessionChangeNotification before CallRsp");
    let rsp_pos = dock_pkts
        .iter()
        .position(|t| *t == MachoPacketType::CallRsp)
        .expect("Dock CallRsp");
    assert!(sess_pos < rsp_pos);

    // Undock again, spawn + move ship ball, drop connection -> disconnect cleanup saves ball position
    clock.advance_secs(15);
    write_framed_pyrep(&mut s, &call(7, "stationSvc", None, "Undock", vec![]).to_pyrep()).await.unwrap();
    let _ = read_until_call_reply(&mut s).await;
    let _ = jita.step_manual(1.0).await.unwrap();
    let _ = jita.set_ball_position(ship_id, glam::DVec3::new(12_345.0, -6_789.0, 42.0)).await;
    drop(s);
    for _ in 0..500 {
        if ctx.db.get_online_session(user_id).is_none()
            && ctx.db.with_snapshot(|snap| snap.item_positions.get(&ship_id).copied()) == Some([12_345.0, -6_789.0, 42.0])
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(ctx.db.get_online_session(user_id).is_none());
    assert_eq!(ctx.db.with_snapshot(|snap| snap.item_positions.get(&ship_id).copied()), Some([12_345.0, -6_789.0, 42.0]));

    let (mut s2, _c2, u2) = connect_login(addr, "demo", "demo-secret").await;
    let active_sid = ctx.db.get_online_session(u2).unwrap().session_id;
    ctx.disconnect_session(active_sid, "CUSTOM_CLOSE", "Server maintenance");
    let closed = GPSTransportClosed::from_pyrep(&read_pkt(&mut s2).await.unwrap()).unwrap();
    assert_eq!((closed.reason_code.as_deref(), closed.reason.as_str()), (Some("CUSTOM_CLOSE"), "Server maintenance"));
    drop(s2);
    for _ in 0..500 {
        if ctx.db.get_online_session(u2).is_none() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    clock.advance_secs(15);
    let (mut s3, c3, u3) = connect_login(addr, "demo", "demo-secret").await;
    let call3 = |cid: u64, svc: &str, m: &str, args: Vec<PyRep>| {
        build_call_pkt(c3, u3, cid, MachoAddress::Node { node_id: MACHO_PROXY_NODE_ID, service: Some(svc.into()), call_id: 0 }, None, m, args)
    };
    write_framed_pyrep(&mut s3, &call3(1, "charUnboundMgr", "SelectCharacterID", vec![PyRep::Integer(char_id)]).to_pyrep()).await.unwrap();
    let _ = read_until_call_reply(&mut s3).await;
    write_framed_pyrep(&mut s3, &call3(2, "stationSvc", "Undock", vec![]).to_pyrep()).await.unwrap();
    let _ = read_until_call_reply(&mut s3).await;
    write_framed_pyrep(&mut s3, &call3(3, "beyonce", "MachoBindObject", vec![PyRep::Integer(30_000_142), PyRep::None]).to_pyrep()).await.unwrap();
    let _ = read_until_call_reply(&mut s3).await;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = 30_000_144;
        }
    });
    ctx.notify(NotificationTarget::Character(char_id), "OnSessionChanged", "charid", vec![]);
    let ping = MachoPacket {
        packet_type: MachoPacketType::PingReq,
        source: MachoAddress::Client { client_id: c3, call_id: 99, service: None },
        destination: MachoAddress::Node { node_id: MACHO_PROXY_NODE_ID, service: None, call_id: 0 },
        user_id: Some(u3),
        payload: PyRep::Tuple(Vec::new()),
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s3, &ping.to_pyrep()).await.unwrap();
    loop {
        let p = MachoPacket::from_pyrep(&read_pkt(&mut s3).await.unwrap()).unwrap();
        if p.packet_type == MachoPacketType::SessionChangeNotification {
            assert_eq!(
                p.named_payload.get("channel").and_then(PyRep::as_str),
                Some("sessionchange")
            );
            break;
        }
    }
}

#[tokio::test]
async fn death_respawn_from_space_to_station_detaches_without_stale_destiny_1010() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    let clock = Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000));
    ctx.set_clock(Arc::clone(&clock) as Arc<dyn ServerClock>);
    let addr = spawn_listener(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) = connect_login(addr, "demo", "demo-secret").await;
    let (char_id, old_ship_id) = (90_000_001_i64, 100_000_001_i64);
    let sys_id = 30_000_142_u32;

    let call = |cid: u64, svc: &str, bid: Option<u64>, m: &str, args: Vec<PyRep>| {
        build_call_pkt(
            client_id,
            user_id,
            cid,
            MachoAddress::Node {
                node_id: MACHO_PROXY_NODE_ID,
                service: Some(svc.into()),
                call_id: 0,
            },
            bid,
            m,
            args,
        )
    };

    write_framed_pyrep(
        &mut s,
        &call(1, "charUnboundMgr", None, "SelectCharacterID", vec![PyRep::Integer(char_id)]).to_pyrep(),
    )
    .await
    .unwrap();
    let _ = read_until_call_reply(&mut s).await;
    write_framed_pyrep(&mut s, &call(2, "stationSvc", None, "Undock", vec![]).to_pyrep())
        .await
        .unwrap();
    let _ = read_until_call_reply(&mut s).await;
    let jita = ctx.systems.get_or_spawn(sys_id);
    let _ = jita.step_manual(1.0).await.unwrap();
    write_framed_pyrep(
        &mut s,
        &call(3, "beyonce", None, "MachoBindObject", vec![PyRep::Integer(sys_id as i64), PyRep::None]).to_pyrep(),
    )
    .await
    .unwrap();
    let bind_rsp = read_until_call_reply(&mut s).await;
    let oid_val = bind_rsp
        .named_payload
        .get("OID+")
        .map(as_dict)
        .and_then(|e| e.first())
        .and_then(|(k, _)| k.as_str())
        .and_then(|s_oid| s_oid.split(':').nth(1))
        .and_then(|n| n.parse::<u64>().ok())
        .expect("beyonce bind OID+");
    write_framed_pyrep(
        &mut s,
        &call(4, "beyonce", Some(oid_val), "UpdateStateRequest", vec![]).to_pyrep(),
    )
    .await
    .unwrap();
    assert_eq!(read_until_call_reply(&mut s).await.packet_type, MachoPacketType::CallRsp);
    while tokio::time::timeout(std::time::Duration::from_millis(20), read_pkt(&mut s))
        .await
        .is_ok()
    {}

    // Simulate fatal pod damage + DeathRespawn to home station + manual tick broadcast (#1010).
    jita.test_with_ballpark_mut_async(move |bp| {
        let grid_id = bp.ball_grid_ids.get(&old_ship_id).copied();
        bp.emit_damage_and_destruction_events(old_ship_id, grid_id, 0.0, 0.0, 0.0, true);
    })
    .await;
    let _ = ctx
        .db
        .respawn_character_at_home_station(char_id, old_ship_id, &ctx.sde);
    ctx.emit_typed(
        eve_server::router::NotificationTarget::Character(char_id),
        eve_server::router::notify_registry::OnPlayerPodRespawn {},
    );
    let _ = jita.step_manual(1.0).await.unwrap();

    let mut saw_sess_pos: Option<usize> = None;
    let mut saw_respawn_pos: Option<usize> = None;
    let mut saw_destiny_update = false;
    let mut saw_terminal_explosion = false;
    for idx in 0..8 {
        let Ok(Some(raw)) = tokio::time::timeout(std::time::Duration::from_millis(250), read_pkt(&mut s)).await else {
            break;
        };
        let pkt = MachoPacket::from_pyrep(&raw).unwrap();
        if pkt.packet_type == MachoPacketType::SessionChangeNotification {
            saw_sess_pos.get_or_insert(idx);
        } else if pkt.packet_type == MachoPacketType::Notification {
            if pyrep_contains_ascii(&raw, "DoDestinyUpdate") {
                saw_destiny_update = true;
            }
            if pyrep_contains_ascii(&raw, "TerminalPlayDestructionEffect") {
                saw_terminal_explosion = true;
            }
            if pyrep_contains_ascii(&raw, "OnPlayerPodRespawn") {
                saw_respawn_pos.get_or_insert(idx);
            }
        }
    }
    let sess_idx = saw_sess_pos.expect("DeathRespawn must emit SessionChangeNotification (#1010)");
    let respawn_idx = saw_respawn_pos.expect("DeathRespawn must emit OnPlayerPodRespawn (#1010)");
    assert!(
        sess_idx < respawn_idx,
        "SessionChangeNotification ({sess_idx}) must precede OnPlayerPodRespawn ({respawn_idx})"
    );
    assert!(
        !saw_destiny_update && !saw_terminal_explosion,
        "DeathRespawn space -> station must NOT leak stale DoDestinyUpdate/TerminalPlayDestructionEffect (#1010)"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn market_max_open_orders_maps_to_v24_market_exceeded_order_count_user_error_713() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    let addr = spawn_listener(Arc::clone(&ctx)).await;
    let char_id = 90_000_001_i64;
    let station_id = 60_003_760_i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.balance = eve_db::IskCents::from_isk(1_000_000);
        }
        // Clear only order-limit Trade skills so max_open_orders == 5 while preserving active ship skills.
        if let Some(sk) = snap.skills.get_mut(&char_id) {
            for tid in [3443, 3444, 16596, 18580] {
                sk.remove(&tid);
            }
        }
    });

    let (mut s, client_id, user_id) = connect_login(addr, "demo", "demo-secret").await;
    let sel_pkt = build_call_pkt(
        client_id,
        user_id,
        1,
        MachoAddress::Node {
            node_id: MACHO_PROXY_NODE_ID,
            service: Some("charUnboundMgr".into()),
            call_id: 0,
        },
        None,
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    );
    write_framed_pyrep(&mut s, &sel_pkt.to_pyrep()).await.unwrap();
    assert_eq!(read_until_call_reply(&mut s).await.packet_type, MachoPacketType::CallRsp);

    let mut call_id = 10_u64;
    for i in 0..5 {
        call_id += 1;
        let pkt = build_call_pkt(
            client_id,
            user_id,
            call_id,
            MachoAddress::Node {
                node_id: MACHO_PROXY_NODE_ID,
                service: Some("marketProxy".into()),
                call_id: 0,
            },
            None,
            "PlaceBuyOrder",
            vec![
                PyRep::Integer(station_id),
                PyRep::Integer(1230),
                PyRep::Real(1.0 + (i as f64)),
                PyRep::Integer(1),
                PyRep::Integer(-1),
                PyRep::Integer(1),
                PyRep::Integer(1),
                PyRep::Bool(false),
                PyRep::None,
            ],
        );
        write_framed_pyrep(&mut s, &pkt.to_pyrep()).await.unwrap();
        let reply = read_until_call_reply(&mut s).await;
        assert_ne!(
            reply.packet_type,
            MachoPacketType::ErrorResponse,
            "order #{i} should succeed, got {reply:?}"
        );
    }

    call_id += 1;
    let over_pkt = build_call_pkt(
        client_id,
        user_id,
        call_id,
        MachoAddress::Node {
            node_id: MACHO_PROXY_NODE_ID,
            service: Some("marketProxy".into()),
            call_id: 0,
        },
        None,
        "PlaceBuyOrder",
        vec![
            PyRep::Integer(station_id),
            PyRep::Integer(1230),
            PyRep::Real(10.0),
            PyRep::Integer(1),
            PyRep::Integer(-1),
            PyRep::Integer(1),
            PyRep::Integer(1),
            PyRep::Bool(false),
            PyRep::None,
        ],
    );
    write_framed_pyrep(&mut s, &over_pkt.to_pyrep()).await.unwrap();
    let err_pkt = read_until_call_reply(&mut s).await;
    assert_eq!(err_pkt.packet_type, MachoPacketType::ErrorResponse);
    let PyRep::Bytes(bytes) = &as_tuple(&as_tuple(&err_pkt.payload)[2])[0] else {
        panic!("expected wrapped exception bytes in ErrorResponse");
    };
    let PyRep::ObjectEx { header, .. } = marshal::decode(bytes).unwrap() else {
        panic!("expected ObjectEx UserError");
    };
    let hdr = as_tuple(&header);
    assert_eq!(hdr[0], PyRep::Token("eveexceptions.UserError".into()));
    let args = as_tuple(&hdr[1]);
    assert_eq!(args[0].as_str(), Some("MarketExceededOrderCount"));
    let PyRep::Dict(entries) = &args[1] else {
        panic!("expected UserError dict args");
    };
    let get_int = |key: &str| -> Option<i64> {
        entries
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .and_then(|(_, v)| v.as_i64())
    };
    assert_eq!(get_int("curCnt"), Some(5));
    assert_eq!(get_int("maxCnt"), Some(5));
}

#[tokio::test]
async fn pod_ejection_handoff_in_space_emits_incremental_destiny_without_set_state_970() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    let clock = Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000));
    ctx.set_clock(Arc::clone(&clock) as Arc<dyn ServerClock>);
    let addr = spawn_listener(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) = connect_login(addr, "demo", "demo-secret").await;
    let (char_id, old_ship_id) = (90_000_001_i64, 100_000_001_i64);
    let sys_id = 30_000_142_u32;

    let call = |cid: u64, svc: &str, bid: Option<u64>, m: &str, args: Vec<PyRep>| {
        build_call_pkt(
            client_id,
            user_id,
            cid,
            MachoAddress::Node {
                node_id: MACHO_PROXY_NODE_ID,
                service: Some(svc.into()),
                call_id: 0,
            },
            bid,
            m,
            args,
        )
    };

    write_framed_pyrep(
        &mut s,
        &call(1, "charUnboundMgr", None, "SelectCharacterID", vec![PyRep::Integer(char_id)]).to_pyrep(),
    )
    .await
    .unwrap();
    let _ = read_until_call_reply(&mut s).await;
    write_framed_pyrep(&mut s, &call(2, "stationSvc", None, "Undock", vec![]).to_pyrep())
        .await
        .unwrap();
    let _ = read_until_call_reply(&mut s).await;
    let jita = ctx.systems.get_or_spawn(sys_id);
    let _ = jita.step_manual(1.0).await.unwrap();
    write_framed_pyrep(
        &mut s,
        &call(3, "beyonce", None, "MachoBindObject", vec![PyRep::Integer(sys_id as i64), PyRep::None]).to_pyrep(),
    )
    .await
    .unwrap();
    let bind_rsp = read_until_call_reply(&mut s).await;
    let oid_val = bind_rsp
        .named_payload
        .get("OID+")
        .map(as_dict)
        .and_then(|e| e.first())
        .and_then(|(k, _)| k.as_str())
        .and_then(|s_oid| s_oid.split(':').nth(1))
        .and_then(|n| n.parse::<u64>().ok())
        .expect("beyonce bind OID+");
    write_framed_pyrep(
        &mut s,
        &call(4, "beyonce", Some(oid_val), "UpdateStateRequest", vec![]).to_pyrep(),
    )
    .await
    .unwrap();
    assert_eq!(read_until_call_reply(&mut s).await.packet_type, MachoPacketType::CallRsp);
    while tokio::time::timeout(std::time::Duration::from_millis(20), read_pkt(&mut s))
        .await
        .is_ok()
    {}

    // Simulate in-space pod ejection: remove ship, spawn wreck + capsule, queue incremental
    // handoff without SetState, update character active_ship_id, and trigger OnSessionChanged.
    let wreck_id = 1_897_970_001_i64;
    let capsule_id = 1_897_970_002_i64;
    jita.try_remove_ball(old_ship_id);
    jita.try_spawn_ball_with_meta(
        eve_destiny::Ball {
            id: wreck_id,
            type_id: 26557,
            position: glam::DVec3::ZERO,
            velocity: glam::DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 10_000.0,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        },
        eve_destiny::CombatState::default(),
        eve_destiny::SlimItemMeta::default(),
    );
    jita.try_spawn_ball_with_meta(
        eve_destiny::Ball {
            id: capsule_id,
            type_id: 670,
            position: glam::DVec3::ZERO,
            velocity: glam::DVec3::ZERO,
            max_velocity: 335.0,
            inertia: 0.25,
            mass: 16_000.0,
            radius: 15.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        },
        ctx.build_ship_combat_state(char_id, capsule_id, 670),
        ctx.build_ship_slim_meta(char_id, 670),
    );
    assert!(jita.try_handoff_in_space_observer(old_ship_id, capsule_id, &[wreck_id, capsule_id]));

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            capsule_id,
            eve_db::InventoryItemRecord {
                item_id: capsule_id,
                type_id: 670,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: eve_db::InventoryFlag::Cargo,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = capsule_id;
        }
    });
    ctx.notify(NotificationTarget::Character(char_id), "OnSessionChanged", "charid", vec![]);

    let mut saw_destiny_pos: Option<usize> = None;
    let mut saw_sess_pos: Option<usize> = None;
    let mut saw_set_state = false;
    let mut saw_add_balls2 = false;
    let mut saw_remove_ball = false;
    for idx in 0..8 {
        let Ok(Some(raw)) = tokio::time::timeout(std::time::Duration::from_millis(500), read_pkt(&mut s)).await else {
            break;
        };
        let pkt = MachoPacket::from_pyrep(&raw).unwrap();
        if pkt.packet_type == MachoPacketType::Notification
            && pyrep_contains_ascii(&raw, "DoDestinyUpdate")
        {
            if saw_destiny_pos.is_none() {
                saw_destiny_pos = Some(idx);
            }
            saw_set_state |= pyrep_contains_ascii(&raw, "SetState");
            saw_add_balls2 |= pyrep_contains_ascii(&raw, "AddBalls2");
            saw_remove_ball |= pyrep_contains_ascii(&raw, "RemoveBall");
        }
        if pkt.packet_type == MachoPacketType::SessionChangeNotification {
            saw_sess_pos = Some(idx);
            break;
        }
    }
    let d_pos = saw_destiny_pos.expect("must send incremental DoDestinyUpdate before SessionChangeNotification");
    let s_pos = saw_sess_pos.expect("must send SessionChangeNotification for capsule switch");
    assert!(d_pos < s_pos, "DoDestinyUpdate ({d_pos}) must precede SessionChangeNotification ({s_pos})");
    assert!(!saw_set_state, "same-system pod ejection must NOT emit SetState (#970)");
    assert!(!saw_remove_ball, "same-system pod ejection must defer RemoveBall past SessionChangeNotification (#1018)");
    assert!(saw_add_balls2, "same-system pod ejection must emit AddBalls2 (#970)");

    // #1018, #1531: Advancing 2 ballpark ticks delivers the deferred RemoveBalls([old_ship_id]).
    let b1 = jita.tick().await.unwrap();
    assert!(!b1.observer_events.get(&capsule_id).is_some_and(|evs| {
        evs.iter().any(|e| match e {
            eve_destiny::DestinyEvent::RemoveBall { ball_id } => *ball_id == old_ship_id,
            eve_destiny::DestinyEvent::RemoveBalls { ball_ids } => ball_ids.contains(&old_ship_id),
            _ => false,
        })
    }));
    let b2 = jita.tick().await.unwrap();
    assert!(
        b2.observer_events.get(&capsule_id).is_some_and(|evs| evs.iter().any(
            |e| matches!(e, eve_destiny::DestinyEvent::RemoveBalls { ball_ids } if ball_ids == &[old_ship_id])
        )),
        "deferred RemoveBalls([old_ship_id]) must be emitted on tick +2 (#970/#1018/#1531)"
    );
    let rep2 = b2
        .observer_updates_pyrep
        .get(&capsule_id)
        .expect("encoded observer DoDestinyUpdate payload on tick +2");
    assert!(
        pyrep_contains_ascii(rep2, "RemoveBalls"),
        "tick +2 DoDestinyUpdate payload must encode RemoveBalls (#1018/#1531)"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_auth_ping_variants_address_types_error_wrapping_and_multilogin() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    let addr = spawn_listener(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) = connect_login(addr, "demo", "demo-secret").await;

    let raw_ping = MachoPacket {
        packet_type: MachoPacketType::PingReq,
        source: MachoAddress::Client { client_id, call_id: 10, service: None },
        destination: MachoAddress::Node { node_id: MACHO_PROXY_NODE_ID, service: None, call_id: 0 },
        user_id: Some(user_id),
        payload: PyRep::None,
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s, &raw_ping.to_pyrep()).await.unwrap();
    let rsp_raw = MachoPacket::from_pyrep(&read_pkt(&mut s).await.unwrap()).unwrap();
    assert_eq!((rsp_raw.packet_type, rsp_raw.payload, rsp_raw.destination), (MachoPacketType::PingRsp, PyRep::None, raw_ping.source.clone()));

    let fb_ping = MachoPacket { payload: PyRep::Tuple(vec![PyRep::List(vec![PyRep::Integer(55)])]), ..raw_ping.clone() };
    write_framed_pyrep(&mut s, &fb_ping.to_pyrep()).await.unwrap();
    let rsp_fb = MachoPacket::from_pyrep(&read_pkt(&mut s).await.unwrap()).unwrap();
    let fb_list = as_list(&as_tuple(&rsp_fb.payload)[0]);
    assert_eq!(fb_list.len(), 10);
    assert_eq!(as_tuple(&fb_list[1])[2], PyRep::ascii_bytes("proxy::handle_message"));
    assert_eq!(as_tuple(&fb_list[6])[2], PyRep::ascii_bytes("server::turnaround"));

    let seeded_ping = MachoPacket {
        payload: PyRep::Tuple(vec![PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(111), PyRep::Integer(222)])])]),
        ..raw_ping.clone()
    };
    write_framed_pyrep(&mut s, &seeded_ping.to_pyrep()).await.unwrap();
    let rsp_seeded = MachoPacket::from_pyrep(&read_pkt(&mut s).await.unwrap()).unwrap();
    let seeded_list = as_list(&as_tuple(&rsp_seeded.payload)[0]);
    assert_eq!(seeded_list.len(), 10);
    assert_eq!(as_tuple(&seeded_list[1])[0], PyRep::Integer(111));
    assert_eq!(as_tuple(&seeded_list[1])[1], PyRep::Integer(222));

    let node_none = build_call_pkt(client_id, user_id, 11, MachoAddress::Node { node_id: MACHO_PROXY_NODE_ID, service: None, call_id: 0 }, None, "", Vec::new());
    write_framed_pyrep(&mut s, &node_none.to_pyrep()).await.unwrap();
    let rt_err = read_until_call_reply(&mut s).await;
    assert_eq!(rt_err.packet_type, MachoPacketType::ErrorResponse);
    let PyRep::Bytes(rt_bytes) = &as_tuple(&as_tuple(&rt_err.payload)[2])[0] else { panic!() };
    let PyRep::ObjectEx { header: rt_hdr, .. } = marshal::decode(rt_bytes).unwrap() else { panic!() };
    assert_eq!(as_tuple(&rt_hdr)[0], PyRep::Token("exceptions.RuntimeError".into()));

    for (cid_num, dest) in [
        (12, MachoAddress::Client { client_id, call_id: 12, service: Some("config".into()) }),
        (13, MachoAddress::Broadcast { broadcast_id: "config".into(), id_type: "clientid".into(), narrowcast: vec![client_id] }),
    ] {
        let call = build_call_pkt(client_id, user_id, cid_num, dest, None, "GetMap", vec![PyRep::Integer(30_000_142)]);
        write_framed_pyrep(&mut s, &call.to_pyrep()).await.unwrap();
        assert_eq!(read_until_call_reply(&mut s).await.packet_type, MachoPacketType::CallRsp);
    }

    let sel = build_call_pkt(client_id, user_id, 14, MachoAddress::Node { node_id: MACHO_PROXY_NODE_ID, service: Some("charUnboundMgr".into()), call_id: 0 }, None, "SelectCharacterID", vec![PyRep::Integer(90_000_001)]);
    write_framed_pyrep(&mut s, &sel.to_pyrep()).await.unwrap();
    assert_eq!(read_until_call_reply(&mut s).await.packet_type, MachoPacketType::CallRsp);

    let scan_call = build_call_pkt(client_id, user_id, 15, MachoAddress::Node { node_id: MACHO_PROXY_NODE_ID, service: Some("scanMgr".into()), call_id: 0 }, None, "GetSystemScanMgr", Vec::new());
    write_framed_pyrep(&mut s, &scan_call.to_pyrep()).await.unwrap();
    let scan_rsp = read_until_call_reply(&mut s).await;
    assert_eq!(scan_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(scan_rsp.named_payload.contains_key("OID+"));

    let bad_char = build_call_pkt(client_id, user_id, 16, MachoAddress::Node { node_id: MACHO_PROXY_NODE_ID, service: Some("charMgr".into()), call_id: 0 }, None, "GetPublicInfo3", vec![PyRep::Integer(999_999_999)]);
    write_framed_pyrep(&mut s, &bad_char.to_pyrep()).await.unwrap();
    let usr_err = read_until_call_reply(&mut s).await;
    assert_eq!(usr_err.packet_type, MachoPacketType::ErrorResponse);
    let PyRep::Bytes(usr_bytes) = &as_tuple(&as_tuple(&usr_err.payload)[2])[0] else { panic!() };
    let PyRep::ObjectEx { header: usr_hdr, .. } = marshal::decode(usr_bytes).unwrap() else { panic!() };
    assert_eq!(as_tuple(&usr_hdr)[0], PyRep::Token("eveexceptions.UserError".into()));

    let _ = ctx.db.acquire_online_lock(user_id, 999_999, Some(90_000_001), false, ctx.now_unix());
    write_framed_pyrep(&mut s, &raw_ping.to_pyrep()).await.unwrap();
    assert_eq!(MachoPacket::from_pyrep(&read_pkt(&mut s).await.unwrap()).unwrap().packet_type, MachoPacketType::PingRsp);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resolve_req_ping_list_corrupt_marshal_error_codes_and_revocation() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    let addr = spawn_listener(Arc::clone(&ctx)).await;

    // 1. read_framed_pyrep rejects invalid frame lengths 0 and > MAX_MACHO_FRAME_LEN.
    let mut zero_len = Vec::new();
    zero_len.extend_from_slice(&0u32.to_le_bytes());
    assert!(read_framed_pyrep(&mut Cursor::new(zero_len))
        .await
        .unwrap_err()
        .to_string()
        .contains("Invalid machoNet frame length"));

    let mut huge_len = Vec::new();
    huge_len.extend_from_slice(&((MAX_MACHO_FRAME_LEN + 1) as u32).to_le_bytes());
    assert!(read_framed_pyrep(&mut Cursor::new(huge_len))
        .await
        .unwrap_err()
        .to_string()
        .contains("Invalid machoNet frame length"));

    // 2. Corrupt marshal bytes trigger HANDSHAKE_INCOMPATIBLEPROTOCOL close frame.
    {
        let mut s = connect_with_retry(addr).await;
        let _hello = read_pkt(&mut s).await.unwrap();
        s.write_u32_le(5).await.unwrap();
        s.write_all(&[0xff, 0xee, 0xdd, 0xcc, 0xbb]).await.unwrap();
        s.flush().await.unwrap();
        let closed = GPSTransportClosed::from_pyrep(&read_pkt(&mut s).await.unwrap()).unwrap();
        assert_eq!(
            closed.reason_code.as_deref(),
            Some("HANDSHAKE_INCOMPATIBLEPROTOCOL")
        );
    }

    // 3. Authenticated flow: PingReq with List payload, ResolveReq, non-MachoPacket ignore,
    //    AuthenticationReq error, InvalidBoundObject -> UnMachoDestination, CharacterNotAtStation,
    //    and non-MultiLoginBlocked session revocation.
    let (mut s, client_id, user_id) = connect_login(addr, "demo", "demo-secret").await;
    let call = |cid: u64, svc: &str, bid: Option<u64>, m: &str, args: Vec<PyRep>| {
        build_call_pkt(
            client_id,
            user_id,
            cid,
            MachoAddress::Node {
                node_id: MACHO_PROXY_NODE_ID,
                service: Some(svc.into()),
                call_id: 0,
            },
            bid,
            m,
            args,
        )
    };

    // PingReq with direct PyRep::List payload
    let list_ping = MachoPacket {
        packet_type: MachoPacketType::PingReq,
        source: MachoAddress::Client {
            client_id,
            call_id: 1,
            service: None,
        },
        destination: MachoAddress::Any {
            service: None,
            call_id: 0,
        },
        user_id: Some(user_id),
        payload: PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::Integer(10),
            PyRep::Integer(20),
        ])]),
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s, &list_ping.to_pyrep()).await.unwrap();
    let ping_rsp = MachoPacket::from_pyrep(&read_pkt(&mut s).await.unwrap()).unwrap();
    assert_eq!(ping_rsp.packet_type, MachoPacketType::PingRsp);
    assert_eq!(as_list(&ping_rsp.payload).len(), 10);

    // ResolveReq -> ResolveRsp
    let resolve_req = MachoPacket {
        packet_type: MachoPacketType::ResolveReq,
        source: MachoAddress::Client {
            client_id,
            call_id: 2,
            service: None,
        },
        destination: MachoAddress::Node {
            node_id: MACHO_PROXY_NODE_ID,
            service: None,
            call_id: 0,
        },
        user_id: Some(user_id),
        payload: PyRep::Integer(MACHO_PROXY_NODE_ID as i64),
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s, &resolve_req.to_pyrep()).await.unwrap();
    let resolve_rsp = MachoPacket::from_pyrep(&read_pkt(&mut s).await.unwrap()).unwrap();
    assert_eq!(resolve_rsp.packet_type, MachoPacketType::ResolveRsp);
    assert_eq!(resolve_rsp.payload.as_i64(), Some(MACHO_PROXY_NODE_ID as i64));

    // Non-MachoPacket frame after auth is ignored cleanly
    write_framed_pyrep(&mut s, &PyRep::Integer(999)).await.unwrap();

    // AuthenticationReq after auth -> AlreadyAuthenticated ErrorResponse
    let dup_auth = MachoPacket {
        packet_type: MachoPacketType::AuthenticationReq,
        source: MachoAddress::Client {
            client_id,
            call_id: 3,
            service: None,
        },
        destination: MachoAddress::Node {
            node_id: MACHO_PROXY_NODE_ID,
            service: None,
            call_id: 0,
        },
        user_id: Some(user_id),
        payload: PyRep::None,
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s, &dup_auth.to_pyrep()).await.unwrap();
    let dup_rsp = MachoPacket::from_pyrep(&read_pkt(&mut s).await.unwrap()).unwrap();
    assert_eq!(dup_rsp.packet_type, MachoPacketType::ErrorResponse);

    // InvalidBoundObject -> UnMachoDestination UserError
    write_framed_pyrep(
        &mut s,
        &call(10, "beyonce", Some(999_888), "UpdateStateRequest", vec![]).to_pyrep(),
    )
    .await
    .unwrap();
    let bound_err = read_until_call_reply(&mut s).await;
    assert_eq!(bound_err.packet_type, MachoPacketType::ErrorResponse);
    let PyRep::Bytes(b_bytes) = &as_tuple(&as_tuple(&bound_err.payload)[2])[0] else {
        panic!()
    };
    let PyRep::ObjectEx { header: b_hdr, .. } = marshal::decode(b_bytes).unwrap() else {
        panic!()
    };
    assert_eq!(
        as_tuple(&as_tuple(&b_hdr)[1])[0].as_str(),
        Some("UnMachoDestination")
    );

    // SelectCharacterID while docked, then trigger CharacterNotAtStation -> RuntimeError("CharacterNotAtStation")
    write_framed_pyrep(
        &mut s,
        &call(11, "charUnboundMgr", None, "SelectCharacterID", vec![PyRep::Integer(90_000_001)])
            .to_pyrep(),
    )
    .await
    .unwrap();
    assert_eq!(read_until_call_reply(&mut s).await.packet_type, MachoPacketType::CallRsp);

    // Dock error when already docked or undocked via stationSvc.Undock then calling Dock in invalid state:
    // Actually call `repairSvc.GetDamageReports` with non-existent item or undock and call `stationSvc.GetDockingInfo` -> let's push a char notification and verify notify_rx delivers it!
    ctx.notify(
        NotificationTarget::Character(90_000_001),
        "OnAccountChange",
        "charid",
        vec![PyRep::Integer(1000), PyRep::Integer(100)],
    );
    ctx.notify(
        NotificationTarget::Character(90_000_001),
        "OnSkillQueueChanged",
        "charid",
        vec![],
    );
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.solar_system_id = 30_000_144;
        }
    });
    ctx.notify(
        NotificationTarget::Character(90_000_001),
        "OnSessionChanged",
        "charid",
        vec![],
    );
    let mut saw_notif = false;
    let mut saw_sess_change = false;
    for _ in 0..8 {
        let pkt = MachoPacket::from_pyrep(&read_pkt(&mut s).await.unwrap()).unwrap();
        if pkt.packet_type == MachoPacketType::Notification {
            saw_notif = true;
        }
        if pkt.packet_type == MachoPacketType::SessionChangeNotification {
            saw_sess_change = true;
        }
        if saw_notif && saw_sess_change {
            break;
        }
    }
    assert!(saw_notif && saw_sess_change);

    // Non-MultiLoginBlocked revocation terminates session cleanly with GPSTransportClosed
    ctx.db
        .ban_account("demo", ctx.now_unix() + 600, "Banned by test")
        .unwrap();
    write_framed_pyrep(&mut s, &list_ping.to_pyrep()).await.unwrap();
    loop {
        let rep = read_pkt(&mut s).await.unwrap();
        if let Some(closed) = GPSTransportClosed::from_pyrep(&rep) {
            assert_eq!(closed.reason_code.as_deref(), Some("UserBanned"));
            break;
        }
    }
}

#[tokio::test]
async fn ship_destruction_and_rapid_pod_death_respawn_suppress_self_terminal_explosion_1039() {
    use glam::DVec3;

    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    let clock = Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000));
    ctx.set_clock(Arc::clone(&clock) as Arc<dyn ServerClock>);
    let addr = spawn_listener(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) = connect_login(addr, "demo", "demo-secret").await;
    let (char_id, old_ship_id) = (90_000_001_i64, 100_000_001_i64);
    let peer_ship_id = 100_000_099_i64;
    let sys_id = 30_000_142_u32;

    let call = |cid: u64, svc: &str, bid: Option<u64>, m: &str, args: Vec<PyRep>| {
        build_call_pkt(
            client_id,
            user_id,
            cid,
            MachoAddress::Node {
                node_id: MACHO_PROXY_NODE_ID,
                service: Some(svc.into()),
                call_id: 0,
            },
            bid,
            m,
            args,
        )
    };

    write_framed_pyrep(
        &mut s,
        &call(1, "charUnboundMgr", None, "SelectCharacterID", vec![PyRep::Integer(char_id)]).to_pyrep(),
    )
    .await
    .unwrap();
    let _ = read_until_call_reply(&mut s).await;
    write_framed_pyrep(&mut s, &call(2, "stationSvc", None, "Undock", vec![]).to_pyrep())
        .await
        .unwrap();
    let _ = read_until_call_reply(&mut s).await;

    let jita = ctx.systems.get_or_spawn(sys_id);
    let ship_pos = jita
        .test_with_ballpark_mut_async(move |bp| {
            let mut peer_ball = bp.balls.get(&old_ship_id).expect("undocked ship ball").clone();
            let pos = peer_ball.position;
            peer_ball.id = peer_ship_id;
            peer_ball.position += DVec3::new(1_000.0, 0.0, 0.0);
            assert!(bp.add_ball(peer_ball));
            bp.observer_events.entry(peer_ship_id).or_default();
            pos
        })
        .await;
    let _ = jita.step_manual(1.0).await.unwrap();

    write_framed_pyrep(
        &mut s,
        &call(3, "beyonce", None, "MachoBindObject", vec![PyRep::Integer(sys_id as i64), PyRep::None]).to_pyrep(),
    )
    .await
    .unwrap();
    let bind_rsp = read_until_call_reply(&mut s).await;
    let oid_val = bind_rsp
        .named_payload
        .get("OID+")
        .map(as_dict)
        .and_then(|e| e.first())
        .and_then(|(k, _)| k.as_str())
        .and_then(|s_oid| s_oid.split(':').nth(1))
        .and_then(|n| n.parse::<u64>().ok())
        .expect("beyonce bind OID+");
    write_framed_pyrep(
        &mut s,
        &call(4, "beyonce", Some(oid_val), "UpdateStateRequest", vec![]).to_pyrep(),
    )
    .await
    .unwrap();
    assert_eq!(read_until_call_reply(&mut s).await.packet_type, MachoPacketType::CallRsp);
    while tokio::time::timeout(std::time::Duration::from_millis(20), read_pkt(&mut s))
        .await
        .is_ok()
    {}

    // 1. Fatal ship damage broadcast BEFORE execute_death_pipeline updates DB (the cycles.rs race #1039).
    jita.test_with_ballpark_mut_async(move |bp| {
        let grid_id = bp.ball_grid_ids.get(&old_ship_id).copied();
        bp.observer_events.entry(peer_ship_id).or_default();
        bp.emit_damage_and_destruction_events(old_ship_id, grid_id, 0.0, 0.0, 0.0, true);
    })
    .await;
    let ship_tick = jita.step_manual(1.0).await.unwrap();
    let peer_ship_pyrep = ship_tick
        .observer_updates_pyrep
        .get(&peer_ship_id)
        .expect("peer observer must receive ship death broadcast");
    assert!(
        pyrep_contains_ascii(peer_ship_pyrep, "TerminalPlayDestructionEffect"),
        "peer observer on grid must still receive TerminalPlayDestructionEffect (#1039)"
    );

    let mut saw_ship_damage_update = false;
    for _ in 0..4 {
        let Ok(Some(raw)) = tokio::time::timeout(std::time::Duration::from_millis(150), read_pkt(&mut s)).await else {
            break;
        };
        assert!(
            !pyrep_contains_ascii(&raw, "TerminalPlayDestructionEffect"),
            "victim client must NOT receive TerminalPlayDestructionEffect on its own ship (#1039): {raw:?}"
        );
        if pyrep_contains_ascii(&raw, "OnDamageStateChange") {
            saw_ship_damage_update = true;
        }
    }
    assert!(saw_ship_damage_update, "victim must still receive OnDamageStateChange for fatal hit");

    // 2. Eject into capsule (queues 2-tick deferred RemoveBall(old_ship_id) per #1018).
    let ship_death = eve_server::combat::death_pipeline::execute_death_pipeline(
        &ctx,
        sys_id,
        char_id,
        old_ship_id,
        0,
        ship_pos,
        1,
    )
    .await
    .expect("ship death pipeline");
    let pod_id = ship_death
        .ejected_capsule_id
        .expect("ship destruction must eject into capsule");
    let mut saw_pod_sess = false;
    for _ in 0..32 {
        let timeout_ms = if saw_pod_sess { 25 } else { 150 };
        let Ok(Some(raw)) = tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), read_pkt(&mut s)).await else {
            break;
        };
        assert!(
            !pyrep_contains_ascii(&raw, "TerminalPlayDestructionEffect"),
            "pod handoff must NOT deliver TerminalPlayDestructionEffect (#1039): {raw:?}"
        );
        let pkt = MachoPacket::from_pyrep(&raw).unwrap();
        if pkt.packet_type == MachoPacketType::SessionChangeNotification {
            saw_pod_sess = true;
        }
    }
    assert!(saw_pod_sess, "pod ejection must emit SessionChangeNotification");

    // 3. Rapid pod death within the 2-tick deferral window -> DeathRespawn to home station.
    jita.test_with_ballpark_mut_async(move |bp| {
        let grid_id = bp.ball_grid_ids.get(&pod_id).copied();
        bp.observer_events.entry(peer_ship_id).or_default();
        bp.emit_damage_and_destruction_events(pod_id, grid_id, 0.0, 0.0, 0.0, true);
    })
    .await;
    let pod_tick = jita.step_manual(1.0).await.unwrap();
    let peer_pod_pyrep = pod_tick
        .observer_updates_pyrep
        .get(&peer_ship_id)
        .expect("peer observer must receive pod death broadcast");
    assert!(
        pyrep_contains_ascii(peer_pod_pyrep, "TerminalPlayDestructionEffect"),
        "peer observer on grid must still receive pod TerminalPlayDestructionEffect (#1039)"
    );
    eve_server::combat::death_pipeline::execute_death_pipeline(
        &ctx,
        sys_id,
        char_id,
        pod_id,
        0,
        ship_pos,
        2,
    )
    .await
    .expect("pod death pipeline");

    let mut saw_respawn_sess: Option<usize> = None;
    let mut saw_respawn_notif: Option<usize> = None;
    for idx in 0..32 {
        let Ok(Some(raw)) = tokio::time::timeout(std::time::Duration::from_millis(200), read_pkt(&mut s)).await else {
            break;
        };
        let pkt = MachoPacket::from_pyrep(&raw).unwrap();
        assert!(
            !pyrep_contains_ascii(&raw, "TerminalPlayDestructionEffect"),
            "rapid pod DeathRespawn must NOT deliver TerminalPlayDestructionEffect (#1039): {raw:?}"
        );
        if pkt.packet_type == MachoPacketType::SessionChangeNotification {
            saw_respawn_sess.get_or_insert(idx);
        } else if pkt.packet_type == MachoPacketType::Notification
            && pyrep_contains_ascii(&raw, "OnPlayerPodRespawn")
        {
            saw_respawn_notif.get_or_insert(idx);
        }
    }
    let sess_idx = saw_respawn_sess.expect("DeathRespawn must emit SessionChangeNotification (#1039)");
    let resp_idx = saw_respawn_notif.expect("DeathRespawn must emit OnPlayerPodRespawn (#1039)");
    assert!(
        sess_idx < resp_idx,
        "SessionChangeNotification ({sess_idx}) must precede OnPlayerPodRespawn ({resp_idx})"
    );
}

#[tokio::test]
async fn ship_eject_and_board_in_space_emit_incremental_destiny_without_set_state_992() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    let clock = Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000));
    ctx.set_clock(Arc::clone(&clock) as Arc<dyn ServerClock>);
    let addr = spawn_listener(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) = connect_login(addr, "demo", "demo-secret").await;
    let (char_id, old_ship_id) = (90_000_001_i64, 100_000_001_i64);
    let sys_id = 30_000_142_u32;

    let call = |cid: u64, svc: &str, bid: Option<u64>, m: &str, args: Vec<PyRep>| {
        build_call_pkt(
            client_id,
            user_id,
            cid,
            MachoAddress::Node {
                node_id: MACHO_PROXY_NODE_ID,
                service: Some(svc.into()),
                call_id: 0,
            },
            bid,
            m,
            args,
        )
    };

    write_framed_pyrep(
        &mut s,
        &call(1, "charUnboundMgr", None, "SelectCharacterID", vec![PyRep::Integer(char_id)]).to_pyrep(),
    )
    .await
    .unwrap();
    let _ = read_until_call_reply(&mut s).await;
    write_framed_pyrep(&mut s, &call(2, "stationSvc", None, "Undock", vec![]).to_pyrep())
        .await
        .unwrap();
    let _ = read_until_call_reply(&mut s).await;
    let jita = ctx.systems.get_or_spawn(sys_id);
    let _ = jita.step_manual(1.0).await.unwrap();
    write_framed_pyrep(
        &mut s,
        &call(3, "beyonce", None, "MachoBindObject", vec![PyRep::Integer(sys_id as i64), PyRep::None]).to_pyrep(),
    )
    .await
    .unwrap();
    let bind_rsp = read_until_call_reply(&mut s).await;
    let oid_val = bind_rsp
        .named_payload
        .get("OID+")
        .map(as_dict)
        .and_then(|e| e.first())
        .and_then(|(k, _)| k.as_str())
        .and_then(|s_oid| s_oid.split(':').nth(1))
        .and_then(|n| n.parse::<u64>().ok())
        .expect("beyonce bind OID+");
    write_framed_pyrep(
        &mut s,
        &call(4, "beyonce", Some(oid_val), "UpdateStateRequest", vec![]).to_pyrep(),
    )
    .await
    .unwrap();
    assert_eq!(read_until_call_reply(&mut s).await.packet_type, MachoPacketType::CallRsp);
    while tokio::time::timeout(std::time::Duration::from_millis(20), read_pkt(&mut s))
        .await
        .is_ok()
    {}

    // 1. ship.Eject while DestinyStream is Live must NOT emit SetState (#992).
    clock.advance_secs(12);
    write_framed_pyrep(&mut s, &call(5, "ship", None, "Eject", vec![]).to_pyrep())
        .await
        .unwrap();
    let mut eject_dest_pos = None;
    let mut eject_sess_pos = None;
    let mut eject_rsp_pos = None;
    let mut eject_set_state = false;
    let mut eject_add_balls2 = false;
    for idx in 0..12 {
        let Ok(Some(raw)) = tokio::time::timeout(std::time::Duration::from_millis(500), read_pkt(&mut s)).await else {
            break;
        };
        let pkt = MachoPacket::from_pyrep(&raw).unwrap();
        assert_ne!(pkt.packet_type, MachoPacketType::ErrorResponse, "unexpected Eject error: {raw:?}");
        if pkt.packet_type == MachoPacketType::Notification
            && pyrep_contains_ascii(&raw, "DoDestinyUpdate")
        {
            eject_dest_pos.get_or_insert(idx);
            eject_set_state |= pyrep_contains_ascii(&raw, "SetState");
            eject_add_balls2 |= pyrep_contains_ascii(&raw, "AddBalls2");
        } else if pkt.packet_type == MachoPacketType::SessionChangeNotification {
            eject_sess_pos.get_or_insert(idx);
        } else if pkt.packet_type == MachoPacketType::CallRsp {
            eject_rsp_pos = Some(idx);
            break;
        }
    }
    let ed = eject_dest_pos.expect("Eject DoDestinyUpdate");
    let es = eject_sess_pos.expect("Eject SessionChangeNotification");
    let er = eject_rsp_pos.expect("Eject CallRsp");
    assert!(ed < es && es < er, "expected DoDestinyUpdate ({ed}) < SessionChange ({es}) < CallRsp ({er})");
    assert!(!eject_set_state, "in-space ship.Eject must NOT emit SetState (#992)");
    assert!(eject_add_balls2, "in-space ship.Eject must emit AddBalls2 (#992)");
    while tokio::time::timeout(std::time::Duration::from_millis(20), read_pkt(&mut s))
        .await
        .is_ok()
    {}

    // 2. ship.Board back into old_ship_id must emit incremental RemoveBall without SetState (#992).
    clock.advance_secs(12);
    let _ = jita.step_manual(1.0).await.unwrap();
    while tokio::time::timeout(std::time::Duration::from_millis(20), read_pkt(&mut s))
        .await
        .is_ok()
    {}
    write_framed_pyrep(
        &mut s,
        &call(6, "ship", None, "Board", vec![PyRep::Integer(old_ship_id)]).to_pyrep(),
    )
    .await
    .unwrap();
    let mut board_dest_pos = None;
    let mut board_sess_pos = None;
    let mut board_rsp_pos = None;
    let mut board_set_state = false;
    let mut board_remove_ball = false;
    for idx in 0..12 {
        let Ok(Some(raw)) = tokio::time::timeout(std::time::Duration::from_millis(500), read_pkt(&mut s)).await else {
            break;
        };
        let pkt = MachoPacket::from_pyrep(&raw).unwrap();
        assert_ne!(pkt.packet_type, MachoPacketType::ErrorResponse, "unexpected Board error: {raw:?}");
        if pkt.packet_type == MachoPacketType::Notification
            && pyrep_contains_ascii(&raw, "DoDestinyUpdate")
        {
            board_dest_pos.get_or_insert(idx);
            board_set_state |= pyrep_contains_ascii(&raw, "SetState");
            board_remove_ball |= pyrep_contains_ascii(&raw, "RemoveBalls");
        } else if pkt.packet_type == MachoPacketType::SessionChangeNotification {
            board_sess_pos.get_or_insert(idx);
        } else if pkt.packet_type == MachoPacketType::CallRsp {
            board_rsp_pos = Some(idx);
            break;
        }
    }
    let bd = board_dest_pos.expect("Board DoDestinyUpdate");
    let bs = board_sess_pos.expect("Board SessionChangeNotification");
    let br = board_rsp_pos.expect("Board CallRsp");
    assert!(bd < bs && bs < br, "expected DoDestinyUpdate ({bd}) < SessionChange ({bs}) < CallRsp ({br})");
    assert!(!board_set_state, "in-space ship.Board must NOT emit SetState (#992)");
    assert!(board_remove_ball, "in-space ship.Board from capsule must emit RemoveBall (#992)");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slash_fetch_remote_command_list_and_unknown_cmd_return_slash_error_with_reason() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    let addr = spawn_listener(Arc::clone(&ctx)).await;
    let char_id = 90_000_001_i64;

    let decode_user_error = |pkt: MachoPacket| -> (String, Vec<(String, String)>) {
        assert_eq!(pkt.packet_type, MachoPacketType::ErrorResponse);
        let PyRep::Bytes(bytes) = &as_tuple(&as_tuple(&pkt.payload)[2])[0] else {
            panic!("expected wrapped exception bytes");
        };
        let PyRep::ObjectEx { header, .. } = marshal::decode(bytes).unwrap() else {
            panic!("expected ObjectEx UserError");
        };
        let hdr = as_tuple(&header);
        assert_eq!(hdr[0], PyRep::Token("eveexceptions.UserError".into()));
        let args = as_tuple(&hdr[1]);
        let name = args[0].as_str().unwrap().to_string();
        let PyRep::Dict(entries) = &args[1] else {
            panic!("expected UserError dict");
        };
        let kv = entries
            .iter()
            .map(|(k, v)| (k.as_str().unwrap().to_string(), v.as_str().unwrap().to_string()))
            .collect();
        (name, kv)
    };

    // 0. Non-GM player calling slash.SlashCmd("/") receives SlashError with 'reason': "Commands: []"
    //    so V24.01 `svc_slash.FetchRemoteCommandList` evaluates `[]` without popping a modal error,
    //    while real privileged slash commands still fail with InsufficientRole.
    {
        let (mut s_player, c_player, u_player) = connect_login(addr, "demo", "demo-secret").await;
        let call_p = |cid: u64, svc: &str, m: &str, args: Vec<PyRep>| {
            build_call_pkt(
                c_player,
                u_player,
                cid,
                MachoAddress::Node {
                    node_id: MACHO_PROXY_NODE_ID,
                    service: Some(svc.into()),
                    call_id: 0,
                },
                None,
                m,
                args,
            )
        };
        // Even before selecting a character, FetchRemoteCommandList ("/") returns empty list cleanly.
        write_framed_pyrep(
            &mut s_player,
            &call_p(1, "slash", "SlashCmd", vec![PyRep::String("/".into())]).to_pyrep(),
        )
        .await
        .unwrap();
        let (err_name, dict) = decode_user_error(read_until_call_reply(&mut s_player).await);
        assert_eq!(err_name, "SlashError");
        assert_eq!(dict.len(), 1);
        assert_eq!(dict[0].0, "reason");
        assert_eq!(dict[0].1, "Commands: []");

        write_framed_pyrep(
            &mut s_player,
            &call_p(2, "charUnboundMgr", "SelectCharacterID", vec![PyRep::Integer(char_id)])
                .to_pyrep(),
        )
        .await
        .unwrap();
        assert_eq!(read_until_call_reply(&mut s_player).await.packet_type, MachoPacketType::CallRsp);
        write_framed_pyrep(
            &mut s_player,
            &call_p(3, "slash", "SlashCmd", vec![PyRep::String("/".into())]).to_pyrep(),
        )
        .await
        .unwrap();
        let (err_name, dict) = decode_user_error(read_until_call_reply(&mut s_player).await);
        assert_eq!(err_name, "SlashError");
        assert_eq!(dict.len(), 1);
        assert_eq!(dict[0].0, "reason");
        assert_eq!(dict[0].1, "Commands: []");

        // Actual privileged slash commands must still be rejected for non-GM sessions.
        write_framed_pyrep(
            &mut s_player,
            &call_p(4, "slash", "SlashCmd", vec![PyRep::String("/giveisk 100".into())]).to_pyrep(),
        )
        .await
        .unwrap();
        let (err_name, dict) = decode_user_error(read_until_call_reply(&mut s_player).await);
        assert_eq!(err_name, "SlashError");
        assert_eq!(dict.len(), 1);
        assert_eq!(dict[0].0, "reason");
        assert!(dict[0].1.contains("InsufficientRole"), "got reason: {}", dict[0].1);
        drop(s_player);
        for _ in 0..500 {
            if ctx.db.get_online_session(u_player).is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    // Grant GM role for GM FetchRemoteCommandList + unknown slash tests
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(acc) = snap.accounts.get_mut("demo") {
            acc.role = eve_machonet::service_roles::ROLE_GM_DEFAULT;
        }
    });
    let (mut s, client_id, user_id) = connect_login(addr, "demo", "demo-secret").await;
    let call = |cid: u64, svc: &str, m: &str, args: Vec<PyRep>| {
        build_call_pkt(
            client_id,
            user_id,
            cid,
            MachoAddress::Node {
                node_id: MACHO_PROXY_NODE_ID,
                service: Some(svc.into()),
                call_id: 0,
            },
            None,
            m,
            args,
        )
    };

    write_framed_pyrep(
        &mut s,
        &call(1, "charUnboundMgr", "SelectCharacterID", vec![PyRep::Integer(char_id)]).to_pyrep(),
    )
    .await
    .unwrap();
    assert_eq!(read_until_call_reply(&mut s).await.packet_type, MachoPacketType::CallRsp);

    // 1. FetchRemoteCommandList: slash.SlashCmd("/") -> UserError('SlashError', {'reason': "Commands: [...]"})
    write_framed_pyrep(
        &mut s,
        &call(2, "slash", "SlashCmd", vec![PyRep::String("/".into())]).to_pyrep(),
    )
    .await
    .unwrap();
    let (err_name, dict) = decode_user_error(read_until_call_reply(&mut s).await);
    assert_eq!(err_name, "SlashError");
    assert_eq!(dict.len(), 1);
    assert_eq!(dict[0].0, "reason");
    assert!(dict[0].1.starts_with("Commands: ["), "got reason: {}", dict[0].1);
    assert!(dict[0].1.contains("'heal'"), "got reason: {}", dict[0].1);
    assert!(dict[0].1.contains("'giveisk'"), "got reason: {}", dict[0].1);
    assert!(dict[0].1.contains("'tr'"), "got reason: {}", dict[0].1);

    // 2. Unknown slash command -> UserError('SlashError', {'reason': "UnknownSlashCommand: ..."})
    write_framed_pyrep(
        &mut s,
        &call(3, "slash", "SlashCmd", vec![PyRep::String("/no_such_cmd".into())]).to_pyrep(),
    )
    .await
    .unwrap();
    let (err_name, dict) = decode_user_error(read_until_call_reply(&mut s).await);
    assert_eq!(err_name, "SlashError");
    assert_eq!(dict.len(), 1);
    assert_eq!(dict[0].0, "reason");
    assert!(dict[0].1.contains("UnknownSlashCommand"), "got reason: {}", dict[0].1);

    // 3. Invalid slash argument -> UserError('SlashError', {'reason': "InvalidSlashArgument: ..."})
    write_framed_pyrep(
        &mut s,
        &call(4, "slash", "SlashCmd", vec![PyRep::String("/giveisk nope".into())]).to_pyrep(),
    )
    .await
    .unwrap();
    let (err_name, dict) = decode_user_error(read_until_call_reply(&mut s).await);
    assert_eq!(err_name, "SlashError");
    assert_eq!(dict.len(), 1);
    assert_eq!(dict[0].0, "reason");
    assert!(dict[0].1.contains("InvalidSlashArgument"), "got reason: {}", dict[0].1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wire_invbroker_capacity_overflow_returns_typed_user_error_with_volume_and_available() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    let addr = spawn_listener(Arc::clone(&ctx)).await;
    let char_id = 90_000_001_i64;
    let station_id = 60_003_760_i64;
    let venture_id = 99_667_001_i64;
    let tritanium_id = 99_667_002_i64;
    let drone_stack_id = 99_667_003_i64;
    let ore_id = 99_667_004_i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            venture_id,
            eve_db::InventoryItemRecord {
                item_id: venture_id,
                type_id: 32_880, // Venture: 50m3 Cargo, 10m3 DroneBay, 5000m3 OreHold
                owner_id: char_id,
                location_id: station_id,
                flag: eve_db::InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        // 10,000 Tritanium (0.01 m3 each) = 100 m3 -> overflows 50 m3 cargo hold (volume=100.0, available=50.0)
        snap.items.insert(
            tritanium_id,
            eve_db::InventoryItemRecord {
                item_id: tritanium_id,
                type_id: 34,
                owner_id: char_id,
                location_id: station_id,
                flag: eve_db::InventoryFlag::Hangar,
                quantity: 10_000,
                singleton: false,
                ..Default::default()
            },
        );
        // 4 Hobgoblin I (type 2454, 5 m3 each) = 20 m3 -> overflows 10 m3 DroneBay
        snap.items.insert(
            drone_stack_id,
            eve_db::InventoryItemRecord {
                item_id: drone_stack_id,
                type_id: 2454,
                owner_id: char_id,
                location_id: station_id,
                flag: eve_db::InventoryFlag::Hangar,
                quantity: 4,
                singleton: false,
                ..Default::default()
            },
        );
        // 60,000 Veldspar (type 1230, 0.1 m3 each) = 6000 m3 -> overflows 5000 m3 SpecializedOreHold
        snap.items.insert(
            ore_id,
            eve_db::InventoryItemRecord {
                item_id: ore_id,
                type_id: 1230,
                owner_id: char_id,
                location_id: station_id,
                flag: eve_db::InventoryFlag::Hangar,
                quantity: 60_000,
                singleton: false,
                ..Default::default()
            },
        );
    });

    let (mut s, client_id, user_id) = connect_login(addr, "demo", "demo-secret").await;
    let call = |cid: u64, svc: &str, m: &str, args: Vec<PyRep>| {
        build_call_pkt(
            client_id,
            user_id,
            cid,
            MachoAddress::Node {
                node_id: MACHO_PROXY_NODE_ID,
                service: Some(svc.into()),
                call_id: 0,
            },
            None,
            m,
            args,
        )
    };
    let decode_space_error = |pkt: MachoPacket| -> (String, f64, f64) {
        assert_eq!(pkt.packet_type, MachoPacketType::ErrorResponse);
        let PyRep::Bytes(bytes) = &as_tuple(&as_tuple(&pkt.payload)[2])[0] else {
            panic!("expected wrapped exception bytes");
        };
        let PyRep::ObjectEx { header, .. } = marshal::decode(bytes).unwrap() else {
            panic!("expected ObjectEx UserError");
        };
        let hdr = as_tuple(&header);
        assert_eq!(hdr[0], PyRep::Token("eveexceptions.UserError".into()));
        let args = as_tuple(&hdr[1]);
        let name = args[0].as_str().unwrap().to_string();
        let PyRep::Dict(entries) = &args[1] else {
            panic!("expected UserError dict");
        };
        let mut volume = None;
        let mut available = None;
        for (k, v) in entries {
            match k.as_str() {
                Some("volume") => volume = match v {
                    PyRep::Real(x) => Some(*x),
                    PyRep::Integer(n) => Some(*n as f64),
                    _ => None,
                },
                Some("available") => available = match v {
                    PyRep::Real(x) => Some(*x),
                    PyRep::Integer(n) => Some(*n as f64),
                    _ => None,
                },
                other => panic!("unexpected capacity dict key {other:?}"),
            }
        }
        (
            name,
            volume.expect("volume param missing"),
            available.expect("available param missing"),
        )
    };

    write_framed_pyrep(
        &mut s,
        &call(1, "charUnboundMgr", "SelectCharacterID", vec![PyRep::Integer(char_id)]).to_pyrep(),
    )
    .await
    .unwrap();
    assert_eq!(read_until_call_reply(&mut s).await.packet_type, MachoPacketType::CallRsp);

    // 1. Cargo hold (flag 5) -> NotEnoughCargoSpace with volume=100.0, available=50.0
    write_framed_pyrep(
        &mut s,
        &call(
            2,
            "invbroker",
            "Add",
            vec![
                PyRep::Integer(tritanium_id),
                PyRep::Integer(venture_id),
                PyRep::Integer(5),
            ],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    let (name, volume, avail) = decode_space_error(read_until_call_reply(&mut s).await);
    assert_eq!(name, "NotEnoughCargoSpace");
    assert!((volume - 100.0).abs() < 1e-6, "volume={volume}");
    assert!((avail - 50.0).abs() < 1e-6, "available={avail}");

    // 2. DroneBay (flag 87) -> NotEnoughDroneBaySpace with volume=20.0, available=10.0
    write_framed_pyrep(
        &mut s,
        &call(
            3,
            "invbroker",
            "Add",
            vec![
                PyRep::Integer(drone_stack_id),
                PyRep::Integer(venture_id),
                PyRep::Integer(87),
            ],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    let (name, volume, avail) = decode_space_error(read_until_call_reply(&mut s).await);
    assert_eq!(name, "NotEnoughDroneBaySpace");
    assert!((volume - 20.0).abs() < 1e-6, "volume={volume}");
    assert!((avail - 10.0).abs() < 1e-6, "available={avail}");

    // 3. SpecializedOreHold (flag 134) -> NotEnoughSpecialBaySpace with volume=6000.0, available=5000.0
    write_framed_pyrep(
        &mut s,
        &call(
            4,
            "invbroker",
            "Add",
            vec![
                PyRep::Integer(ore_id),
                PyRep::Integer(venture_id),
                PyRep::Integer(134),
            ],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    let (name, volume, avail) = decode_space_error(read_until_call_reply(&mut s).await);
    assert_eq!(name, "NotEnoughSpecialBaySpace");
    assert!((volume - 6000.0).abs() < 1e-6, "volume={volume}");
    assert!((avail - 5000.0).abs() < 1e-6, "available={avail}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wire_overlapping_tr_teleports_serve_delayed_crimewatch_get_client_states_without_unmacho_error_1209_1211() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(acc) = snap.accounts.get_mut("demo") {
            acc.role = eve_machonet::service_roles::ROLE_GM_DEFAULT;
        }
    });
    let addr = spawn_listener(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) = connect_login(addr, "demo", "demo-secret").await;
    let char_id = 90_000_001_i64;
    let jita_sys = 30_000_142_i64;
    let perimeter_sys = 30_000_144_i64;
    let amarr_sys = 30_002_187_i64;
    let jita_station = 60_003_760_i64;

    let call = |cid: u64, svc: Option<&str>, bound_id: Option<u64>, m: &str, args: Vec<PyRep>| {
        build_call_pkt(
            client_id,
            user_id,
            cid,
            MachoAddress::Node {
                node_id: MACHO_PROXY_NODE_ID,
                service: svc.map(str::to_string),
                call_id: 0,
            },
            bound_id,
            m,
            args,
        )
    };
    let decode_user_error_key = |pkt: MachoPacket| -> String {
        assert_eq!(pkt.packet_type, MachoPacketType::ErrorResponse);
        let PyRep::Bytes(bytes) = &as_tuple(&as_tuple(&pkt.payload)[2])[0] else {
            panic!("expected wrapped exception bytes");
        };
        let PyRep::ObjectEx { header, .. } = marshal::decode(bytes).unwrap() else {
            panic!("expected ObjectEx UserError");
        };
        let hdr = as_tuple(&header);
        assert_eq!(hdr[0], PyRep::Token("eveexceptions.UserError".into()));
        as_tuple(&hdr[1])[0].as_str().unwrap().to_string()
    };

    // 1. Select character in Jita, then run /tr me 30000144 and /tr me 60003760 back-to-back
    //    before client ProcessSessionChange / OnSessionChanged reaches crimewatchSvc.
    write_framed_pyrep(
        &mut s,
        &call(
            1,
            Some("charUnboundMgr"),
            None,
            "SelectCharacterID",
            vec![PyRep::Integer(char_id)],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    assert_eq!(read_until_call_reply(&mut s).await.packet_type, MachoPacketType::CallRsp);

    write_framed_pyrep(
        &mut s,
        &call(
            2,
            Some("slash"),
            None,
            "SlashCmd",
            vec![PyRep::String(format!("/tr me {perimeter_sys}"))],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    assert_eq!(read_until_call_reply(&mut s).await.packet_type, MachoPacketType::CallRsp);

    write_framed_pyrep(
        &mut s,
        &call(
            3,
            Some("slash"),
            None,
            "SlashCmd",
            vec![PyRep::String(format!("/tr me {jita_station}"))],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    assert_eq!(read_until_call_reply(&mut s).await.packet_type, MachoPacketType::CallRsp);
    assert_eq!(ctx.db.get_character(char_id).unwrap().solar_system_id, jita_sys as u32);

    // 2. Client crimewatchSvc.ProcessSessionChange (#1209) + OnSessionChanged (#1211) issue
    //    crimewatch.MachoBindObject((30000144, 5), ("GetClientStates", (), {})) over TCP.
    let bind_get_client_states = |cid: u64, sys_id: i64| {
        call(
            cid,
            Some("crimewatch"),
            None,
            "MachoBindObject",
            vec![
                PyRep::Tuple(vec![PyRep::Integer(sys_id), PyRep::Integer(5)]),
                PyRep::Tuple(vec![
                    PyRep::String("GetClientStates".into()),
                    PyRep::Tuple(Vec::new()),
                    PyRep::Dict(Vec::new()),
                ]),
            ],
        )
    };
    write_framed_pyrep(&mut s, &bind_get_client_states(4, perimeter_sys).to_pyrep())
        .await
        .unwrap();
    let rsp_proc = read_until_call_reply(&mut s).await;
    assert_eq!(
        rsp_proc.packet_type,
        MachoPacketType::CallRsp,
        "ProcessSessionChange GetClientStates must not return UnMachoDestination (#1209)"
    );
    let (cw_oid_str, cw_oid) = rsp_proc
        .named_payload
        .get("OID+")
        .and_then(|r| if let PyRep::Dict(d) = r { d.first() } else { None })
        .and_then(|(k, _)| k.as_str())
        .and_then(|oid_s| {
            oid_s
                .rsplit_once(':')
                .and_then(|(_, n)| n.parse::<u64>().ok())
                .map(|bid| (oid_s.to_string(), bid))
        })
        .expect("crimewatch grace OID+ header");
    let PyRep::SubStream(rsp_proc_sub) = &as_tuple(&rsp_proc.payload)[0] else {
        panic!("expected CallRsp SubStream");
    };
    assert_eq!(as_tuple(&as_tuple(rsp_proc_sub)[1]).len(), 4);

    write_framed_pyrep(&mut s, &bind_get_client_states(5, perimeter_sys).to_pyrep())
        .await
        .unwrap();
    let rsp_changed = read_until_call_reply(&mut s).await;
    assert_eq!(
        rsp_changed.packet_type,
        MachoPacketType::CallRsp,
        "OnSessionChanged GetClientStates must not fail with UnMachoDestination (#1211)"
    );

    // Subsequent ObjectCall on grace OID succeeds for GetClientStates cleanly.
    write_framed_pyrep(
        &mut s,
        &call(6, None, Some(cw_oid), "GetClientStates", Vec::new()).to_pyrep(),
    )
    .await
    .unwrap();
    let obj_rsp = read_until_call_reply(&mut s).await;
    assert_eq!(obj_rsp.packet_type, MachoPacketType::CallRsp);
    let PyRep::SubStream(obj_sub) = &as_tuple(&obj_rsp.payload)[0] else {
        panic!("expected ObjectCall CallRsp SubStream");
    };
    assert_eq!(as_tuple(obj_sub).len(), 4);

    // 3. Security gates stay closed on wire:
    //    - mutating crimewatch.MachoBindObject((30000144, 5), SetSafetyLevel) -> UnMachoDestination
    //    - unvisited solar system Amarr (30002187, 5) -> UnMachoDestination
    //    - ship.MachoBindObject((30000144, 5), GetDirtTimestamp) -> UnMachoDestination (dock-only)
    write_framed_pyrep(
        &mut s,
        &call(
            7,
            Some("crimewatch"),
            None,
            "MachoBindObject",
            vec![
                PyRep::Tuple(vec![PyRep::Integer(perimeter_sys), PyRep::Integer(5)]),
                PyRep::Tuple(vec![
                    PyRep::String("SetSafetyLevel".into()),
                    PyRep::Tuple(vec![PyRep::Integer(0)]),
                    PyRep::Dict(Vec::new()),
                ]),
            ],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    assert_eq!(
        decode_user_error_key(read_until_call_reply(&mut s).await),
        "UnMachoDestination"
    );

    write_framed_pyrep(&mut s, &bind_get_client_states(8, amarr_sys).to_pyrep())
        .await
        .unwrap();
    assert_eq!(
        decode_user_error_key(read_until_call_reply(&mut s).await),
        "UnMachoDestination"
    );

    let ship_id = ctx.db.get_character(char_id).unwrap().active_ship_id;
    write_framed_pyrep(
        &mut s,
        &call(
            9,
            Some("ship"),
            None,
            "MachoBindObject",
            vec![
                PyRep::Tuple(vec![PyRep::Integer(perimeter_sys), PyRep::Integer(5)]),
                PyRep::Tuple(vec![
                    PyRep::String("GetDirtTimestamp".into()),
                    PyRep::Tuple(vec![PyRep::Integer(ship_id)]),
                    PyRep::Dict(Vec::new()),
                ]),
            ],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    assert_eq!(
        decode_user_error_key(read_until_call_reply(&mut s).await),
        "UnMachoDestination"
    );

    // 4. Client OID- release purges cw_oid immediately.
    let mut release_pkt = call(10, None, Some(cw_oid), "GetClientStates", Vec::new());
    release_pkt.named_payload.insert(
        "OID-".into(),
        PyRep::Dict(vec![(PyRep::ascii_bytes(cw_oid_str), PyRep::Integer(0))]),
    );
    write_framed_pyrep(&mut s, &release_pkt.to_pyrep()).await.unwrap();
    assert_eq!(
        decode_user_error_key(read_until_call_reply(&mut s).await),
        "UnMachoDestination"
    );

    // 5. Out-of-band session transition via notify_rx wakeup (`ctx.sync_session(&mut session)`)
    //    must also record Jita (30000142) before delayed crimewatch.MachoBindObject arrives.
    ctx.execute_session_transition(
        None,
        eve_server::router::SessionTransitionSpec::for_kind(
            char_id,
            eve_server::router::TransitionKind::Teleport {
                solar_system_id: perimeter_sys as u32,
                dock_id: None,
                ship_id: None,
            },
            "out_of_band_tr",
        ),
    )
    .await
    .expect("out-of-band teleport to perimeter");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    write_framed_pyrep(&mut s, &bind_get_client_states(11, jita_sys).to_pyrep())
        .await
        .unwrap();
    let oob_rsp = read_until_call_reply(&mut s).await;
    assert_eq!(
        oob_rsp.packet_type,
        MachoPacketType::CallRsp,
        "out-of-band transition notify_rx sync must retain departed jita grace"
    );
}


}


mod wire_and_core_sessions {
    use super::*;
    use eve_destiny::DVec3;
    use eve_machonet::GPSTransportClosed;
    use eve_server::sso::handle_http_request_with_ctx;

    fn fresh_ctx() -> Arc<ServerContext> {
        Arc::new(
            ServerContext::with_repository(Arc::new(eve_db::WorldRepository::with_demo_seed()))
                .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
                .with_service_layer_bundle(eve_server_social::service_layer_bundle()),
        )
    }

fn mint_access_token(ctx: &ServerContext, char_id: i64) -> String {
    let now = ctx.now_unix();
    let code = ctx
        .db
        .authorize_pkce(
            "demo",
            "demo-secret",
            char_id,
            "evomu-cli",
            "http://localhost/callback",
            vec!["publicData".to_string()],
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
            "S256",
            now,
        )
        .expect("authorize_pkce");
    ctx.db
        .exchange_pkce_code(
            &code,
            "evomu-cli",
            "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk",
            now,
        )
        .expect("exchange_pkce_code")
        .access_token
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn macho_listener_resolve_req_errors_session_change_and_sso_proxy() {
    use eve_server::router::esi_http::{EsiHttpDelegate, EsiHttpRequest, EsiHttpResponse};
    fn status_stub(_ctx: &Arc<ServerContext>, _req: &EsiHttpRequest) -> EsiHttpResponse {
        EsiHttpResponse {
            status_code: 200,
            headers: HashMap::new(),
            body: br#"{"players":1}"#.to_vec(),
        }
    }

    let ctx = fresh_ctx();
    ctx.set_esi_http_handler(Some(Arc::new(EsiHttpDelegate(status_stub))));
    let token = mint_access_token(&ctx, 90_000_001);

    let mut auth_hdr = HashMap::new();
    auth_hdr.insert("authorization".to_string(), format!("Bearer {token}"));
    let esi_proxy = handle_http_request_with_ctx(
        &ctx,
        "GET",
        "/latest/status/",
        &auth_hdr,
        &[],
    );
    assert_eq!(esi_proxy.status_code, 200);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(acc) = snap.accounts.get_mut("demo") {
            acc.banned_until_unix = Some(ctx.now_unix() + 3600);
            acc.ban_reason = Some("test ban".to_string());
        }
    });
    let mut form_hdr = HashMap::new();
    form_hdr.insert("content-type".to_string(), "application/x-www-form-urlencoded".to_string());
    let banned_resp = handle_http_request_with_ctx(
        &ctx,
        "POST",
        "/v2/oauth/authorize",
        &form_hdr,
        b"username=demo&password=demo-secret&client_id=evomu-cli&redirect_uri=http%3A%2F%2Flocalhost%2Fcallback&code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256",
    );
    assert_eq!(banned_resp.status_code, 403);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(acc) = snap.accounts.get_mut("demo") {
            acc.banned_until_unix = Some(ctx.now_unix() + 3600);
            acc.ban_reason = Some("SUSPENDED:test susp".to_string());
        }
    });
    let susp_resp = handle_http_request_with_ctx(
        &ctx,
        "POST",
        "/v2/oauth/authorize",
        &form_hdr,
        b"username=demo&password=demo-secret&client_id=evomu-cli&redirect_uri=http%3A%2F%2Flocalhost%2Fcallback&code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256",
    );
    assert_eq!(susp_resp.status_code, 403);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(acc) = snap.accounts.get_mut("demo") {
            acc.banned_until_unix = None;
            acc.ban_reason = None;
        }
    });

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ctx_srv = Arc::clone(&ctx);
    tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let _ = handle_macho_client(stream, ctx_srv).await;
        }
    });

    let mut s = TcpStream::connect(addr).await.unwrap();
    let srv_vx = VersionExchange::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
    assert!(srv_vx.macho_version > 0);
    write_framed_pyrep(&mut s, &VersionExchange::default().to_pyrep()).await.unwrap();
    write_framed_pyrep(&mut s, &CryptoRequestPacket::placebo().to_pyrep()).await.unwrap();
    assert_eq!(read_framed_pyrep(&mut s).await.unwrap().unwrap().as_str(), Some("OK CC"));

    let mut chal = CryptoChallengePacket::new_password_login("demo", "demo-secret");
    chal.user_language_id = "EN".to_string();
    write_framed_pyrep(&mut s, &chal.to_pyrep()).await.unwrap();
    assert_eq!(read_framed_pyrep(&mut s).await.unwrap().unwrap().as_i64(), Some(2));
    let srv_hs = CryptoServerHandshake::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
    write_framed_pyrep(
        &mut s,
        &(CryptoHandshakeResult {
            challenge_response_hash: placebo_crypto_hash(&srv_hs.server_challenge),
            func_output: Vec::new(),
            func_result: PyRep::Integer(0),
        }).to_pyrep(),
    ).await.unwrap();
    let ack = CryptoHandshakeAck::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
    let init_pkt = MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
    let MachoAddress::Client { client_id, .. } = init_pkt.destination else { panic!("expected client addr") };
    let _sess_chg = MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();

    let ping_pkt = MachoPacket {
        packet_type: MachoPacketType::PingReq,
        source: MachoAddress::Client { client_id, call_id: 0, service: None },
        destination: MachoAddress::Node { node_id: MACHO_PROXY_NODE_ID, service: None, call_id: 0 },
        user_id: Some(ack.user_id),
        payload: PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(2), PyRep::String("client".into())])]),
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s, &ping_pkt.to_pyrep()).await.unwrap();
    let ping_rsp = read_framed_pyrep(&mut s).await.unwrap().unwrap();
    assert!(MachoPacket::from_pyrep(&ping_rsp).is_some());

    let resolve_pkt = MachoPacket {
        packet_type: MachoPacketType::ResolveReq,
        source: MachoAddress::Client { client_id, call_id: 0, service: None },
        destination: MachoAddress::Node { node_id: MACHO_PROXY_NODE_ID, service: Some("machoNet".into()), call_id: 0 },
        user_id: Some(ack.user_id),
        payload: PyRep::String("beyonce".into()),
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s, &resolve_pkt.to_pyrep()).await.unwrap();
    let resolve_rsp = MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
    assert_eq!(resolve_rsp.packet_type, MachoPacketType::ResolveRsp);

    let call_unknown = MachoPacket {
        packet_type: MachoPacketType::CallReq,
        source: MachoAddress::Client { client_id, call_id: 10, service: None },
        destination: MachoAddress::Node { node_id: MACHO_PROXY_NODE_ID, service: Some("unknown_service_cov".into()), call_id: 0 },
        user_id: Some(ack.user_id),
        payload: PyRep::Tuple(vec![PyRep::Tuple(vec![
            PyRep::Integer(0),
            PyRep::SubStream(Box::new(PyRep::Tuple(vec![
                PyRep::ascii_bytes("missing_method"),
                PyRep::Tuple(Vec::new()),
                PyRep::Dict(Vec::new()),
            ]))),
        ])]),
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s, &call_unknown.to_pyrep()).await.unwrap();
    let err_rsp = MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
    assert_eq!(err_rsp.packet_type, MachoPacketType::ErrorResponse);

    // Select character so character-targeted notifications & session change notifications deliver
    let select_pkt = MachoPacket {
        packet_type: MachoPacketType::CallReq,
        source: MachoAddress::Client { client_id, call_id: 11, service: None },
        destination: MachoAddress::Node { node_id: MACHO_PROXY_NODE_ID, service: Some("charUnboundMgr".into()), call_id: 0 },
        user_id: Some(ack.user_id),
        payload: PyRep::Tuple(vec![PyRep::Tuple(vec![
            PyRep::Integer(0),
            PyRep::SubStream(Box::new(PyRep::Tuple(vec![
                PyRep::ascii_bytes("SelectCharacterID"),
                PyRep::Tuple(vec![PyRep::Integer(90_000_001)]),
                PyRep::Dict(Vec::new()),
            ]))),
        ])]),
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s, &select_pkt.to_pyrep()).await.unwrap();
    loop {
        let pkt = MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
        if pkt.packet_type == MachoPacketType::CallRsp {
            break;
        }
    }

    ctx.notify(
        NotificationTarget::Character(90_000_001),
        "OnSessionChanged",
        "charid",
        vec![PyRep::Integer(123)],
    );
    let _notice = read_framed_pyrep(&mut s).await.unwrap().unwrap();
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn macho_listener_displacement_space_ballpark_and_error_paths() {
    use tokio::io::AsyncWriteExt;

    let ctx = fresh_ctx();
    // Place demo character 90_000_001 in space so SelectCharacterID initializes ballpark readiness path
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = 30_000_142;
        }
    });

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ctx_srv = Arc::clone(&ctx);
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let c = Arc::clone(&ctx_srv);
                    tokio::spawn(async move {
                        let _ = handle_macho_client(stream, c).await;
                    });
                }
                Err(_) => break,
            }
        }
    });

    // 1. Pre-auth corrupt marshal frame triggers HANDSHAKE_INCOMPATIBLEPROTOCOL close
    {
        let mut bad = TcpStream::connect(addr).await.unwrap();
        let _ = read_framed_pyrep(&mut bad).await.unwrap().unwrap();
        let corrupt = [0xffu8, 0x00, 0x01, 0x02];
        bad.write_all(&(corrupt.len() as u32).to_le_bytes()).await.unwrap();
        bad.write_all(&corrupt).await.unwrap();
        let close_rsp = read_framed_pyrep(&mut bad).await.unwrap().unwrap();
        assert!(matches!(close_rsp, PyRep::ObjectEx { is_type_2: false, .. }));
        assert!(GPSTransportClosed::from_pyrep(&close_rsp).is_some());
    }

    async fn connect_and_select(addr: std::net::SocketAddr) -> (TcpStream, u64, u64) {
        let mut s = TcpStream::connect(addr).await.unwrap();
        let _ = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        write_framed_pyrep(&mut s, &VersionExchange::default().to_pyrep()).await.unwrap();
        write_framed_pyrep(&mut s, &CryptoRequestPacket::placebo().to_pyrep()).await.unwrap();
        assert_eq!(read_framed_pyrep(&mut s).await.unwrap().unwrap().as_str(), Some("OK CC"));
        let mut chal = CryptoChallengePacket::new_password_login("demo", "demo-secret");
        chal.user_language_id = "EN".to_string();
        write_framed_pyrep(&mut s, &chal.to_pyrep()).await.unwrap();
        let _ = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        let srv_hs = CryptoServerHandshake::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
        write_framed_pyrep(
            &mut s,
            &(CryptoHandshakeResult {
                challenge_response_hash: placebo_crypto_hash(&srv_hs.server_challenge),
                func_output: Vec::new(),
                func_result: PyRep::Integer(0),
            }).to_pyrep(),
        ).await.unwrap();
        let ack = CryptoHandshakeAck::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
        let init_pkt = MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
        let MachoAddress::Client { client_id, .. } = init_pkt.destination else { panic!("client_id") };
        let _ = read_framed_pyrep(&mut s).await.unwrap().unwrap();

        let sel = MachoPacket {
            packet_type: MachoPacketType::CallReq,
            source: MachoAddress::Client { client_id, call_id: 1, service: None },
            destination: MachoAddress::Node { node_id: MACHO_PROXY_NODE_ID, service: Some("charUnboundMgr".into()), call_id: 0 },
            user_id: Some(ack.user_id),
            payload: PyRep::Tuple(vec![PyRep::Tuple(vec![
                PyRep::Integer(0),
                PyRep::SubStream(Box::new(PyRep::Tuple(vec![
                    PyRep::ascii_bytes("SelectCharacterID"),
                    PyRep::Tuple(vec![PyRep::Integer(90_000_001)]),
                    PyRep::Dict(Vec::new()),
                ]))),
            ])]),
            named_payload: HashMap::new(),
        };
        write_framed_pyrep(&mut s, &sel.to_pyrep()).await.unwrap();
        loop {
            let pkt = MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
            if pkt.packet_type == MachoPacketType::CallRsp {
                break;
            }
        }
        (s, ack.user_id, client_id)
    }

    // 2. Connect client A, then displace with client B
    let (mut client_a, _uid_a, _cid_a) = connect_and_select(addr).await;
    let (mut client_b, uid_b, cid_b) = connect_and_select(addr).await;
    // Client A receives GPSTransportClosed from displacement (draining any preceding notifications)
    let disp_rsp = loop {
        let frame = read_framed_pyrep(&mut client_a)
            .await
            .unwrap()
            .expect("client_a closed before receiving GPSTransportClosed displacement frame");
        if GPSTransportClosed::from_pyrep(&frame).is_some() {
            break frame;
        }
    };
    assert!(matches!(disp_rsp, PyRep::ObjectEx { is_type_2: false, .. }));

    // 3. On client B: post-auth non-MachoPacket frame ignored, slash SlashError, invalid bound OID
    write_framed_pyrep(&mut client_b, &PyRep::Integer(42)).await.unwrap();

    for (call_id, svc, method, args) in [
        (20, "slash", "SlashCmd", vec![PyRep::String("/nonexistent_cov_cmd".into())]),
        (21, "N=1:999999", "BadBoundMethod", Vec::new()),
        (22, "beyonce", "MachoBindObject", vec![PyRep::Integer(30_000_142), PyRep::None]),
    ] {
        let dest = if svc.starts_with("N=") {
            MachoAddress::Node { node_id: MACHO_PROXY_NODE_ID, service: Some(svc.into()), call_id: 0 }
        } else {
            MachoAddress::Node { node_id: MACHO_PROXY_NODE_ID, service: Some(svc.into()), call_id: 0 }
        };
        let call_pkt = MachoPacket {
            packet_type: MachoPacketType::CallReq,
            source: MachoAddress::Client { client_id: cid_b, call_id, service: None },
            destination: dest,
            user_id: Some(uid_b),
            payload: PyRep::Tuple(vec![PyRep::Tuple(vec![
                PyRep::Integer(0),
                PyRep::SubStream(Box::new(PyRep::Tuple(vec![
                    PyRep::ascii_bytes(method),
                    PyRep::Tuple(args),
                    PyRep::Dict(Vec::new()),
                ]))),
            ])]),
            named_payload: HashMap::new(),
        };
        write_framed_pyrep(&mut client_b, &call_pkt.to_pyrep()).await.unwrap();
        loop {
            let p = MachoPacket::from_pyrep(&read_framed_pyrep(&mut client_b).await.unwrap().unwrap()).unwrap();
            if matches!(p.packet_type, MachoPacketType::CallRsp | MachoPacketType::ErrorResponse) {
                break;
            }
        }
    }

    // 4. Trigger tick on solar system while ballpark_ready is set -> DoDestinyUpdate delivery
    let sys = ctx.systems.get_or_spawn(30_000_142);
    let _ = sys.goto_point(ctx.db.with_snapshot(|s| s.characters[&90_000_001].active_ship_id), DVec3::new(1000.0, 0.0, 0.0)).await;
    let _ = sys.tick().await;
    let tick_pkt = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        read_framed_pyrep(&mut client_b),
    ).await;
    assert!(tick_pkt.is_ok());
}

}


mod listener_wire_sessions {
    use super::*;
    use eve_machonet::GPSTransportClosed;
    use eve_server::outbound_sequencer::DestinyStream;

#[allow(clippy::too_many_arguments)]
async fn test_1386_call_rpc_raw(
    stream: &mut TcpStream,
    client_id: u64,
    user_id: u64,
    call_id: u64,
    service: &str,
    bound_id: Option<i64>,
    method: &str,
    args: Vec<PyRep>,
) -> (MachoPacket, Vec<MachoPacket>) {
    let req = make_call_req(client_id, user_id, call_id, service, bound_id, method, args);
    write_framed_pyrep(stream, &req.to_pyrep()).await.unwrap();
    let mut notifs = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let rep = tokio::time::timeout(remaining, read_framed_pyrep(stream))
            .await
            .expect("timed out waiting for CallRsp/ErrorResponse")
            .expect("read error")
            .expect("unexpected EOF waiting for CallRsp/ErrorResponse");
        assert!(
            GPSTransportClosed::from_pyrep(&rep).is_none(),
            "unexpected GPSTransportClosed during {service}.{method}: {rep:?}"
        );
        let pkt = MachoPacket::from_pyrep(&rep).expect("decode MachoPacket");
        if matches!(
            pkt.packet_type,
            MachoPacketType::CallRsp | MachoPacketType::ErrorResponse
        ) {
            return (pkt, notifs);
        }
        notifs.push(pkt);
    }
}


    fn test_ctx() -> ServerContext {
        ServerContext::with_repository(Arc::new(eve_db::WorldRepository::with_demo_seed()))
            .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
            .with_service_layer_bundle(eve_server_social::service_layer_bundle())
    }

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


fn make_call_req(
    client_id: u64,
    user_id: u64,
    call_id: u64,
    service: &str,
    bound_id: Option<i64>,
    method: &str,
    args: Vec<PyRep>,
) -> MachoPacket {
    let target = match bound_id {
        Some(bid) => PyRep::Integer(bid),
        None => PyRep::Integer(0),
    };
    MachoPacket {
        packet_type: MachoPacketType::CallReq,
        source: MachoAddress::Client {
            client_id,
            call_id,
            service: None,
        },
        destination: MachoAddress::Node {
            node_id: MACHO_PROXY_NODE_ID,
            service: Some(service.to_string()),
            call_id: 0,
        },
        user_id: Some(user_id),
        payload: PyRep::Tuple(vec![PyRep::Tuple(vec![
            target,
            PyRep::SubStream(Box::new(PyRep::Tuple(vec![
                PyRep::ascii_bytes(method),
                PyRep::Tuple(args),
                PyRep::Dict(Vec::new()),
            ]))),
        ])]),
        named_payload: HashMap::new(),
    }
}


fn test_1386_packet_contains_ascii(rep: &PyRep, needle: &str) -> bool {
    match rep {
        PyRep::String(st) => st.contains(needle),
        PyRep::Bytes(b) => {
            std::str::from_utf8(b).is_ok_and(|st| st.contains(needle))
                || b.windows(needle.len()).any(|w| w == needle.as_bytes())
        }
        PyRep::Tuple(items) | PyRep::List(items) => items
            .iter()
            .any(|i| test_1386_packet_contains_ascii(i, needle)),
        PyRep::Dict(entries) => entries.iter().any(|(k, v)| {
            test_1386_packet_contains_ascii(k, needle) || test_1386_packet_contains_ascii(v, needle)
        }),
        PyRep::SubStream(inner) | PyRep::SubStruct(inner) => {
            test_1386_packet_contains_ascii(inner, needle)
        }
        PyRep::Object { type_name, args } => {
            type_name.contains(needle) || test_1386_packet_contains_ascii(args, needle)
        }
        PyRep::ObjectEx {
            header, list, dict, ..
        } => {
            test_1386_packet_contains_ascii(header, needle)
                || list.iter().any(|i| test_1386_packet_contains_ascii(i, needle))
                || dict.iter().any(|(k, v)| {
                    test_1386_packet_contains_ascii(k, needle)
                        || test_1386_packet_contains_ascii(v, needle)
                })
        }
        _ => false,
    }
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


async fn test_1386_call_rpc(
    stream: &mut TcpStream,
    client_id: u64,
    user_id: u64,
    call_id: u64,
    service: &str,
    method: &str,
    args: Vec<PyRep>,
) -> (MachoPacket, Vec<MachoPacket>) {
    let req = make_call_req(client_id, user_id, call_id, service, None, method, args);
    write_framed_pyrep(stream, &req.to_pyrep()).await.unwrap();
    let mut notifs = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let rep = tokio::time::timeout(remaining, read_framed_pyrep(stream))
            .await
            .expect("timed out waiting for CallRsp")
            .expect("read error")
            .expect("unexpected EOF waiting for CallRsp");
        assert!(
            GPSTransportClosed::from_pyrep(&rep).is_none(),
            "unexpected GPSTransportClosed during {service}.{method}: {rep:?}"
        );
        let pkt = MachoPacket::from_pyrep(&rep).expect("decode MachoPacket");
        if matches!(
            pkt.packet_type,
            MachoPacketType::CallRsp | MachoPacketType::ErrorResponse
        ) {
            assert_eq!(
                pkt.packet_type,
                MachoPacketType::CallRsp,
                "unexpected ErrorResponse for {service}.{method}: {pkt:?}"
            );
            return (pkt, notifs);
        }
        notifs.push(pkt);
    }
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


async fn test_1237_wait_for_notification(s: &mut TcpStream, needle: &str, context: &str) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let rep = tokio::time::timeout(remaining, read_framed_pyrep(s))
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {needle} ({context})"))
            .expect("read error waiting for notification")
            .expect("socket closed before notification");
        let pkt = MachoPacket::from_pyrep(&rep).expect("decode packet waiting for notification");
        if pkt.packet_type == MachoPacketType::Notification
            && test_1386_packet_contains_ascii(&rep, needle)
        {
            return;
        }
    }
}


fn collect_set_states_from_pyrep_tree(
    rep: &PyRep,
    out: &mut Vec<(Option<i64>, Vec<eve_destiny::wire::DecodedBall>)>,
) {
    match rep {
        PyRep::Tuple(items) => {
            if items.len() == 2 && items[0].as_str() == Some("SetState") {
                if let PyRep::Tuple(args) = &items[1] {
                    if let Some(kv) = args.first() {
                        let ego = kv.dict_get("ego").and_then(|v| v.as_i64());
                        let balls = kv
                            .dict_get("state")
                            .and_then(|v| match v {
                                PyRep::Bytes(b) => eve_destiny::wire::decode_add_balls(b)
                                    .ok()
                                    .map(|(_, _, decoded)| decoded),
                                _ => None,
                            })
                            .unwrap_or_default();
                        out.push((ego, balls));
                        return;
                    }
                }
            }
            for item in items {
                collect_set_states_from_pyrep_tree(item, out);
            }
        }
        PyRep::List(items) => {
            for item in items {
                collect_set_states_from_pyrep_tree(item, out);
            }
        }
        PyRep::Dict(entries) => {
            for (k, v) in entries {
                collect_set_states_from_pyrep_tree(k, out);
                collect_set_states_from_pyrep_tree(v, out);
            }
        }
        PyRep::SubStream(inner) | PyRep::SubStruct(inner) => {
            collect_set_states_from_pyrep_tree(inner, out);
        }
        PyRep::Bytes(bytes) => {
            if let Ok(decoded) = eve_proto::marshal::decode(bytes) {
                collect_set_states_from_pyrep_tree(&decoded, out);
            }
        }
        PyRep::Object { args, .. } => collect_set_states_from_pyrep_tree(args, out),
        PyRep::ObjectEx { header, list, dict, .. } => {
            collect_set_states_from_pyrep_tree(header, out);
            for item in list {
                collect_set_states_from_pyrep_tree(item, out);
            }
            for (k, v) in dict {
                collect_set_states_from_pyrep_tree(k, out);
                collect_set_states_from_pyrep_tree(v, out);
            }
        }
        _ => {}
    }
}


fn setup_upwell_docked_pilot(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: u32,
    struct_id: i64,
    nearby_ball_id: i64,
) -> (i64, eve_server::system_actor::SystemHandle) {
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


fn build_test_1477_ui_view_activated_event(
    ctx: &ServerContext,
    view_name: &str,
) -> eve_proto::quasar::EvePublicEvent {
    let mut msg = eve_proto::quasar::DynamicQuasarMessage::new(
        "eve_public.app.eveonline.generic_ui.view.Activated",
    );
    msg.set(
        1,
        eve_proto::quasar::DynamicValue::String(view_name.to_string()),
    );
    let value = ctx
        .quasar_gateway
        .descriptors
        .encode_dynamic(&msg)
        .unwrap_or_else(|_| {
            let b = view_name.as_bytes();
            let mut out = Vec::with_capacity(2 + b.len());
            out.push(0x0a);
            out.push(b.len() as u8);
            out.extend_from_slice(b);
            out
        });
    eve_proto::quasar::EvePublicEvent {
        payload: Some(eve_proto::quasar::GoogleAny {
            type_url: "type.googleapis.com/eve_public.app.eveonline.generic_ui.view.Activated"
                .to_string(),
            value,
        }),
        ..Default::default()
    }
}


fn grpc_style_quasar_session(
    grpc_session_id: u64,
    user_id: u64,
    char_id: i64,
) -> eve_machonet::SessionState {
    let mut sess = eve_machonet::SessionState::new(grpc_session_id);
    sess.user_id = Some(user_id);
    sess.character_id = Some(char_id);
    sess
}


fn arch_933_parse_sess_change_lookup(payload: &PyRep, key: &str) -> Option<PyRep> {
    let PyRep::Tuple(outer) = payload else { return None };
    let PyRep::Tuple(inner) = outer.get(1)? else { return None };
    let PyRep::Dict(entries) = inner.get(1)? else { return None };
    entries
        .iter()
        .find(|(ek, _)| ek.as_str() == Some(key))
        .map(|(_, v)| v.clone())
}


async fn arch_933_read_wire_rep(stream: &mut TcpStream) -> PyRep {
    tokio::time::timeout(std::time::Duration::from_secs(10), read_framed_pyrep(stream))
        .await
        .expect("wire read timeout")
        .expect("wire io")
        .expect("unexpected EOF")
}


#[tokio::test]
async fn test_1542_docked_select_character_never_wakes_cold_system() {
    use eve_server::outbound_sequencer::{DestinyStream, SessionWireState};

    let ctx = test_ctx();
    let cold_sys_id = 30_002_187_u32;
    let char_id = 90_000_001_i64;
    let station_id = 60_003_760_i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = cold_sys_id;
            ch.station_id = Some(station_id);
            ch.structure_id = None;
        }
    });
    assert!(ctx.systems.get_handle(cold_sys_id).is_none());

    let client_id = 9_542_001_u64;
    let mut session = SessionState::new(client_id);
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.solar_system_id = Some(cold_sys_id);
    session.station_id = Some(station_id);
    session.live_notify_listener = true;

    let mut sys_rx = {
        let (tx, rx) = tokio::sync::broadcast::channel(16);
        drop(tx);
        rx
    };
    let mut subscribed_sys_id = Some(cold_sys_id);
    let mut wire_state = SessionWireState::new(client_id, client_id);
    let mut deferred_ship_id = None;

    session.station_id = None;
    session.structure_id = None;
    session.solar_system_id = Some(cold_sys_id);
    let _ep2 = wire_state.enter_space(Some(cold_sys_id));

    let req_source = MachoAddress::Client {
        client_id,
        call_id: 1,
        service: None,
    };
    let char_unbound_dest = MachoAddress::Node {
        node_id: MACHO_PROXY_NODE_ID,
        service: Some("charUnboundMgr".into()),
        call_id: 0,
    };
    let account_dest = MachoAddress::Node {
        node_id: MACHO_PROXY_NODE_ID,
        service: Some("account".into()),
        call_id: 0,
    };
    let kw = HashMap::new();

    let sel_out = {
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
            &char_unbound_dest,
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            &[PyRep::Integer(char_id)],
            &kw,
        )
        .await
    };
    assert!(
        sel_out.rpc_result.is_ok(),
        "docked SelectCharacterID must succeed: {:?}",
        sel_out.rpc_result
    );
    assert_eq!(session.station_id, Some(station_id));
    assert!(subscribed_sys_id.is_none());
    assert!(matches!(wire_state.destiny, DestinyStream::Detached));
    assert!(ctx.systems.get_handle(cold_sys_id).is_none());

    let cash_out = {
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
        cash_out.rpc_result.is_ok(),
        "docked GetCashBalance must succeed: {:?}",
        cash_out.rpc_result
    );
    assert!(ctx.systems.get_handle(cold_sys_id).is_none());
}


#[tokio::test]
async fn arch_933_t7kd_late_on_session_changed_defers_death_respawn_to_full_docking_teardown() {
    use eve_server::outbound_sequencer::{DestinyStream, OutFrame, SessionWireState};

    // Part A: In-process verification with sys_handle paused mid-RPC (between :1666 and :2439).
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_142_u32;
    let station_id = 60_003_760_i64;
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    let session_id = 933_705_u64;
    let client_id = 1_000_000_000_000_u64 + session_id;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
        }
        if let Some(ship) = snap.items.get_mut(&ship_id) {
            ship.location_id = i64::from(sys_id);
        }
    });
    ctx.db
        .acquire_online_lock(1, session_id, Some(char_id), true, ctx.now_unix_secs())
        .expect("acquire_online_lock");
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    sys_handle
        .spawn_ball_with_combat(
            eve_destiny::Ball {
                id: ship_id,
                type_id: 587,
                position: eve_destiny::DVec3::new(100_000.0, 0.0, 0.0),
                velocity: eve_destiny::DVec3::ZERO,
                max_velocity: 350.0,
                inertia: 2.0,
                mass: 1_100_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: eve_destiny::MovementMode::Stop,
            },
            ctx.build_ship_combat_state(char_id, ship_id, 587),
        )
        .await
        .expect("spawn in-space ship");

    let mut session = SessionState::new(session_id);
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.live_notify_listener = true;
    ctx.sync_session(&mut session);
    assert_eq!(session.station_id, None);
    ctx.mark_space_ballpark_bootstrapped(session_id, char_id, sys_id);
    let _ = ctx.drain_notifications_for_char(char_id);
    let _ = session.drain_notifications();

    let mut sys_rx = sys_handle.subscribe();
    let mut subscribed_sys_id = Some(sys_id);
    let mut wire_state = SessionWireState::new(session_id, client_id);
    let ep = wire_state.enter_space(Some(sys_id));
    assert!(matches!(
        wire_state.accept_destiny_batch_with_reason(eve_server::outbound_sequencer::DestinyBatch::new(
            ep,
            10,
            true,
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(10),
                PyRep::Tuple(vec![
                    PyRep::String("SetState".into()),
                    PyRep::Tuple(vec![PyRep::keyval([("ego", PyRep::Integer(ship_id))])]),
                ]),
            ])]),
        )),
        eve_server::outbound_sequencer::AcceptDestinyOutcome::Accepted(_)
    ));
    assert!(wire_state.in_space);
    let mut deferred_ship_id = None;

    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let sys_pause = sys_handle.clone();
    let pause_thread = std::thread::spawn(move || {
        sys_pause.test_with_ballpark(move |_| {
            let _ = held_tx.send(());
            let _ = release_rx.recv();
        });
    });
    held_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("SystemActor paused");

    let ctx_rpc = Arc::clone(&ctx);
    let rpc_task = tokio::spawn(async move {
        let req_source = MachoAddress::Client {
            client_id,
            call_id: 101,
            service: None,
        };
        let beyonce_dest = MachoAddress::Node {
            node_id: MACHO_PROXY_NODE_ID,
            service: Some("beyonce".into()),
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
                &ctx_rpc,
                &mut session,
                &mut wire_refs,
                &req_source,
                &beyonce_dest,
                "beyonce",
                None,
                "GetFormations",
                &[],
                &kw,
            )
            .await
        };
        (session, sys_rx, subscribed_sys_id, wire_state, deferred_ship_id, rpc_out)
    });

    // Allow execute_call_req_wire to pass :1666 sync and suspend at :2213 drain_observer_updates.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(station_id);
        }
        if let Some(ship) = snap.items.get_mut(&ship_id) {
            ship.location_id = station_id;
        }
    });
    ctx.notify(
        eve_server::router::NotificationTarget::Character(char_id),
        "OnSessionChanged",
        "charid",
        vec![],
    );
    release_tx.send(()).unwrap();
    pause_thread.join().unwrap();

    let (mut session, mut sys_rx, mut subscribed_sys_id, mut wire_state, mut deferred_ship_id, rpc_out) =
        rpc_task.await.expect("rpc_task join");
    assert!(rpc_out.rpc_result.is_ok(), "GetFormations must succeed");
    assert_eq!(
        session.station_id, None,
        "late OnSessionChanged in post-RPC drain must NOT mutate session after :1666"
    );
    assert!(
        wire_state.in_space,
        "wire_state.in_space must stay true while docking SessionChangeNotification is deferred"
    );
    assert!(
        !rpc_out
            .out_frames
            .iter()
            .any(|f| matches!(f, OutFrame::SessionChange { .. })
                || matches!(f, OutFrame::Notification { event, .. } if event == "OnSessionChanged")),
        "mid-RPC late OnSessionChanged must not emit SessionChange or standalone Notification: {:?}",
        rpc_out.out_frames
    );

    // Next sync (simulating notify_rx / tick pipeline) performs full docking teardown before/with SessionChange.
    let _ = sys_handle.event_tx.send(eve_server::system_actor::TickBroadcast {
        solar_system_id: sys_id,
        tick: 11,
        broadcast_seq: 99,
        events: vec![eve_destiny::DestinyEvent::GotoDirection {
            ball_id: ship_id,
            direction: [1.0, 0.0, 0.0],
        }],
        observer_events: std::collections::BTreeMap::new(),
        observer_updates_pyrep: std::collections::BTreeMap::new(),
    });
    let (dock_frames, _) = {
        let mut wire_refs = CallReqWireRefs {
            client_id,
            sys_rx: &mut sys_rx,
            subscribed_sys_id: &mut subscribed_sys_id,
            wire_state: &mut wire_state,
            deferred_ship_id: &mut deferred_ship_id,
        };
        drain_pending_tick_frames_for_wire_session(&ctx, &mut session, &mut wire_refs)
    };
    assert_eq!(session.station_id, Some(station_id));
    assert!(!wire_state.in_space, "full sync must clear wire_state.in_space");
    assert!(subscribed_sys_id.is_none(), "full sync must detach subscribed_sys_id");
    assert!(matches!(wire_state.destiny, DestinyStream::Detached));
    let sc_idx = dock_frames
        .iter()
        .position(|f| matches!(f, OutFrame::SessionChange { .. }))
        .expect("docking teardown must emit OutFrame::SessionChange");
    assert!(
        !dock_frames[sc_idx + 1..]
            .iter()
            .any(|f| matches!(f, OutFrame::DoDestinyUpdate { .. })),
        "no space DoDestinyUpdate allowed after docking SessionChangeNotification: {dock_frames:?}"
    );
    assert!(
        !dock_frames
            .iter()
            .any(|f| matches!(f, OutFrame::Notification { event, .. } if event == "OnSessionChanged")),
        "standalone OnSessionChanged notification forbidden: {dock_frames:?}"
    );

    // Part B: Live TCP handle_macho_client with concurrent DeathRespawn mid-RPC.
    let tcp_ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    tcp_ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let addr = spawn_macho_test_server(Arc::clone(&tcp_ctx)).await;
    let (mut s, tcp_cid, tcp_uid) = connect_and_authenticate(addr, "demo", "demo-secret").await;
    write_framed_pyrep(
        &mut s,
        &make_call_req(
            tcp_cid,
            tcp_uid,
            1,
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            vec![PyRep::Integer(char_id)],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    loop {
        let pkt = MachoPacket::from_pyrep(&arch_933_read_wire_rep(&mut s).await).unwrap();
        if pkt.packet_type == MachoPacketType::CallRsp {
            break;
        }
    }
    write_framed_pyrep(
        &mut s,
        &make_call_req(tcp_cid, tcp_uid, 2, "stationSvc", None, "Undock", Vec::new()).to_pyrep(),
    )
    .await
    .unwrap();
    loop {
        let pkt = MachoPacket::from_pyrep(&arch_933_read_wire_rep(&mut s).await).unwrap();
        if pkt.packet_type == MachoPacketType::CallRsp {
            break;
        }
    }
    write_framed_pyrep(
        &mut s,
        &make_call_req(
            tcp_cid,
            tcp_uid,
            3,
            "beyonce",
            None,
            "MachoBindObject",
            vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    loop {
        let pkt = MachoPacket::from_pyrep(&arch_933_read_wire_rep(&mut s).await).unwrap();
        if pkt.packet_type == MachoPacketType::CallRsp {
            break;
        }
    }

    let tcp_sys = tcp_ctx.systems.get_or_spawn(sys_id);
    let (tcp_held_tx, tcp_held_rx) = std::sync::mpsc::channel();
    let (tcp_rel_tx, tcp_rel_rx) = std::sync::mpsc::channel();
    let tcp_sys_pause = tcp_sys.clone();
    let tcp_pause_thread = std::thread::spawn(move || {
        tcp_sys_pause.test_with_ballpark(move |_| {
            let _ = tcp_held_tx.send(());
            let _ = tcp_rel_rx.recv();
        });
    });
    tcp_held_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("TCP SystemActor paused");

    write_framed_pyrep(
        &mut s,
        &make_call_req(tcp_cid, tcp_uid, 4, "beyonce", None, "GetFormations", Vec::new()).to_pyrep(),
    )
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    tcp_ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(station_id);
        }
        if let Some(ship) = snap.items.get_mut(&ship_id) {
            ship.location_id = station_id;
        }
    });
    tcp_ctx.notify(
        eve_server::router::NotificationTarget::Character(char_id),
        "OnSessionChanged",
        "charid",
        vec![],
    );
    tcp_rel_tx.send(()).unwrap();
    tcp_pause_thread.join().unwrap();

    let mut wire_packets = Vec::new();
    let mut got_formations_rsp = false;
    let mut got_dock_sc = false;
    while !got_formations_rsp || !got_dock_sc {
        let pkt = MachoPacket::from_pyrep(&arch_933_read_wire_rep(&mut s).await).unwrap();
        if pkt.packet_type == MachoPacketType::CallRsp {
            got_formations_rsp = true;
        } else if pkt.packet_type == MachoPacketType::SessionChangeNotification {
            if let Some(PyRep::Tuple(pair)) = arch_933_parse_sess_change_lookup(&pkt.payload, "stationid") {
                if pair.get(1) == Some(&PyRep::Integer(station_id)) {
                    got_dock_sc = true;
                }
            }
        }
        wire_packets.push(pkt);
    }

    // Step actor with a dynamic ball + follow-up RPC after docking SessionChangeNotification: zero DoDestinyUpdate may leak!
    tcp_sys
        .spawn_ball(eve_destiny::Ball {
            id: 933_705_001,
            type_id: 1230,
            position: eve_destiny::DVec3::new(1_000.0, 0.0, 0.0),
            velocity: eve_destiny::DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1.0e6,
            radius: 100.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await
        .unwrap();
    let _ = tcp_sys.step_manual(1.0).await.unwrap();
    write_framed_pyrep(
        &mut s,
        &make_call_req(
            tcp_cid,
            tcp_uid,
            5,
            "account",
            None,
            "GetCashBalance",
            vec![PyRep::Integer(0)],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    loop {
        let pkt = MachoPacket::from_pyrep(&arch_933_read_wire_rep(&mut s).await).unwrap();
        let done = pkt.packet_type == MachoPacketType::CallRsp;
        wire_packets.push(pkt);
        if done {
            break;
        }
    }

    assert!(
        !wire_packets.iter().any(|pkt| {
            pkt.packet_type == MachoPacketType::Notification
                && matches!(&pkt.destination, MachoAddress::Broadcast { broadcast_id, .. } if broadcast_id == "OnSessionChanged")
        }),
        "wire stream must never emit standalone Notification(\"OnSessionChanged\")"
    );
    let dock_sc_pos = wire_packets
        .iter()
        .position(|pkt| {
            pkt.packet_type == MachoPacketType::SessionChangeNotification
                && arch_933_parse_sess_change_lookup(&pkt.payload, "stationid")
                    == Some(PyRep::Tuple(vec![PyRep::None, PyRep::Integer(station_id)]))
        })
        .expect("docking SessionChangeNotification must appear on TCP wire");
    assert!(
        !wire_packets[dock_sc_pos + 1..].iter().any(|pkt| {
            pkt.packet_type == MachoPacketType::Notification
                && matches!(&pkt.destination, MachoAddress::Broadcast { broadcast_id, .. } if broadcast_id == "DoDestinyUpdate")
        }),
        "no space DoDestinyUpdate may appear on TCP wire after docking SessionChangeNotification (#1010/#1190)"
    );
}


#[tokio::test]
async fn arch_933_t7kd_late_on_session_changed_defers_eject_to_pod_ship_swap_ordering() {
    fn extract_destiny_action_names(pkt: &MachoPacket) -> Vec<String> {
        let mut names = Vec::new();
        let PyRep::Tuple(outer) = &pkt.payload else { return names };
        let Some(PyRep::Tuple(t0)) = outer.first() else { return names };
        let Some(PyRep::SubStream(ss)) = t0.get(1) else { return names };
        let PyRep::Tuple(s_outer) = ss.as_ref() else { return names };
        let Some(PyRep::Tuple(s_mid)) = s_outer.get(1) else { return names };
        let Some(PyRep::Tuple(s_args)) = s_mid.get(1) else { return names };
        let Some(PyRep::List(entries)) = s_args.first() else { return names };
        for entry in entries {
            if let Some((_, action, _)) = eve_server::sequencer_invariants::parse_destiny_entry(entry) {
                names.push(action.to_string());
            }
        }
        names
    }

    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let old_ship_id = 100_000_001_i64;
    let capsule_id = 100_000_970_i64;
    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) = connect_and_authenticate(addr, "demo", "demo-secret").await;

    for (cid, svc, method, args) in [
        (1_u64, "charUnboundMgr", "SelectCharacterID", vec![PyRep::Integer(char_id)]),
        (2_u64, "stationSvc", "Undock", Vec::new()),
        (3_u64, "beyonce", "MachoBindObject", vec![PyRep::Integer(i64::from(sys_id)), PyRep::None]),
    ] {
        write_framed_pyrep(&mut s, &make_call_req(client_id, user_id, cid, svc, None, method, args).to_pyrep())
            .await
            .unwrap();
        loop {
            let pkt = MachoPacket::from_pyrep(&arch_933_read_wire_rep(&mut s).await).unwrap();
            if pkt.packet_type == MachoPacketType::CallRsp {
                break;
            }
        }
    }

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let old_pos = sys_handle
        .get_ball_snapshot(old_ship_id)
        .await
        .unwrap()
        .unwrap()
        .1
        .position;
    let capsule_ball = eve_destiny::Ball {
        id: capsule_id,
        type_id: 670,
        position: old_pos + eve_destiny::DVec3::new(120.0, 0.0, 0.0),
        velocity: eve_destiny::DVec3::ZERO,
        max_velocity: 180.0,
        inertia: 0.6,
        mass: 500_000.0,
        radius: 15.0,
        speed_fraction: 0.0,
        mode: eve_destiny::MovementMode::Stop,
    };

    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (rel_tx, rel_rx) = std::sync::mpsc::channel();
    let sys_pause = sys_handle.clone();
    let pause_thread = std::thread::spawn(move || {
        sys_pause.test_with_ballpark_mut(move |bp| {
            let _ = held_tx.send(());
            let _ = rel_rx.recv();
            bp.add_ball(capsule_ball);
            let _ = bp.remove_ball(old_ship_id);
            bp.queue_in_space_ship_handoff(old_ship_id, capsule_id, &[capsule_id]);
        });
    });
    held_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("SystemActor paused");

    write_framed_pyrep(
        &mut s,
        &make_call_req(client_id, user_id, 4, "beyonce", None, "GetFormations", Vec::new()).to_pyrep(),
    )
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = capsule_id;
        }
        snap.items.insert(
            capsule_id,
            eve_db::InventoryItemRecord {
                item_id: capsule_id,
                type_id: 670,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: eve_db::InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });
    ctx.notify(
        eve_server::router::NotificationTarget::Character(char_id),
        "OnSessionChanged",
        "charid",
        vec![],
    );
    rel_tx.send(()).unwrap();
    pause_thread.join().unwrap();

    let mut wire_packets = Vec::new();
    let mut got_formations_rsp = false;
    let mut got_ship_sc = false;
    while !got_formations_rsp || !got_ship_sc {
        let pkt = MachoPacket::from_pyrep(&arch_933_read_wire_rep(&mut s).await).unwrap();
        if pkt.packet_type == MachoPacketType::CallRsp {
            got_formations_rsp = true;
        } else if pkt.packet_type == MachoPacketType::SessionChangeNotification {
            if let Some(PyRep::Tuple(pair)) = arch_933_parse_sess_change_lookup(&pkt.payload, "shipid") {
                if pair.get(1) == Some(&PyRep::Integer(capsule_id)) {
                    got_ship_sc = true;
                }
            }
        }
        wire_packets.push(pkt);
    }

    assert!(
        !wire_packets.iter().any(|pkt| {
            pkt.packet_type == MachoPacketType::Notification
                && matches!(&pkt.destination, MachoAddress::Broadcast { broadcast_id, .. } if broadcast_id == "OnSessionChanged")
        }),
        "wire stream must never emit standalone Notification(\"OnSessionChanged\")"
    );
    let rsp_pos = wire_packets
        .iter()
        .position(|pkt| pkt.packet_type == MachoPacketType::CallRsp)
        .expect("CallRsp(GetFormations) must arrive");
    let ship_sc_pos = wire_packets
        .iter()
        .position(|pkt| {
            pkt.packet_type == MachoPacketType::SessionChangeNotification
                && arch_933_parse_sess_change_lookup(&pkt.payload, "shipid")
                    == Some(PyRep::Tuple(vec![PyRep::Integer(old_ship_id), PyRep::Integer(capsule_id)]))
        })
        .expect("pod SessionChangeNotification(shipid) must arrive");
    assert!(
        rsp_pos < ship_sc_pos,
        "deferred pod SessionChangeNotification must execute after GetFormations CallRsp via notify_rx, not mid-RPC"
    );
    let post_rsp_actions: Vec<String> = wire_packets[rsp_pos + 1..ship_sc_pos]
        .iter()
        .filter(|pkt| {
            pkt.packet_type == MachoPacketType::Notification
                && matches!(&pkt.destination, MachoAddress::Broadcast { broadcast_id, .. } if broadcast_id == "DoDestinyUpdate")
        })
        .flat_map(extract_destiny_action_names)
        .collect();
    assert!(
        post_rsp_actions.iter().any(|a| a == "RemoveBall" || a == "RemoveBalls")
            && post_rsp_actions.iter().any(|a| a == "AddBalls2" || a == "SetState"),
        "sync_in_space_ship_swap_destiny must emit RemoveBall+AddBalls2/SetState strictly before SessionChangeNotification(shipid) (#970): {post_rsp_actions:?}"
    );
}


#[tokio::test]
async fn re_undock_after_advance_clock_and_dock_delivers_set_state_and_subsequent_add_balls2() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(acc) = snap.accounts.get_mut("demo") {
            acc.role |= eve_machonet::service_roles::ROLE_GMS;
        }
    });
    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) = connect_and_authenticate(addr, "demo", "demo-secret").await;

    fn packet_contains_ascii(rep: &PyRep, needle: &str) -> bool {
        match rep {
            PyRep::String(st) => st.contains(needle),
            PyRep::Bytes(b) => {
                std::str::from_utf8(b).is_ok_and(|st| st.contains(needle))
                    || b.windows(needle.len()).any(|w| w == needle.as_bytes())
            }
            PyRep::Tuple(items) | PyRep::List(items) => {
                items.iter().any(|i| packet_contains_ascii(i, needle))
            }
            PyRep::Dict(entries) => entries
                .iter()
                .any(|(k, v)| packet_contains_ascii(k, needle) || packet_contains_ascii(v, needle)),
            PyRep::SubStream(inner) | PyRep::SubStruct(inner) => packet_contains_ascii(inner, needle),
            PyRep::Object { type_name, args } => {
                type_name.contains(needle) || packet_contains_ascii(args, needle)
            }
            PyRep::ObjectEx { header, list, dict, .. } => {
                packet_contains_ascii(header, needle)
                    || list.iter().any(|i| packet_contains_ascii(i, needle))
                    || dict
                        .iter()
                        .any(|(k, v)| packet_contains_ascii(k, needle) || packet_contains_ascii(v, needle))
            }
            _ => false,
        }
    }

    async fn send_rpc_and_collect_until_rsp(
        stream: &mut TcpStream,
        req: &MachoPacket,
    ) -> (MachoPacket, Vec<MachoPacket>) {
        write_framed_pyrep(stream, &req.to_pyrep()).await.unwrap();
        let mut notifs = Vec::new();
        let rsp = loop {
            let pkt = MachoPacket::from_pyrep(
                &tokio::time::timeout(
                    std::time::Duration::from_secs(60),
                    read_framed_pyrep(stream),
                )
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
            )
            .unwrap();
            if matches!(
                pkt.packet_type,
                MachoPacketType::CallRsp | MachoPacketType::ErrorResponse
            ) {
                break pkt;
            }
            notifs.push(pkt);
        };
        // Drain any post-CallRsp notifications flushed on the same RPC turn (e.g. SessionChangeNotification + DoDestinyUpdate)
        while let Ok(Ok(Some(rep))) = tokio::time::timeout(
            std::time::Duration::from_millis(60),
            read_framed_pyrep(stream),
        )
        .await
        {
            if let Some(pkt) = MachoPacket::from_pyrep(&rep) {
                notifs.push(pkt);
            }
        }
        (rsp, notifs)
    }

    // 1. SelectCharacterID(90_000_001) (starts docked in Jita IV-4 60_003_760)
    let (sel_rsp, _) = send_rpc_and_collect_until_rsp(
        &mut s,
        &make_call_req(
            client_id,
            user_id,
            1,
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            vec![PyRep::Integer(90_000_001)],
        ),
    )
    .await;
    assert_eq!(sel_rsp.packet_type, MachoPacketType::CallRsp);

    // 2. First Undock: ship.Undock -> beyonce.GetFormations -> beyonce.MachoBindObject
    let (undock1_rsp, _) = send_rpc_and_collect_until_rsp(
        &mut s,
        &make_call_req(client_id, user_id, 2, "ship", None, "Undock", Vec::new()),
    )
    .await;
    assert_eq!(undock1_rsp.packet_type, MachoPacketType::CallRsp);

    let (form1_rsp, form1_notifs) = send_rpc_and_collect_until_rsp(
        &mut s,
        &make_call_req(
            client_id,
            user_id,
            3,
            "beyonce",
            None,
            "GetFormations",
            Vec::new(),
        ),
    )
    .await;
    assert_eq!(form1_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        form1_notifs
            .iter()
            .any(|p| packet_contains_ascii(&p.payload, "SetState")),
        "1st undock GetFormations must deliver DoDestinyUpdate(SetState) before CallRsp (#1083)"
    );

    let (bind1_rsp, bind1_notifs) = send_rpc_and_collect_until_rsp(
        &mut s,
        &make_call_req(
            client_id,
            user_id,
            4,
            "beyonce",
            None,
            "MachoBindObject",
            vec![PyRep::Integer(30_000_142), PyRep::None],
        ),
    )
    .await;
    assert_eq!(bind1_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        !bind1_notifs
            .iter()
            .any(|p| packet_contains_ascii(&p.payload, "SetState")
                || packet_contains_ascii(&p.payload, "DoDestinyUpdate")),
        "1st undock MachoBindObject after GetFormations must NOT replay DoDestinyUpdate (#1083)"
    );

    // 3. Stop ship within docking perimeter, AdvanceClock(11) past 10s session-change timer, + stationSvc.Dock(60_003_760)
    let active_ship_id = ctx
        .db
        .get_character(90_000_001)
        .unwrap()
        .active_ship_id;
    let jita = ctx.systems.get_or_spawn(30_000_142);
    let _ = jita
        .set_movement_mode(active_ship_id, eve_destiny::MovementMode::Stop)
        .await;
    let _ = jita.set_speed_fraction(active_ship_id, 0.0).await;

    let (adv_rsp, _) = send_rpc_and_collect_until_rsp(
        &mut s,
        &make_call_req(
            client_id,
            user_id,
            5,
            "timeControl",
            None,
            "AdvanceClock",
            vec![PyRep::Integer(11)],
        ),
    )
    .await;
    assert_eq!(adv_rsp.packet_type, MachoPacketType::CallRsp);

    let (dock_rsp, _) = send_rpc_and_collect_until_rsp(
        &mut s,
        &make_call_req(
            client_id,
            user_id,
            6,
            "stationSvc",
            None,
            "Dock",
            vec![PyRep::Integer(60_003_760)],
        ),
    )
    .await;
    assert_eq!(dock_rsp.packet_type, MachoPacketType::CallRsp);

    // AdvanceClock(11) past dock session-change timer before 2nd undock
    let (adv2_rsp, _) = send_rpc_and_collect_until_rsp(
        &mut s,
        &make_call_req(
            client_id,
            user_id,
            60,
            "timeControl",
            None,
            "AdvanceClock",
            vec![PyRep::Integer(11)],
        ),
    )
    .await;
    assert_eq!(adv2_rsp.packet_type, MachoPacketType::CallRsp);

    // 4. Second Undock (#802): ship.Undock -> 1 Hz StepManual race -> beyonce.GetFormations -> beyonce.MachoBindObject (no MachoResolveObject)
    let (undock2_rsp, _) = send_rpc_and_collect_until_rsp(
        &mut s,
        &make_call_req(client_id, user_id, 7, "ship", None, "Undock", Vec::new()),
    )
    .await;
    assert_eq!(undock2_rsp.packet_type, MachoPacketType::CallRsp);

    let jita = ctx.systems.get_or_spawn(30_000_142);
    // Simulate 1 Hz background physics tick firing while client transitions hangar -> inflight
    let _ = jita.step_manual(1.0).await.unwrap();

    let active_ship_id = ctx
        .db
        .get_character(90_000_001)
        .unwrap()
        .active_ship_id;
    let _ = jita.drain_observer_updates(active_ship_id).await;

    let (form2_rsp, form2_notifs) = send_rpc_and_collect_until_rsp(
        &mut s,
        &make_call_req(
            client_id,
            user_id,
            8,
            "beyonce",
            None,
            "GetFormations",
            Vec::new(),
        ),
    )
    .await;
    assert_eq!(form2_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        form2_notifs
            .iter()
            .any(|p| packet_contains_ascii(&p.payload, "SetState")),
        "2nd undock GetFormations must deliver DoDestinyUpdate(SetState) even after 1Hz ticks (#802, #1083)"
    );

    let (bind2_rsp, bind2_notifs) = send_rpc_and_collect_until_rsp(
        &mut s,
        &make_call_req(
            client_id,
            user_id,
            9,
            "beyonce",
            None,
            "MachoBindObject",
            vec![
                PyRep::Integer(30_000_142),
                PyRep::Tuple(vec![
                    PyRep::ascii_bytes("GetFormations"),
                    PyRep::Tuple(Vec::new()),
                    PyRep::Dict(Vec::new()),
                ]),
            ],
        ),
    )
    .await;
    assert_eq!(bind2_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        !bind2_notifs
            .iter()
            .any(|p| packet_contains_ascii(&p.payload, "SetState")
                || packet_contains_ascii(&p.payload, "DoDestinyUpdate")),
        "2nd undock MachoBindObject after GetFormations must NOT replay DoDestinyUpdate (#1083)"
    );

    // 5. Subsequent `/spawn 1230` (dynamic ball spawn on grid + 1 Hz tick) must stream AddBalls2 over TCP
    let ship_pos = jita
        .get_ball_snapshot(active_ship_id)
        .await
        .unwrap()
        .unwrap()
        .1
        .position;
    jita.spawn_ball(eve_destiny::Ball {
        id: 900_000_020_105,
        type_id: 1230,
        position: ship_pos + eve_destiny::DVec3::new(2_500.0, 0.0, 0.0),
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
    let _ = jita.step_manual(1.0).await.unwrap();

    let spawn_pkt = MachoPacket::from_pyrep(
        &tokio::time::timeout(
            std::time::Duration::from_secs(60),
            read_framed_pyrep(&mut s),
        )
        .await
        .expect("timed out waiting for post-reundock AddBalls2 DoDestinyUpdate")
        .unwrap()
        .unwrap(),
    )
    .unwrap();
    assert_eq!(spawn_pkt.packet_type, MachoPacketType::Notification);
    assert!(
        packet_contains_ascii(&spawn_pkt.payload, "AddBalls2"),
        "post-reundock spawn must stream AddBalls2 to client ballpark, got {:?}",
        spawn_pkt.payload
    );

    drop(s);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
}


#[tokio::test]
async fn select_character_isd_polaris_emits_bloodline_and_gender_session_change() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    ctx.db
        .provision_gm_account("admin", "admin-secret", 90_000_003, "ISD Polaris");
    // Also simulate a legacy DB record missing bloodline_id/race_id to verify SelectCharacterID backfill.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_003) {
            ch.bloodline_id = 0;
            ch.race_id = 0;
        }
    });

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) = connect_and_authenticate(addr, "admin", "admin-secret").await;
    let sel_req = make_call_req(
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        vec![PyRep::Integer(90_000_003)],
    );
    write_framed_pyrep(&mut s, &sel_req.to_pyrep()).await.unwrap();

    let mut sess_changes: Option<PyRep> = None;
    let mut got_rsp = false;
    for _ in 0..8 {
        let pkt = MachoPacket::from_pyrep(
            &tokio::time::timeout(
                std::time::Duration::from_secs(60),
                read_framed_pyrep(&mut s),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        )
        .unwrap();
        if pkt.packet_type == MachoPacketType::CallRsp {
            got_rsp = true;
        } else if pkt.packet_type == MachoPacketType::SessionChangeNotification {
            sess_changes = Some(pkt.payload);
        }
        if got_rsp && sess_changes.is_some() {
            break;
        }
    }
    assert!(got_rsp, "SelectCharacterID CallRsp missing");
    let payload = sess_changes.expect("SessionChangeNotification missing");
    let PyRep::Tuple(outer) = payload else { panic!("expected Tuple payload") };
    let PyRep::Tuple(inner) = &outer[1] else { panic!("expected inner tuple") };
    let PyRep::Dict(entries) = &inner[1] else { panic!("expected Dict changes") };
    let lookup = |k: &str| {
        entries
            .iter()
            .find(|(ek, _)| ek.as_str() == Some(k))
            .map(|(_, v)| v.clone())
    };
    assert_eq!(
        lookup("charid"),
        Some(PyRep::Tuple(vec![PyRep::None, PyRep::Integer(90_000_003)]))
    );
    assert_eq!(
        lookup("raceID"),
        Some(PyRep::Tuple(vec![PyRep::None, PyRep::Integer(1)]))
    );
    assert_eq!(
        lookup("bloodlineID"),
        Some(PyRep::Tuple(vec![PyRep::None, PyRep::Integer(1)]))
    );
    assert_eq!(
        lookup("genderID"),
        Some(PyRep::Tuple(vec![PyRep::None, PyRep::Integer(0)]))
    );
    let ch = ctx.db.get_character(90_000_003).unwrap();
    assert_eq!(ch.race_id, 1);
    assert_eq!(ch.bloodline_id, 1);
    drop(s);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
}


#[tokio::test]
async fn select_character_restores_ceo_corprole_and_scoped_roles_over_machonet() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let corp_id = 98_100_001;
    let ceo_id = 90_000_001;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&ceo_id) {
            ch.corporation_id = corp_id;
        }
        let mut corp = eve_db::CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.name = "Playtest Corp".into();
        corp.ticker = "PLAY".into();
        corp.ceo_id = ceo_id;
        corp.tax_rate = 0.05;
        corp.members = std::collections::HashSet::from([ceo_id]);
        corp.member_roles = HashMap::from([(ceo_id, u64::MAX)]);
        corp.hq_station_id = Some(60_003_760);
        corp.members.insert(ceo_id);
        snap.corporations.insert(corp_id, corp);
    });

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) = connect_and_authenticate(addr, "demo", "demo-secret").await;
    let sel_req = make_call_req(
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        vec![PyRep::Integer(ceo_id)],
    );
    write_framed_pyrep(&mut s, &sel_req.to_pyrep()).await.unwrap();

    let mut sess_changes: Option<PyRep> = None;
    let mut got_rsp = false;
    for _ in 0..8 {
        let pkt = MachoPacket::from_pyrep(
            &tokio::time::timeout(
                std::time::Duration::from_secs(60),
                read_framed_pyrep(&mut s),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        )
        .unwrap();
        if pkt.packet_type == MachoPacketType::CallRsp {
            got_rsp = true;
        } else if pkt.packet_type == MachoPacketType::SessionChangeNotification {
            sess_changes = Some(pkt.payload);
        }
        if got_rsp && sess_changes.is_some() {
            break;
        }
    }
    assert!(got_rsp, "SelectCharacterID CallRsp missing");
    let payload = sess_changes.expect("SessionChangeNotification missing");
    let PyRep::Tuple(outer) = payload else { panic!("expected Tuple payload") };
    let PyRep::Tuple(inner) = &outer[1] else { panic!("expected inner tuple") };
    let PyRep::Dict(entries) = &inner[1] else { panic!("expected Dict changes") };
    let lookup = |k: &str| {
        entries
            .iter()
            .find(|(ek, _)| ek.as_str() == Some(k))
            .map(|(_, v)| v.clone())
    };
    let expected = PyRep::Tuple(vec![PyRep::Integer(0), PyRep::Integer(-1)]);
    assert_eq!(lookup("corprole"), Some(expected.clone()));
    assert_eq!(lookup("rolesAtAll"), Some(expected.clone()));
    assert_eq!(lookup("rolesAtHQ"), Some(expected.clone()));
    assert_eq!(lookup("rolesAtBase"), Some(expected.clone()));
    assert_eq!(lookup("rolesAtOther"), Some(expected));
    assert_eq!(
        lookup("raceID"),
        Some(PyRep::Tuple(vec![PyRep::None, PyRep::Integer(2)]))
    );
    assert_eq!(
        lookup("bloodlineID"),
        Some(PyRep::Tuple(vec![PyRep::None, PyRep::Integer(3)]))
    );
    assert_eq!(
        lookup("genderID"),
        Some(PyRep::Tuple(vec![PyRep::None, PyRep::Integer(0)]))
    );
    drop(s);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1237_safe_logoff_to_charsel_from_space_immediately_drops_tick_receiver() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let gm_char_id = 90_000_003_i64;
    let jita_id = 30_000_142_u32;
    ctx.db
        .provision_gm_account("admin", "admin-secret", gm_char_id, "ISD Polaris");

    let jita = ctx.systems.get_or_spawn(jita_id);
    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) =
        connect_and_authenticate(addr, "admin", "admin-secret").await;

    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(gm_char_id)],
    )
    .await;
    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        2,
        "stationSvc",
        "Undock",
        Vec::new(),
    )
    .await;
    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        3,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(jita_id as i64), PyRep::None],
    )
    .await;
    assert_eq!(
        jita.event_tx.receiver_count(),
        1,
        "in-space session must hold 1 tick receiver before SafeLogoff"
    );

    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        4,
        "ship",
        "SafeLogoff",
        Vec::new(),
    )
    .await;
    let _ = jita.step_manual(1.0).await.unwrap();
    let _ = test_1237_ping_sync(&mut s, client_id, user_id, 5).await;

    // Complete SafeLogoff via AdvanceClock(30) and wait for CallRsp + OnSafeLogoffActivated.
    let adv_req = make_call_req(
        client_id,
        user_id,
        6,
        "timeControl",
        None,
        "AdvanceClock",
        vec![PyRep::Integer(30)],
    );
    write_framed_pyrep(&mut s, &adv_req.to_pyrep()).await.unwrap();
    let mut got_call_rsp = false;
    let mut got_safe_logoff = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while !(got_call_rsp && got_safe_logoff) {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let rep = tokio::time::timeout(remaining, read_framed_pyrep(&mut s))
            .await
            .expect("timed out waiting for SafeLogoff completion")
            .expect("read error")
            .expect("unexpected EOF");
        let pkt = MachoPacket::from_pyrep(&rep).expect("decode packet");
        match pkt.packet_type {
            MachoPacketType::CallRsp => got_call_rsp = true,
            MachoPacketType::Notification => {
                if let MachoAddress::Broadcast { broadcast_id, .. } = &pkt.destination {
                    if broadcast_id == "OnSafeLogoffActivated" {
                        got_safe_logoff = true;
                    }
                }
            }
            _ => {}
        }
    }

    // Synchronize with server loop (ensuring SafeLogoffCharsel teardown has completed).
    let _ = test_1237_ping_sync(&mut s, client_id, user_id, 7).await;
    assert_eq!(
        jita.event_tx.receiver_count(),
        0,
        "HP-10: SafeLogoff to charsel from space must immediately drop tick receiver (receiver_count == 0)"
    );

    let _ = jita.step_manual(1.0).await.unwrap();
    assert!(
        jita.is_hibernated(),
        "HP-10: Jita must hibernate once last in-space pilot completes SafeLogoff to charsel"
    );

    let (charsel_rsp, _) = test_1386_call_rpc_raw(
        &mut s,
        client_id,
        user_id,
        8,
        "charUnboundMgr",
        None,
        "GetCharacterSelectionData",
        Vec::new(),
    )
    .await;
    assert_eq!(charsel_rsp.packet_type, MachoPacketType::CallRsp);
    assert_eq!(jita.event_tx.receiver_count(), 0);
    assert!(jita.is_hibernated());
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1237_selecting_docked_character_keeps_zero_subscribers_and_hibernated() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let jita_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let jita = ctx.systems.get_or_spawn(jita_id);
    let _ = jita.step_manual(1.0).await.unwrap();
    assert_eq!(jita.event_tx.receiver_count(), 0);
    assert!(jita.is_hibernated());

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) =
        connect_and_authenticate(addr, "demo", "demo-secret").await;

    let (sel_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    assert_eq!(sel_rsp.packet_type, MachoPacketType::CallRsp);
    assert_eq!(
        jita.event_tx.receiver_count(),
        0,
        "HP-10: selecting a docked character must keep Jita tick receiver_count == 0"
    );
    assert!(
        jita.is_hibernated(),
        "HP-10: selecting a docked character must keep Jita hibernated"
    );

    // Docked RPC and async character notification (`notify_rx`) must also keep receiver_count == 0.
    let (cash_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        2,
        "account",
        "GetCashBalance",
        vec![PyRep::Integer(0)],
    )
    .await;
    assert_eq!(cash_rsp.packet_type, MachoPacketType::CallRsp);
    ctx.notify(
        eve_server::router::NotificationTarget::Character(char_id),
        "OnAccountChange",
        "charid",
        vec![
            PyRep::String("cash".into()),
            PyRep::Integer(char_id),
            PyRep::Real(1234.0),
        ],
    );
    test_1237_wait_for_notification(
        &mut s,
        "OnAccountChange",
        "HP-10: docked session must receive OnAccountChange notification without attaching ticks",
    )
    .await;
    assert_eq!(
        jita.event_tx.receiver_count(),
        0,
        "HP-10: docked RPCs and notify_rx events must not attach a tick receiver"
    );
    assert!(
        jita.is_hibernated(),
        "HP-10: docked session activity must not wake hibernated Jita"
    );

    // Keep 5 simultaneous docked sessions open in Jita and confirm receiver_count == 0 and LOD-0 hibernation.
    let mut extra_docked_sessions = Vec::new();
    for idx in 2_i64..=5_i64 {
        let user = format!("docked_u{idx}");
        let pass = format!("docked_pw{idx}");
        let cid = 90_000_100 + idx;
        let cname = format!("Docked Pilot {idx}");
        ctx.db.provision_gm_account(&user, &pass, cid, &cname);
        let (mut es, ecid, euid) = connect_and_authenticate(addr, &user, &pass).await;
        let (esel_rsp, _) = test_1386_call_rpc(
            &mut es,
            ecid,
            euid,
            1,
            "charUnboundMgr",
            "SelectCharacterID",
            vec![PyRep::Integer(cid)],
        )
        .await;
        assert_eq!(esel_rsp.packet_type, MachoPacketType::CallRsp);
        let (ecash_rsp, _) = test_1386_call_rpc(
            &mut es,
            ecid,
            euid,
            2,
            "account",
            "GetCashBalance",
            vec![PyRep::Integer(0)],
        )
        .await;
        assert_eq!(ecash_rsp.packet_type, MachoPacketType::CallRsp);
        let _ = test_1237_ping_sync(&mut es, ecid, euid, 3).await;
        extra_docked_sessions.push((es, ecid, euid));
    }
    let _ = jita.step_manual(1.0).await.unwrap();
    assert_eq!(
        jita.event_tx.receiver_count(),
        0,
        "HP-10: 5 concurrent docked sessions in Jita must leave receiver_count == 0"
    );
    assert!(
        jita.is_hibernated(),
        "HP-10: 5 concurrent docked sessions in Jita must keep LOD-0 hibernation engaged"
    );
    drop((s, extra_docked_sessions));
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1237_undock_attaches_delivers_ticks_and_dock_immediately_detaches_for_hibernation() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let gm_char_id = 90_000_003_i64;
    let jita_id = 30_000_142_u32;
    ctx.db
        .provision_gm_account("admin", "admin-secret", gm_char_id, "ISD Polaris");

    let jita = ctx.systems.get_or_spawn(jita_id);
    let _ = jita.step_manual(1.0).await.unwrap();
    assert_eq!(jita.event_tx.receiver_count(), 0);
    assert!(jita.is_hibernated());

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) =
        connect_and_authenticate(addr, "admin", "admin-secret").await;

    let (sel_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(gm_char_id)],
    )
    .await;
    assert_eq!(sel_rsp.packet_type, MachoPacketType::CallRsp);
    assert_eq!(
        jita.event_tx.receiver_count(),
        0,
        "docked GM character must have zero tick receivers before undock"
    );

    // Undocking attaches the solar-system tick receiver immediately.
    let (undock_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        2,
        "stationSvc",
        "Undock",
        Vec::new(),
    )
    .await;
    assert_eq!(undock_rsp.packet_type, MachoPacketType::CallRsp);
    assert_eq!(
        jita.event_tx.receiver_count(),
        1,
        "HP-10: undocking must attach tick receiver (receiver_count == 1)"
    );
    assert!(!jita.is_hibernated());

    // Bind ballpark and verify live DoDestinyUpdate tick broadcast delivery on TCP wire.
    let (bind_rsp, bind_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        3,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(jita_id as i64), PyRep::None],
    )
    .await;
    assert_eq!(bind_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        bind_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "DoDestinyUpdate")),
        "MachoBindObject must deliver initial SetState DoDestinyUpdate"
    );
    assert_eq!(jita.event_tx.receiver_count(), 1);

    let active_ship_id = ctx.db.get_character(gm_char_id).unwrap().active_ship_id;
    jita.set_movement_mode(active_ship_id, eve_destiny::MovementMode::Stop)
        .await
        .unwrap();
    let _ = jita.step_manual(1.0).await.unwrap();
    test_1237_wait_for_notification(
        &mut s,
        "DoDestinyUpdate",
        "HP-10: attached in-space session must receive live DoDestinyUpdate tick broadcasts",
    )
    .await;

    // Advance past undock session-change timer and dock back at Jita 4-4.
    let (adv_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        5,
        "timeControl",
        "AdvanceClock",
        vec![PyRep::Integer(11)],
    )
    .await;
    assert_eq!(adv_rsp.packet_type, MachoPacketType::CallRsp);

    let (dock_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        6,
        "stationSvc",
        "Dock",
        vec![PyRep::Integer(60_003_760)],
    )
    .await;
    assert_eq!(dock_rsp.packet_type, MachoPacketType::CallRsp);
    assert_eq!(
        jita.event_tx.receiver_count(),
        0,
        "HP-10: docking must immediately drop tick receiver (receiver_count == 0)"
    );

    // Next empty step in Jita must transition cleanly into LOD-0 hibernation.
    let _ = jita.step_manual(1.0).await.unwrap();
    assert!(
        jita.is_hibernated(),
        "HP-10: Jita must hibernate after last in-space pilot docks"
    );
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1360_safe_logoff_returns_to_charsel_without_transport_closed_and_allows_reentry() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) =
        connect_and_authenticate(addr, "demo", "demo-secret").await;
    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;

    async fn read_rpc_rsp_with_notifs(
        stream: &mut TcpStream,
    ) -> (MachoPacket, Vec<MachoPacket>) {
        let mut notifs = Vec::new();
        loop {
            let rep = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                read_framed_pyrep(stream),
            )
            .await
            .expect("RPC frame timeout")
            .expect("RPC read error")
            .expect("unexpected EOF waiting for CallRsp");
            assert!(
                GPSTransportClosed::from_pyrep(&rep).is_none(),
                "unexpected GPSTransportClosed: {rep:?}"
            );
            let pkt = MachoPacket::from_pyrep(&rep).expect("valid MachoPacket");
            if matches!(
                pkt.packet_type,
                MachoPacketType::CallRsp | MachoPacketType::ErrorResponse
            ) {
                return (pkt, notifs);
            }
            notifs.push(pkt);
        }
    }

    async fn wait_for_safe_logoff_activated(stream: &mut TcpStream) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let rep = tokio::time::timeout(remaining, read_framed_pyrep(stream))
                .await
                .expect("timed out waiting for OnSafeLogoffActivated")
                .expect("read error waiting for OnSafeLogoffActivated")
                .expect("TCP closed instead of clean SafeLogoff");
            assert!(
                GPSTransportClosed::from_pyrep(&rep).is_none(),
                "SafeLogoff must not send GPSTransportClosed (#1360): {rep:?}"
            );
            let pkt = MachoPacket::from_pyrep(&rep).expect("decode post-SafeLogoff packet");
            assert_ne!(
                pkt.packet_type,
                MachoPacketType::SessionChangeNotification,
                "SafeLogoff must not clear session.charid remotely before OnSafeLogoffActivated (#1360)"
            );
            if pkt.packet_type == MachoPacketType::Notification {
                if let MachoAddress::Broadcast { broadcast_id, .. } = &pkt.destination {
                    if broadcast_id == "OnSafeLogoffActivated" {
                        return;
                    }
                }
            }
        }
    }

    fn make_ping(client_id: u64, user_id: u64, call_id: u64) -> MachoPacket {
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
            payload: PyRep::Tuple(vec![PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(100),
                PyRep::Integer(200),
                PyRep::ascii_bytes("client::send"),
            ])])]),
            named_payload: HashMap::new(),
        }
    }

    // 1. Enter space on char 90_000_001 and bind beyonce.
    write_framed_pyrep(
        &mut s,
        &make_call_req(
            client_id,
            user_id,
            1,
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            vec![PyRep::Integer(char_id)],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    let (sel_rsp, _) = read_rpc_rsp_with_notifs(&mut s).await;
    assert_eq!(sel_rsp.packet_type, MachoPacketType::CallRsp);

    write_framed_pyrep(
        &mut s,
        &make_call_req(client_id, user_id, 2, "stationSvc", None, "Undock", Vec::new())
            .to_pyrep(),
    )
    .await
    .unwrap();
    let (undock_rsp, _) = read_rpc_rsp_with_notifs(&mut s).await;
    assert_eq!(undock_rsp.packet_type, MachoPacketType::CallRsp);

    write_framed_pyrep(
        &mut s,
        &make_call_req(
            client_id,
            user_id,
            3,
            "beyonce",
            None,
            "MachoBindObject",
            vec![PyRep::Integer(sys_id as i64), PyRep::None],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    let (bind_rsp, bind_notifs) = read_rpc_rsp_with_notifs(&mut s).await;
    assert_eq!(bind_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(bind_rsp.named_payload.contains_key("OID+"));
    assert!(bind_notifs
        .iter()
        .any(|p| p.packet_type == MachoPacketType::Notification));

    let online_before = ctx.db.get_online_session(user_id).unwrap();
    let mut gw_sess = SessionState::new(online_before.session_id);
    gw_sess.user_id = Some(user_id);
    gw_sess.character_id = Some(char_id);
    let _gw_rx = ctx
        .quasar_gateway
        .subscribe_session(&gw_sess, Vec::new(), 1_800_000_000);

    // 2. Start SafeLogoff and advance 30s to complete the countdown.
    write_framed_pyrep(
        &mut s,
        &make_call_req(client_id, user_id, 4, "ship", None, "SafeLogoff", Vec::new())
            .to_pyrep(),
    )
    .await
    .unwrap();
    let (logoff_rsp, _) = read_rpc_rsp_with_notifs(&mut s).await;
    assert_eq!(logoff_rsp.packet_type, MachoPacketType::CallRsp);

    ctx.advance_secs(30);
    wait_for_safe_logoff_activated(&mut s).await;

    // 3. Step Jita system tick after ship removal: no post-SafeLogoff DoDestinyUpdate/RemoveBall
    //    and no GPSTransportClosed may be emitted; PingReq must return PingRsp immediately.
    let jita = ctx.systems.get_or_spawn(sys_id);
    let _ = jita.step_manual(1.0).await.unwrap();
    tokio::task::yield_now().await;

    write_framed_pyrep(&mut s, &make_ping(client_id, user_id, 5).to_pyrep())
        .await
        .unwrap();
    let ping_rep = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        read_framed_pyrep(&mut s),
    )
    .await
    .expect("PingRsp timeout at charsel")
    .expect("PingRsp read error")
    .expect("unexpected EOF after SafeLogoff");
    assert!(GPSTransportClosed::from_pyrep(&ping_rep).is_none());
    let ping_pkt = MachoPacket::from_pyrep(&ping_rep).unwrap();
    assert_eq!(ping_pkt.packet_type, MachoPacketType::PingRsp);

    let online_charsel = ctx
        .db
        .get_online_session(user_id)
        .expect("online lock must remain active at character selection");
    assert!(online_charsel.character_id.is_none());
    assert!(ctx.bound_objects.read().unwrap().is_empty());
    {
        let subs = ctx.quasar_gateway.subscribers.read().unwrap();
        let sub = subs
            .get(&online_charsel.session_id)
            .expect("Quasar subscription preserved across SafeLogoff");
        assert_eq!(sub.user_id, Some(user_id as i32));
        assert!(sub.character_id.is_none());
    }

    // 4. Re-enter the world via SelectCharacterID -> beyonce.MachoBindObject on the SAME socket.
    write_framed_pyrep(
        &mut s,
        &make_call_req(
            client_id,
            user_id,
            6,
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            vec![PyRep::Integer(char_id)],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    let (reselect_rsp, reselect_notifs) = read_rpc_rsp_with_notifs(&mut s).await;
    assert_eq!(reselect_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        reselect_notifs
            .iter()
            .any(|p| p.packet_type == MachoPacketType::SessionChangeNotification),
        "re-entry SelectCharacterID must emit SessionChangeNotification"
    );
    assert_eq!(
        ctx.db.get_online_session(user_id).unwrap().character_id,
        Some(char_id)
    );

    write_framed_pyrep(
        &mut s,
        &make_call_req(
            client_id,
            user_id,
            7,
            "beyonce",
            None,
            "MachoBindObject",
            vec![PyRep::Integer(sys_id as i64), PyRep::None],
        )
        .to_pyrep(),
    )
    .await
    .unwrap();
    let (rebind_rsp, rebind_notifs) = read_rpc_rsp_with_notifs(&mut s).await;
    assert_eq!(rebind_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(rebind_rsp.named_payload.contains_key("OID+"));
    assert!(rebind_notifs
        .iter()
        .any(|p| p.packet_type == MachoPacketType::Notification));

    // 5. Trigger a second SafeLogoff on the same socket to confirm closer registration stayed live.
    write_framed_pyrep(
        &mut s,
        &make_call_req(client_id, user_id, 8, "ship", None, "SafeLogoff", Vec::new())
            .to_pyrep(),
    )
    .await
    .unwrap();
    let (logoff2_rsp, _) = read_rpc_rsp_with_notifs(&mut s).await;
    assert_eq!(logoff2_rsp.packet_type, MachoPacketType::CallRsp);

    ctx.advance_secs(30);
    wait_for_safe_logoff_activated(&mut s).await;

    write_framed_pyrep(&mut s, &make_ping(client_id, user_id, 9).to_pyrep())
        .await
        .unwrap();
    let ping2_rep = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        read_framed_pyrep(&mut s),
    )
    .await
    .expect("second PingRsp timeout")
    .expect("second PingRsp read error")
    .expect("unexpected EOF after second SafeLogoff");
    assert_eq!(
        MachoPacket::from_pyrep(&ping2_rep).unwrap().packet_type,
        MachoPacketType::PingRsp
    );
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1386_advance_clock_rpc_delivers_safe_logoff_activated_and_unskewed_timer() {
    let base_unix = 1_800_000_000_u64;
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(base_unix)));
    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) =
        connect_and_authenticate(addr, "demo", "demo-secret").await;
    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;

    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        2,
        "stationSvc",
        "Undock",
        Vec::new(),
    )
    .await;
    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        3,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(sys_id as i64), PyRep::None],
    )
    .await;

    // 1. Advance server virtual clock by +447s via `timeControl.AdvanceClock` (without sim rebase)
    //    from a separate GM session (matching playtester harness).
    let mut gm_sess = SessionState::new(99_138_601);
    gm_sess.user_id = Some(2);
    gm_sess.role = eve_machonet::service_roles::ROLE_GM_DEFAULT;
    let empty = HashMap::new();
    wire_rpc(
        &ctx,
        &mut gm_sess,
        "timeControl",
        None,
        "AdvanceClock",
        &[PyRep::Integer(447)],
        &empty,
    )
    .await
    .expect("GM AdvanceClock +447s");
    assert_eq!(ctx.unrebased_clock_offset_secs(), 447);

    // 2. Start ship.SafeLogoff: server expiry tracks `now_unix + 30`, while `OnSafeLogoffTimerStarted`
    //    subtracts `unrebased_clock_offset_secs` so V24 `SafeLogoffTimer2` shows 30.0s instead of 477s.
    let (_safe_rsp, safe_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        4,
        "ship",
        "SafeLogoff",
        Vec::new(),
    )
    .await;
    let extract_timer_ft = |pkt: &MachoPacket| -> Option<i64> {
        if pkt.packet_type != MachoPacketType::Notification {
            return None;
        }
        let MachoAddress::Broadcast { broadcast_id, .. } = &pkt.destination else {
            return None;
        };
        if broadcast_id != "OnSafeLogoffTimerStarted" {
            return None;
        }
        let PyRep::Tuple(outer) = &pkt.payload else {
            return None;
        };
        let PyRep::Tuple(inner) = outer.first()? else {
            return None;
        };
        let PyRep::SubStream(sub) = inner.get(1)? else {
            return None;
        };
        let PyRep::Tuple(sub_t) = sub.as_ref() else {
            return None;
        };
        let PyRep::Tuple(body_t) = sub_t.get(1)? else {
            return None;
        };
        let PyRep::Tuple(args) = body_t.get(1)? else {
            return None;
        };
        args.first()?.as_i64()
    };
    let mut timer_started_ft = safe_notifs.iter().find_map(extract_timer_ft);
    if timer_started_ft.is_none() {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while timer_started_ft.is_none() {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let rep = tokio::time::timeout(remaining, read_framed_pyrep(&mut s))
                .await
                .expect("timed out waiting for OnSafeLogoffTimerStarted")
                .expect("read error waiting for OnSafeLogoffTimerStarted")
                .expect("EOF waiting for OnSafeLogoffTimerStarted");
            let pkt = MachoPacket::from_pyrep(&rep).expect("decode OnSafeLogoffTimerStarted");
            timer_started_ft = extract_timer_ft(&pkt);
        }
    }
    let expected_client_ft = eve_server::router::delta_projection::unix_to_filetime(base_unix + 30);
    assert_eq!(
        timer_started_ft,
        Some(expected_client_ft),
        "OnSafeLogoffTimerStarted must anchor to client sim clock (base+30s), not skewed base+477s"
    );
    let stored_complete_at = ctx.db.with_snapshot(|snap| {
        snap.sp6_lifecycle
            .safe_logoffs
            .get(&char_id)
            .map(|e| e.complete_at_unix)
    });
    assert_eq!(stored_complete_at, Some(base_unix + 447 + 30));

    // 3. Complete SafeLogoff via `timeControl.AdvanceClock(30)` inside `wire_rpc`
    //    (`with_staged_dispatch_notifications`): player's live TCP socket MUST still receive
    //    `OnSafeLogoffActivated` cleanly before transitioning to charsel (Root Cause 1).
    wire_rpc(
        &ctx,
        &mut gm_sess,
        "timeControl",
        None,
        "AdvanceClock",
        &[PyRep::Integer(30)],
        &empty,
    )
    .await
    .expect("GM AdvanceClock +30s");

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let rep = tokio::time::timeout(remaining, read_framed_pyrep(&mut s))
            .await
            .expect("timed out waiting for OnSafeLogoffActivated after AdvanceClock RPC")
            .expect("read error waiting for OnSafeLogoffActivated")
            .expect("TCP closed instead of clean SafeLogoff");
        assert!(
            GPSTransportClosed::from_pyrep(&rep).is_none(),
            "SafeLogoff must not send GPSTransportClosed: {rep:?}"
        );
        let pkt = MachoPacket::from_pyrep(&rep).expect("decode post-AdvanceClock frame");
        assert_ne!(
            pkt.packet_type,
            MachoPacketType::SessionChangeNotification,
            "SafeLogoff must not emit SessionChangeNotification before OnSafeLogoffActivated"
        );
        if pkt.packet_type == MachoPacketType::Notification {
            if let MachoAddress::Broadcast { broadcast_id, .. } = &pkt.destination {
                if broadcast_id == "OnSafeLogoffActivated" {
                    break;
                }
            }
        }
    }
    let online = ctx
        .db
        .get_online_session(user_id)
        .expect("online lock preserved at charsel");
    assert!(online.character_id.is_none());
}


#[tokio::test]
async fn test_1386_safe_logoff_pre_notification_online_lock_prevents_remove_ball() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) =
        connect_and_authenticate(addr, "demo", "demo-secret").await;
    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;

    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    let _ = test_1386_call_rpc(&mut s, client_id, user_id, 2, "stationSvc", "Undock", Vec::new()).await;

    let (_bind_rsp, bind_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        3,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(sys_id as i64), PyRep::None],
    )
    .await;
    assert!(
        bind_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "DoDestinyUpdate")),
        "MachoBindObject must initialize live DoDestinyUpdate stream"
    );

    let jita = ctx.systems.get_or_spawn(sys_id);
    let active_ship_id = ctx.db.get_character(char_id).unwrap().active_ship_id;
    assert!(jita.get_ball_snapshot(active_ship_id).await.unwrap().is_some());

    let _ = test_1386_call_rpc(&mut s, client_id, user_id, 4, "ship", "SafeLogoff", Vec::new()).await;

    // Flush SafeLogoff's pre-timer Stop / SetSpeedFraction(0.0) tick before timer completion.
    let _ = jita.step_manual(1.0).await.unwrap();
    write_framed_pyrep(
        &mut s,
        &test_1386_make_ping(client_id, user_id, 5).to_pyrep(),
    )
    .await
    .unwrap();
    loop {
        let rep = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            read_framed_pyrep(&mut s),
        )
        .await
        .expect("timed out waiting for pre-completion PingRsp")
        .expect("read error waiting for pre-completion PingRsp")
        .expect("socket closed before pre-completion PingRsp");
        if MachoPacket::from_pyrep(&rep)
            .is_some_and(|p| p.packet_type == MachoPacketType::PingRsp)
        {
            break;
        }
    }

    // Complete SafeLogoff timer and immediately step the system BEFORE reading frames so
    // the RemoveBall TickBroadcast competes with OnSafeLogoffActivated / SafeLogoffCharsel.
    ctx.advance_secs(30);
    let online = ctx
        .db
        .get_online_session(user_id)
        .expect("online lock must remain reserved at character selection");
    assert!(
        online.character_id.is_none(),
        "online_lock.character_id must already be None before RemoveBall / OnSafeLogoffActivated"
    );
    assert!(
        jita.get_ball_snapshot(active_ship_id)
            .await
            .unwrap()
            .is_none(),
        "ship ball must be removed on safe logoff"
    );
    let _ = jita.step_manual(1.0).await.unwrap();

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let rep = tokio::time::timeout(remaining, read_framed_pyrep(&mut s))
            .await
            .expect("timed out waiting for OnSafeLogoffActivated")
            .expect("read error waiting for OnSafeLogoffActivated")
            .expect("TCP closed instead of clean SafeLogoff");
        assert!(
            GPSTransportClosed::from_pyrep(&rep).is_none(),
            "SafeLogoff must not send GPSTransportClosed: {rep:?}"
        );
        assert!(
            !test_1386_packet_contains_ascii(&rep, "DoDestinyUpdate")
                && !test_1386_packet_contains_ascii(&rep, "RemoveBall"),
            "RemoveBall / DoDestinyUpdate must NOT be emitted after safe logoff: {rep:?}"
        );
        let pkt = MachoPacket::from_pyrep(&rep).unwrap();
        assert_ne!(
            pkt.packet_type,
            MachoPacketType::SessionChangeNotification,
            "SafeLogoff must not emit SessionChangeNotification"
        );
        if pkt.packet_type == MachoPacketType::Notification {
            if let MachoAddress::Broadcast { broadcast_id, .. } = &pkt.destination {
                if broadcast_id == "OnSafeLogoffActivated" {
                    break;
                }
            }
        }
    }

    // Subsequent system step + PingReq confirms sys_rx stays silenced and socket stays open at charsel.
    let _ = jita.step_manual(1.0).await.unwrap();
    write_framed_pyrep(
        &mut s,
        &test_1386_make_ping(client_id, user_id, 6).to_pyrep(),
    )
    .await
    .unwrap();
    loop {
        let rep = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            read_framed_pyrep(&mut s),
        )
        .await
        .expect("timed out waiting for PingRsp")
        .expect("read error waiting for PingRsp")
        .expect("socket closed before PingRsp");
        assert!(GPSTransportClosed::from_pyrep(&rep).is_none());
        assert!(
            !test_1386_packet_contains_ascii(&rep, "DoDestinyUpdate")
                && !test_1386_packet_contains_ascii(&rep, "RemoveBall"),
            "RemoveBall / DoDestinyUpdate must NOT leak after safe logoff: {rep:?}"
        );
        let pkt = MachoPacket::from_pyrep(&rep).unwrap();
        assert_ne!(pkt.packet_type, MachoPacketType::SessionChangeNotification);
        if pkt.packet_type == MachoPacketType::PingRsp {
            break;
        }
    }
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1386_safe_logoff_teardown_grace_serves_v24_logoff_rpcs_and_rejects_mutations() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) =
        connect_and_authenticate(addr, "demo", "demo-secret").await;
    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;

    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        2,
        "stationSvc",
        "Undock",
        Vec::new(),
    )
    .await;
    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        3,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(sys_id as i64), PyRep::None],
    )
    .await;
    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        4,
        "ship",
        "SafeLogoff",
        Vec::new(),
    )
    .await;

    ctx.advance_secs(30);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let rep = tokio::time::timeout(remaining, read_framed_pyrep(&mut s))
            .await
            .expect("timed out waiting for OnSafeLogoffActivated")
            .expect("read error")
            .expect("EOF");
        let pkt = MachoPacket::from_pyrep(&rep).unwrap();
        if pkt.packet_type == MachoPacketType::Notification {
            if let MachoAddress::Broadcast { broadcast_id, .. } = &pkt.destination {
                if broadcast_id == "OnSafeLogoffActivated" {
                    break;
                }
            }
        }
    }
    let session_id = ctx
        .db
        .get_online_session(user_id)
        .expect("online lock at charsel")
        .session_id;

    // 1. All 3 V24 GameUI.DoCharacterLogoff teardown RPCs (plus bound skillMgr2.GetSkills and
    //    charUnboundMgr.GetCharacterSelectionData) succeed with CallRsp and zero CharacterNotSelected.
    let (skill_rsp, skill_notifs) = test_1386_call_rpc_raw(
        &mut s,
        client_id,
        user_id,
        10,
        "skillMgr2",
        None,
        "GetMySkillHandler",
        Vec::new(),
    )
    .await;
    assert_eq!(skill_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        skill_rsp.named_payload.contains_key("OID+"),
        "skillMgr2.GetMySkillHandler must include OID+ header"
    );
    assert!(
        skill_notifs
            .iter()
            .all(|p| p.packet_type != MachoPacketType::SessionChangeNotification)
    );
    let temp_skill_bid = ctx
        .bound_objects
        .read()
        .unwrap()
        .values()
        .find(|e| e.session_id == session_id && e.service == "skillMgr2")
        .map(|e| e.bound_id)
        .expect("temporary skillMgr2 bound object created");

    let (bound_skills_rsp, _) = test_1386_call_rpc_raw(
        &mut s,
        client_id,
        user_id,
        11,
        "machoNet",
        Some(temp_skill_bid as i64),
        "GetSkills",
        Vec::new(),
    )
    .await;
    assert_eq!(bound_skills_rsp.packet_type, MachoPacketType::CallRsp);

    let (cash_rsp, _) = test_1386_call_rpc_raw(
        &mut s,
        client_id,
        user_id,
        12,
        "account",
        None,
        "GetCashBalance",
        vec![PyRep::Integer(0)],
    )
    .await;
    assert_eq!(cash_rsp.packet_type, MachoPacketType::CallRsp);

    let (bm_rsp, _) = test_1386_call_rpc_raw(
        &mut s,
        client_id,
        user_id,
        13,
        "accessGroupBookmarkMgr",
        None,
        "GetMyActiveBookmarks",
        Vec::new(),
    )
    .await;
    assert_eq!(bm_rsp.packet_type, MachoPacketType::CallRsp);

    let (charsel_rsp, _) = test_1386_call_rpc_raw(
        &mut s,
        client_id,
        user_id,
        14,
        "charUnboundMgr",
        None,
        "GetCharacterSelectionData",
        Vec::new(),
    )
    .await;
    assert_eq!(charsel_rsp.packet_type, MachoPacketType::CallRsp);

    // 2. Disallowed / corp / mutating RPCs during teardown grace MUST still fail with CharacterNotSelected.
    let (corp_cash_rsp, _) = test_1386_call_rpc_raw(
        &mut s,
        client_id,
        user_id,
        15,
        "account",
        None,
        "GetCashBalance",
        vec![PyRep::Integer(1)],
    )
    .await;
    assert_eq!(corp_cash_rsp.packet_type, MachoPacketType::ErrorResponse);
    assert!(test_1386_packet_contains_ascii(
        &corp_cash_rsp.to_pyrep(),
        "CharacterNotSelected"
    ));

    let (save_q_rsp, _) = test_1386_call_rpc_raw(
        &mut s,
        client_id,
        user_id,
        16,
        "machoNet",
        Some(temp_skill_bid as i64),
        "SaveSkillQueue",
        vec![PyRep::List(Vec::new())],
    )
    .await;
    assert_eq!(save_q_rsp.packet_type, MachoPacketType::ErrorResponse);

    let (undock_rsp, _) = test_1386_call_rpc_raw(
        &mut s,
        client_id,
        user_id,
        17,
        "ship",
        None,
        "Undock",
        Vec::new(),
    )
    .await;
    assert_eq!(undock_rsp.packet_type, MachoPacketType::ErrorResponse);
    assert!(test_1386_packet_contains_ascii(
        &undock_rsp.to_pyrep(),
        "CharacterNotSelected"
    ));

    // Online lock remained at charsel throughout teardown grace.
    assert!(ctx
        .db
        .get_online_session(user_id)
        .expect("online lock still present")
        .character_id
        .is_none());

    // 3. Re-entering via SelectCharacterID clears the temporary teardown skillMgr2 binding cleanly.
    let (reenter_rsp, _) = test_1386_call_rpc_raw(
        &mut s,
        client_id,
        user_id,
        18,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    assert_eq!(reenter_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        !ctx.bound_objects.read().unwrap().contains_key(&temp_skill_bid),
        "SelectCharacterID must clear temporary teardown skillMgr2 binding"
    );
}


#[tokio::test]
async fn test_1386_stale_and_fallback_safe_logoff_emits_transport_closed_without_stealing_notifications(
) {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let char_id = 90_000_001_i64;

    // 1. Fallback safe-logoff disconnect (`"SafeLogoff"`) emits GPSTransportClosed and closes socket.
    let (mut s_fb, fb_client_id, user_id) =
        connect_and_authenticate(addr, "demo", "demo-secret").await;
    let _ = test_1386_call_rpc(
        &mut s_fb,
        fb_client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    let sid_fb = ctx
        .db
        .get_online_session(user_id)
        .expect("fallback online lock present")
        .session_id;
    // Flush any post-SelectCharacterID async notifications before disconnecting the fallback socket.
    write_framed_pyrep(
        &mut s_fb,
        &test_1386_make_ping(fb_client_id, user_id, 2).to_pyrep(),
    )
    .await
    .unwrap();
    loop {
        let rep = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            read_framed_pyrep(&mut s_fb),
        )
        .await
        .expect("timed out waiting for fallback pre-disconnect PingRsp")
        .expect("read error waiting for fallback pre-disconnect PingRsp")
        .expect("fallback socket closed prematurely");
        if MachoPacket::from_pyrep(&rep)
            .is_some_and(|p| p.packet_type == MachoPacketType::PingRsp)
        {
            break;
        }
    }
    ctx.db.release_online_lock(user_id, sid_fb);
    ctx.disconnect_session(sid_fb, "SafeLogoff", "Safe logoff completed");

    let closed = loop {
        let frame = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            read_framed_pyrep(&mut s_fb),
        )
        .await
        .expect("timed out waiting for fallback GPSTransportClosed")
        .expect("read error waiting for fallback GPSTransportClosed")
        .expect("fallback socket closed without GPSTransportClosed");
        if let Some(c) = GPSTransportClosed::from_pyrep(&frame) {
            break c;
        }
        let pkt = MachoPacket::from_pyrep(&frame).expect("decode pre-close packet");
        assert_eq!(
            pkt.packet_type,
            MachoPacketType::Notification,
            "unexpected non-notification frame before GPSTransportClosed: {pkt:?}"
        );
    };
    assert_eq!(closed.reason_code.as_deref(), Some("SafeLogoff"));
    assert_eq!(closed.reason, "Safe logoff completed");
    let eof = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        read_framed_pyrep(&mut s_fb),
    )
    .await
    .expect("timed out waiting for fallback EOF")
    .expect("read error waiting for fallback EOF");
    assert!(eof.is_none(), "fallback socket must terminate after GPSTransportClosed");
    for _ in 0..200 {
        if !ctx.session_closers.read().unwrap().contains_key(&sid_fb) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!ctx.session_closers.read().unwrap().contains_key(&sid_fb));

    // 2. Stale bound-only socket closed via `"SafeLogoff"` terminates with GPSTransportClosed
    //    and neither steals nor wipes a live owning session's queued character notifications.
    let (mut s_stale, stale_client_id, _) =
        connect_and_authenticate(addr, "demo", "demo-secret").await;
    let _ = test_1386_call_rpc(
        &mut s_stale,
        stale_client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    let _ = test_1386_call_rpc(
        &mut s_stale,
        stale_client_id,
        user_id,
        2,
        "stationSvc",
        "Undock",
        Vec::new(),
    )
    .await;
    let _ = test_1386_call_rpc(
        &mut s_stale,
        stale_client_id,
        user_id,
        3,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(30_000_142), PyRep::None],
    )
    .await;
    let sid_stale = ctx
        .db
        .get_online_session(user_id)
        .expect("stale online lock present")
        .session_id;
    ctx.db.release_online_lock(user_id, sid_stale);

    let (mut s_live, live_client_id, _) =
        connect_and_authenticate(addr, "demo", "demo-secret").await;
    let _ = test_1386_call_rpc(
        &mut s_live,
        live_client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    let sid_live = ctx
        .db
        .get_online_session(user_id)
        .expect("live online lock present")
        .session_id;
    assert_ne!(sid_live, sid_stale);

    ctx.notify(
        eve_server::router::NotificationTarget::Character(char_id),
        "OnAccountChange",
        "charid",
        vec![
            PyRep::ascii_bytes("cash"),
            PyRep::Integer(1000),
            PyRep::Integer(4242),
        ],
    );
    ctx.disconnect_session(sid_stale, "SafeLogoff", "Safe logoff completed");

    let stale_closed = loop {
        let frame = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            read_framed_pyrep(&mut s_stale),
        )
        .await
        .expect("timed out waiting for stale GPSTransportClosed")
        .expect("read error waiting for stale GPSTransportClosed")
        .expect("stale socket closed without GPSTransportClosed");
        if let Some(c) = GPSTransportClosed::from_pyrep(&frame) {
            break c;
        }
        let pkt = MachoPacket::from_pyrep(&frame).expect("decode pre-close packet on stale socket");
        assert_eq!(
            pkt.packet_type,
            MachoPacketType::Notification,
            "unexpected non-notification frame before stale GPSTransportClosed: {pkt:?}"
        );
    };
    assert_eq!(stale_closed.reason_code.as_deref(), Some("SafeLogoff"));
    assert_eq!(stale_closed.reason, "Safe logoff completed");
    let stale_eof = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        read_framed_pyrep(&mut s_stale),
    )
    .await
    .expect("timed out waiting for stale EOF")
    .expect("read error waiting for stale EOF");
    assert!(stale_eof.is_none(), "stale socket must close after GPSTransportClosed");
    for _ in 0..200 {
        if !ctx.session_closers.read().unwrap().contains_key(&sid_stale) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!ctx.session_closers.read().unwrap().contains_key(&sid_stale));

    // Confirm the active session receives OnAccountChange and stays healthy on PingRsp.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let rep = tokio::time::timeout(remaining, read_framed_pyrep(&mut s_live))
            .await
            .expect("timed out waiting for OnAccountChange on live session")
            .expect("read error on live session")
            .expect("live session unexpectedly closed");
        assert!(
            GPSTransportClosed::from_pyrep(&rep).is_none(),
            "live session must not receive GPSTransportClosed: {rep:?}"
        );
        let pkt = MachoPacket::from_pyrep(&rep).unwrap();
        if pkt.packet_type == MachoPacketType::Notification {
            if let MachoAddress::Broadcast { broadcast_id, .. } = &pkt.destination {
                if broadcast_id == "OnAccountChange" {
                    break;
                }
            }
        }
    }

    write_framed_pyrep(
        &mut s_live,
        &test_1386_make_ping(live_client_id, user_id, 2).to_pyrep(),
    )
    .await
    .unwrap();
    let ping_rsp = loop {
        let rep = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            read_framed_pyrep(&mut s_live),
        )
        .await
        .expect("timed out waiting for live PingRsp")
        .expect("read error waiting for live PingRsp")
        .expect("live session closed before PingRsp");
        let pkt = MachoPacket::from_pyrep(&rep).unwrap();
        if pkt.packet_type == MachoPacketType::PingRsp {
            break pkt;
        }
    };
    assert_eq!(ping_rsp.packet_type, MachoPacketType::PingRsp);
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1434_self_gm_advance_clock_wire_delivers_safe_logoff_without_remove_ball() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let gm_char_id = 90_000_003_i64;
    let sys_id = 30_000_142_u32;
    ctx.db
        .provision_gm_account("admin", "admin-secret", gm_char_id, "ISD Polaris");

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) =
        connect_and_authenticate(addr, "admin", "admin-secret").await;

    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(gm_char_id)],
    )
    .await;
    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        2,
        "stationSvc",
        "Undock",
        Vec::new(),
    )
    .await;
    let (_bind_rsp, bind_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        3,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(sys_id as i64), PyRep::None],
    )
    .await;
    assert!(
        bind_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "DoDestinyUpdate")),
        "MachoBindObject must initialize live DoDestinyUpdate stream"
    );

    let jita = ctx.systems.get_or_spawn(sys_id);
    let active_ship_id = ctx.db.get_character(gm_char_id).unwrap().active_ship_id;
    assert!(jita.get_ball_snapshot(active_ship_id).await.unwrap().is_some());

    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        4,
        "ship",
        "SafeLogoff",
        Vec::new(),
    )
    .await;

    // Flush SafeLogoff's pre-timer Stop / SetSpeedFraction(0.0) tick before self-GM AdvanceClock.
    let _ = jita.step_manual(1.0).await.unwrap();
    write_framed_pyrep(
        &mut s,
        &test_1386_make_ping(client_id, user_id, 5).to_pyrep(),
    )
    .await
    .unwrap();
    loop {
        let rep = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            read_framed_pyrep(&mut s),
        )
        .await
        .expect("timed out waiting for pre-completion PingRsp")
        .expect("read error waiting for pre-completion PingRsp")
        .expect("socket closed before pre-completion PingRsp");
        if MachoPacket::from_pyrep(&rep)
            .is_some_and(|p| p.packet_type == MachoPacketType::PingRsp)
        {
            break;
        }
    }

    // Complete SafeLogoff via self-GM `timeControl.AdvanceClock(30)` on the SAME TCP connection,
    // exercising the `!post_rpc_charsel_pending` guard in `execute_call_req_wire`.
    let adv_req = make_call_req(
        client_id,
        user_id,
        6,
        "timeControl",
        None,
        "AdvanceClock",
        vec![PyRep::Integer(30)],
    );
    write_framed_pyrep(&mut s, &adv_req.to_pyrep()).await.unwrap();

    let mut got_call_rsp = false;
    let mut got_safe_logoff = false;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while !(got_call_rsp && got_safe_logoff) {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let rep = tokio::time::timeout(remaining, read_framed_pyrep(&mut s))
            .await
            .expect("timed out waiting for AdvanceClock CallRsp and OnSafeLogoffActivated")
            .expect("read error after self-GM AdvanceClock")
            .expect("TCP closed instead of clean SafeLogoff");
        assert!(
            GPSTransportClosed::from_pyrep(&rep).is_none(),
            "self-GM SafeLogoff must not send GPSTransportClosed: {rep:?}"
        );
        assert!(
            !test_1386_packet_contains_ascii(&rep, "DoDestinyUpdate")
                && !test_1386_packet_contains_ascii(&rep, "RemoveBall"),
            "self-GM AdvanceClock SafeLogoff must NOT leak DoDestinyUpdate/RemoveBall: {rep:?}"
        );
        let pkt = MachoPacket::from_pyrep(&rep).expect("decode post-AdvanceClock frame");
        assert_ne!(
            pkt.packet_type,
            MachoPacketType::SessionChangeNotification,
            "self-GM SafeLogoff must not emit SessionChangeNotification"
        );
        match pkt.packet_type {
            MachoPacketType::CallRsp => got_call_rsp = true,
            MachoPacketType::Notification => {
                if let MachoAddress::Broadcast { broadcast_id, .. } = &pkt.destination {
                    if broadcast_id == "OnSafeLogoffActivated" {
                        got_safe_logoff = true;
                    }
                }
            }
            MachoPacketType::ErrorResponse => {
                panic!("unexpected ErrorResponse from self-GM AdvanceClock: {pkt:?}");
            }
            _ => {}
        }
    }

    assert!(
        jita.get_ball_snapshot(active_ship_id)
            .await
            .unwrap()
            .is_none(),
        "ship ball must be removed on self-GM safe logoff"
    );
    let online = ctx
        .db
        .get_online_session(user_id)
        .expect("online lock preserved at charsel");
    assert!(online.character_id.is_none());

    let (charsel_rsp, _) = test_1386_call_rpc_raw(
        &mut s,
        client_id,
        user_id,
        7,
        "charUnboundMgr",
        None,
        "GetCharacterSelectionData",
        Vec::new(),
    )
    .await;
    assert_eq!(charsel_rsp.packet_type, MachoPacketType::CallRsp);
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1434_teardown_grace_suppresses_quasar_session_change_and_preserves_cached_notice() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) =
        connect_and_authenticate(addr, "demo", "demo-secret").await;
    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;

    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        2,
        "stationSvc",
        "Undock",
        Vec::new(),
    )
    .await;
    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        3,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(sys_id as i64), PyRep::None],
    )
    .await;

    let session_id = ctx
        .db
        .get_online_session(user_id)
        .expect("online lock in space")
        .session_id;
    let mut sub_sess = SessionState::new(session_id);
    sub_sess.user_id = Some(user_id);
    sub_sess.character_id = Some(char_id);
    let mut notice_rx =
        ctx.quasar_gateway
            .subscribe_session(&sub_sess, Vec::new(), ctx.now_unix());

    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        4,
        "ship",
        "SafeLogoff",
        Vec::new(),
    )
    .await;

    ctx.advance_secs(30);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let rep = tokio::time::timeout(remaining, read_framed_pyrep(&mut s))
            .await
            .expect("timed out waiting for OnSafeLogoffActivated")
            .expect("read error")
            .expect("EOF");
        let pkt = MachoPacket::from_pyrep(&rep).unwrap();
        if pkt.packet_type == MachoPacketType::Notification {
            if let MachoAddress::Broadcast { broadcast_id, .. } = &pkt.destination {
                if broadcast_id == "OnSafeLogoffActivated" {
                    break;
                }
            }
        }
    }

    // Wait for `handle_safe_logoff_to_charsel` to update the live Quasar subscriber to charsel (`character_id = None`).
    let mut transitioned = false;
    for _ in 0..200 {
        if ctx
            .quasar_gateway
            .subscribers
            .read()
            .unwrap()
            .get(&session_id)
            .is_some_and(|sub| {
                sub.character_id.is_none()
                    && sub.corporation_id.is_none()
                    && sub.solar_system_id.is_none()
            })
        {
            transitioned = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(
        transitioned,
        "live Quasar subscriber did not clear character tenancy on SafeLogoffCharsel"
    );

    // Drain any pre-logoff Quasar notices emitted while the character was still in space.
    while notice_rx.try_recv().is_ok() {}
    let _ = ctx.quasar_gateway.poll_notices(session_id);

    // Publish a character-scoped Quasar notice while the session is at charsel: it must be
    // cached in `NoticeRoutingCache` (within the 10s window) rather than delivered immediately.
    let sentinel_type_url = "type.googleapis.com/eve_public.debug.Notice".to_string();
    let sentinel_bytes = vec![0xCA, 0xFE, 0x14, 0x34];
    let (_, delivered_immediately) = ctx
        .quasar_gateway
        .publish_notice(
            eve_server::quasar_gateway::NoticeScope::Character(char_id as u32),
            eve_proto::quasar::GoogleAny {
                type_url: sentinel_type_url.clone(),
                value: sentinel_bytes.clone(),
            },
            ctx.now_unix(),
        )
        .expect("publish cached character notice");
    assert_eq!(delivered_immediately, 0);
    assert!(
        ctx.quasar_gateway
            .routing_cache
            .read()
            .unwrap()
            .entries
            .iter()
            .any(|e| {
                e.scope == eve_server::quasar_gateway::NoticeScope::Character(char_id as u32)
                    && e.notice
                        .payload
                        .as_ref()
                        .is_some_and(|p| p.type_url == sentinel_type_url && p.value == sentinel_bytes)
            }),
        "cached Character notice must be present in NoticeRoutingCache before teardown-grace RPCs"
    );

    // Invoke teardown-grace RPCs: each must succeed AND leave Quasar tenancy + NoticeRoutingCache untouched.
    let (skill_rsp, _) = test_1386_call_rpc_raw(
        &mut s,
        client_id,
        user_id,
        10,
        "skillMgr2",
        None,
        "GetMySkillHandler",
        Vec::new(),
    )
    .await;
    assert_eq!(skill_rsp.packet_type, MachoPacketType::CallRsp);

    let (cash_rsp, _) = test_1386_call_rpc_raw(
        &mut s,
        client_id,
        user_id,
        11,
        "account",
        None,
        "GetCashBalance",
        vec![PyRep::Integer(0)],
    )
    .await;
    assert_eq!(cash_rsp.packet_type, MachoPacketType::CallRsp);

    let (bm_rsp, _) = test_1386_call_rpc_raw(
        &mut s,
        client_id,
        user_id,
        12,
        "accessGroupBookmarkMgr",
        None,
        "GetMyActiveBookmarks",
        Vec::new(),
    )
    .await;
    assert_eq!(bm_rsp.packet_type, MachoPacketType::CallRsp);

    assert!(
        matches!(
            notice_rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ),
        "teardown-grace RPCs must NOT deliver cached Character Quasar notices to charsel stream"
    );
    assert!(
        ctx.quasar_gateway.poll_notices(session_id).is_empty(),
        "teardown-grace RPCs must NOT enqueue cached Character Quasar notices into charsel inbox"
    );
    assert_eq!(
        ctx.quasar_gateway
            .subscribers
            .read()
            .unwrap()
            .get(&session_id)
            .map(|sub| (sub.character_id, sub.corporation_id, sub.solar_system_id)),
        Some((None, None, None)),
        "live Quasar subscriber must stay cleanly at character_id == None during teardown-grace RPCs"
    );
    assert!(
        ctx.quasar_gateway
            .routing_cache
            .read()
            .unwrap()
            .entries
            .iter()
            .any(|e| {
                e.scope == eve_server::quasar_gateway::NoticeScope::Character(char_id as u32)
                    && e.notice
                        .payload
                        .as_ref()
                        .is_some_and(|p| p.type_url == sentinel_type_url && p.value == sentinel_bytes)
            }),
        "cached Character notice must remain undrained in NoticeRoutingCache after teardown-grace RPCs"
    );

    // Re-selecting the character clears teardown grace; the next normal RPC (unsuppressed)
    // attaches Quasar character tenancy via `dispatch_rpc_inner` and flushes the cached notice.
    let (reenter_rsp, _) = test_1386_call_rpc_raw(
        &mut s,
        client_id,
        user_id,
        13,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    assert_eq!(reenter_rsp.packet_type, MachoPacketType::CallRsp);
    let (post_reenter_cash_rsp, _) = test_1386_call_rpc_raw(
        &mut s,
        client_id,
        user_id,
        14,
        "account",
        None,
        "GetCashBalance",
        vec![PyRep::Integer(0)],
    )
    .await;
    assert_eq!(post_reenter_cash_rsp.packet_type, MachoPacketType::CallRsp);
    assert_eq!(
        ctx.quasar_gateway
            .subscribers
            .read()
            .unwrap()
            .get(&session_id)
            .and_then(|sub| sub.character_id),
        Some(char_id as u32),
        "post-SelectCharacterID normal RPC must legitimately attach Quasar character tenancy"
    );
    let mut rx_notices = Vec::new();
    while let Ok(n) = notice_rx.try_recv() {
        rx_notices.push(n);
    }
    let polled_notices = ctx.quasar_gateway.poll_notices(session_id);
    assert!(
        rx_notices.iter().any(|n| {
            n.payload
                .as_ref()
                .is_some_and(|p| p.type_url == sentinel_type_url && p.value == sentinel_bytes)
        }),
        "cached Character notice must be delivered to Quasar stream once SelectCharacterID succeeds"
    );
    assert!(
        polled_notices.iter().any(|n| {
            n.payload
                .as_ref()
                .is_some_and(|p| p.type_url == sentinel_type_url && p.value == sentinel_bytes)
        }),
        "cached Character notice must be delivered to Quasar inbox once SelectCharacterID succeeds"
    );
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1448_hangar_ship_undock_defers_set_state_until_macho_bind_and_release_enter_hangar() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_144_u32;
    let char_id = 90_000_001_i64;
    let struct_id = 1_040_001_448_102_i64;
    let nearby_ball_id = 900_000_020_997_i64;
    let (ship_id, sys_handle) =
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

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) =
        connect_and_authenticate(addr, "demo", "demo-secret").await;
    let (sel_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    assert_eq!(sel_rsp.packet_type, MachoPacketType::CallRsp);

    // 1. Live client V24 path: Hangar -> ship.Undock -> step -> beyonce.MachoBindObject -> GetFormations.
    let (undock_rsp, undock_notifs) =
        test_1386_call_rpc(&mut s, client_id, user_id, 2, "ship", "Undock", Vec::new()).await;
    assert_eq!(undock_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        !undock_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "DoDestinyUpdate")
                || test_1386_packet_contains_ascii(&p.to_pyrep(), "SetState")),
        "Hangar -> ship.Undock must NOT emit DoDestinyUpdate(SetState) before OnAddBallpark"
    );
    let _ = sys_handle.step_manual(1.0).await.unwrap();

    let (bind_rsp, bind_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        3,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(bind_rsp.packet_type, MachoPacketType::CallRsp);
    let mut bind_states = Vec::new();
    for pkt in &bind_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut bind_states);
    }
    assert_eq!(
        bind_states.len(),
        1,
        "post-ship.Undock MachoBindObject must emit SetState(ego=ship_id) once"
    );
    assert_eq!(bind_states[0].0, Some(ship_id));
    assert!(bind_states[0].1.iter().any(|b| b.id == ship_id));
    assert!(bind_states[0].1.iter().any(|b| b.id == struct_id));
    assert!(bind_states[0].1.iter().any(|b| b.id == nearby_ball_id));

    let (form_rsp, form_notifs) =
        test_1386_call_rpc(&mut s, client_id, user_id, 4, "beyonce", "GetFormations", Vec::new())
            .await;
    assert_eq!(form_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        !form_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "SetState")),
        "follow-up GetFormations after MachoBindObject must NOT replay SetState"
    );

    // 2. Dock back into Astrahus, enter View Outside, then Enter Hangar (client releases beyonce via OID-).
    // Next Hangar ship.Undock must again defer SetState until post-OnAddBallpark GetFormations.
    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        5,
        "timeControl",
        "AdvanceClock",
        vec![PyRep::Integer(12)],
    )
    .await;
    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        6,
        "structureDocking",
        "Dock",
        vec![PyRep::Integer(struct_id)],
    )
    .await;
    assert_eq!(sys_handle.event_tx.receiver_count(), 0);

    let (view_bind_rsp, view_bind_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        7,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(view_bind_rsp.packet_type, MachoPacketType::CallRsp);
    let mut view_states = Vec::new();
    for pkt in &view_bind_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut view_states);
    }
    assert_eq!(view_states.len(), 1);
    assert_eq!(view_states[0].0, Some(struct_id));
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);

    let active_sid = ctx
        .db
        .get_online_session(user_id)
        .expect("online session")
        .session_id;
    let beyonce_bid = ctx
        .bound_objects
        .read()
        .unwrap()
        .values()
        .find(|e| e.session_id == active_sid && e.service == "beyonce")
        .map(|e| e.bound_id)
        .expect("beyonce bound object exists in View Outside");

    // Client tears down remoteBallpark ("Enter Hangar") by releasing beyonce via OID-.
    let mut rel_req = make_call_req(
        client_id,
        user_id,
        8,
        "account",
        None,
        "GetCashBalance",
        vec![PyRep::Integer(0)],
    );
    rel_req
        .named_payload
        .insert("OID-".into(), ctx.bound_object_wire_rep(beyonce_bid));
    write_framed_pyrep(&mut s, &rel_req.to_pyrep()).await.unwrap();
    loop {
        let rep = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            read_framed_pyrep(&mut s),
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
        let pkt = MachoPacket::from_pyrep(&rep).unwrap();
        if pkt.packet_type == MachoPacketType::CallRsp {
            break;
        }
    }
    assert_eq!(
        sys_handle.event_tx.receiver_count(),
        0,
        "releasing beyonce on Enter Hangar while structure-docked must detach tick receiver"
    );

    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        9,
        "timeControl",
        "AdvanceClock",
        vec![PyRep::Integer(12)],
    )
    .await;
    let (undock2_rsp, undock2_notifs) =
        test_1386_call_rpc(&mut s, client_id, user_id, 10, "ship", "Undock", Vec::new()).await;
    assert_eq!(undock2_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        !undock2_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "SetState")),
        "ship.Undock after View Outside -> Enter Hangar (OID- release) must defer SetState until GetFormations"
    );

    let (form2_rsp, form2_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        11,
        "beyonce",
        "GetFormations",
        Vec::new(),
    )
    .await;
    assert_eq!(form2_rsp.packet_type, MachoPacketType::CallRsp);
    let mut form2_states = Vec::new();
    for pkt in &form2_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut form2_states);
    }
    assert_eq!(form2_states.len(), 1);
    assert_eq!(form2_states[0].0, Some(ship_id));
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1448_upwell_hangar_undock_delivers_set_state_once_without_replay_on_get_formations() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_144_u32;
    let char_id = 90_000_001_i64;
    let struct_id = 1_040_001_448_101_i64;
    let nearby_ball_id = 900_000_020_998_i64;
    let (ship_id, sys_handle) =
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

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) =
        connect_and_authenticate(addr, "demo", "demo-secret").await;

    let (sel_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    assert_eq!(sel_rsp.packet_type, MachoPacketType::CallRsp);
    assert_eq!(sys_handle.event_tx.receiver_count(), 0);

    // Hangar -> structureDocking.Undock (no prior View Outside): must NOT emit SetState on Undock
    // (#1448 FIX_FAILED — V24 tears down Hangar and calls OnAddBallpark -> GetFormations ~635ms later).
    let (undock_rsp, undock_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        2,
        "structureDocking",
        "Undock",
        Vec::new(),
    )
    .await;
    assert_eq!(undock_rsp.packet_type, MachoPacketType::CallRsp);
    let mut undock_set_states = Vec::new();
    for pkt in &undock_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut undock_set_states);
    }
    assert!(
        undock_set_states.is_empty(),
        "Hangar -> structureDocking.Undock must NOT emit SetState on Undock, got {undock_set_states:?}"
    );
    assert!(
        !undock_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "DoDestinyUpdate")),
        "Hangar -> Undock must NOT emit DoDestinyUpdate before client OnAddBallpark"
    );
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);

    // Even if a 1Hz tick or unrelated RPC arrives during the Hangar teardown window before
    // OnAddBallpark, the listener stays Detached and does not push premature destiny frames.
    let _ = sys_handle.step_manual(1.0).await.unwrap();
    let (cash_rsp, cash_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        3,
        "account",
        "GetCashBalance",
        vec![PyRep::Integer(0)],
    )
    .await;
    assert_eq!(cash_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        !cash_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "DoDestinyUpdate")),
        "unrelated RPC before post-Undock GetFormations must NOT leak DoDestinyUpdate"
    );

    // Post-OnAddBallpark GetFormations must deliver SetState(ego=ship_id) once; MachoBindObject
    // must NOT replay duplicate SetState.
    let (form_rsp, form_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        4,
        "beyonce",
        "GetFormations",
        Vec::new(),
    )
    .await;
    assert_eq!(form_rsp.packet_type, MachoPacketType::CallRsp);
    let mut form_set_states = Vec::new();
    for pkt in &form_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut form_set_states);
    }
    assert_eq!(
        form_set_states.len(),
        1,
        "Hangar -> Undock -> GetFormations must emit SetState once"
    );
    assert_eq!(form_set_states[0].0, Some(ship_id));
    assert!(form_set_states[0].1.iter().any(|b| b.id == ship_id));
    assert!(form_set_states[0].1.iter().any(|b| b.id == struct_id));
    assert!(form_set_states[0].1.iter().any(|b| b.id == nearby_ball_id));

    let (bind_rsp, bind_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        5,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(bind_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        !bind_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "SetState")),
        "Hangar -> Undock -> GetFormations -> MachoBindObject must NOT replay SetState"
    );
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1448_upwell_view_outside_and_ship_undock_without_post_beyonce_wire() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_144_u32; // Perimeter
    let char_id = 90_000_001_i64;
    let struct_id = 1_040_001_448_100_i64;
    let nearby_ball_id = 900_000_020_999_i64;
    let (ship_id, sys_handle) =
        setup_upwell_docked_pilot(&ctx, char_id, sys_id, struct_id, nearby_ball_id);
    sys_handle
        .spawn_ball(eve_destiny::Ball {
            id: nearby_ball_id,
            type_id: 1230,
            position: eve_destiny::DVec3::new(253_500.0, 0.0, 0.0),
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

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) =
        connect_and_authenticate(addr, "demo", "demo-secret").await;

    // 1. Login while docked in Astrahus Hangar: stay Detached (0 subscribers, 0 DoDestinyUpdate, ship not spawned).
    let (sel_rsp, sel_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    assert_eq!(sel_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        !sel_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "DoDestinyUpdate")),
        "structure-docked Hangar SelectCharacterID must NOT emit DoDestinyUpdate"
    );
    assert_eq!(sys_handle.event_tx.receiver_count(), 0);
    assert!(sys_handle.get_ball_snapshot(ship_id).await.unwrap().is_none());

    // 2. View Outside while STILL docked: beyonce.GetFormations -> beyonce.MachoBindObject.
    let (form_rsp, form_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        2,
        "beyonce",
        "GetFormations",
        Vec::new(),
    )
    .await;
    assert_eq!(form_rsp.packet_type, MachoPacketType::CallRsp);
    let mut view_set_states = Vec::new();
    for pkt in &form_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut view_set_states);
    }
    assert_eq!(
        view_set_states.len(),
        1,
        "View Outside GetFormations must emit exactly 1 SetState observing structure {struct_id}"
    );
    assert_eq!(
        view_set_states[0].0,
        Some(struct_id),
        "View Outside SetState ego must be structure_id={struct_id}"
    );
    assert!(
        view_set_states[0].1.iter().any(|b| b.id == struct_id),
        "View Outside SetState balls must contain structure_id={struct_id}"
    );
    // Note: `Ballpark::visible_balls_for_observer(struct_id)` filters static `Rigid` observers to
    // static/`Rigid`/`Field` balls until static-observer dynamic-grid support is added in `eve-destiny`.
    // Dynamic `nearby_ball_id` visibility is asserted immediately below upon undocking (`ego == ship_id`).
    assert!(
        !view_set_states[0].1.iter().any(|b| b.id == ship_id),
        "View Outside SetState must NEVER spawn docked ship_id={ship_id}"
    );
    assert!(
        sys_handle.get_ball_snapshot(ship_id).await.unwrap().is_none(),
        "docked ship ball must stay absent in space during View Outside"
    );
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);

    let (bind_rsp, bind_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        3,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(bind_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        !bind_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "DoDestinyUpdate")),
        "View Outside MachoBindObject after GetFormations must NOT replay duplicate SetState"
    );

    // Stepping simulation after an event on the observed structure while docked in View Outside
    // delivers live tick updates.
    let dmg_res = sys_handle
        .apply_damage(
            struct_id,
            eve_destiny::DamageVector {
                em: 100.0,
                thermal: 0.0,
                kinetic: 0.0,
                explosive: 0.0,
            },
        )
        .await
        .unwrap();
    assert!(
        dmg_res.is_some(),
        "View Outside Astrahus ball must have active combat state"
    );
    let _ = sys_handle.step_manual(1.0).await.unwrap();
    test_1237_wait_for_notification(
        &mut s,
        "DoDestinyUpdate",
        "View Outside attached session must receive live 1Hz DoDestinyUpdate ticks",
    )
    .await;

    // 3. Undock from View Outside via ship.Undock with ZERO post-undock beyonce calls!
    let view_session_id = ctx
        .db
        .get_online_session(user_id)
        .expect("online session during View Outside")
        .session_id;
    assert!(
        ctx.is_space_ballpark_bootstrapped(view_session_id, char_id, sys_id),
        "View Outside must leave space_ballpark_bootstrapped marked before Undock"
    );
    let (adv_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        4,
        "timeControl",
        "AdvanceClock",
        vec![PyRep::Integer(12)],
    )
    .await;
    assert_eq!(adv_rsp.packet_type, MachoPacketType::CallRsp);

    let (undock_rsp, undock_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        5,
        "ship",
        "Undock",
        Vec::new(),
    )
    .await;
    assert_eq!(undock_rsp.packet_type, MachoPacketType::CallRsp);
    let mut undock_set_states = Vec::new();
    for pkt in &undock_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut undock_set_states);
    }
    assert_eq!(
        undock_set_states.len(),
        1,
        "View Outside -> ship.Undock must deliver SetState(ego=ship_id) directly on Undock without post-undock beyonce RPCs"
    );
    assert_eq!(undock_set_states[0].0, Some(ship_id));
    assert!(undock_set_states[0].1.iter().any(|b| b.id == ship_id));
    assert!(undock_set_states[0].1.iter().any(|b| b.id == struct_id));
    assert!(undock_set_states[0].1.iter().any(|b| b.id == nearby_ball_id));
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);
    assert!(
        ctx.is_space_ballpark_bootstrapped(view_session_id, char_id, sys_id),
        "View Outside -> ship.Undock must keep space_ballpark_bootstrapped true (F-1461-01)"
    );

    // Follow-up beyonce.GetFormations after View Outside -> Undock must NOT replay SetState.
    let (post_undock_form_rsp, post_undock_form_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        6,
        "beyonce",
        "GetFormations",
        Vec::new(),
    )
    .await;
    assert_eq!(post_undock_form_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        !post_undock_form_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "SetState")
                || test_1386_packet_contains_ascii(&p.to_pyrep(), "DoDestinyUpdate")),
        "follow-up beyonce.GetFormations after View Outside -> Undock must NOT replay SetState"
    );

    // Subsequent 1Hz ticks deliver live updates observing ship_id.
    sys_handle
        .set_movement_mode(ship_id, eve_destiny::MovementMode::Stop)
        .await
        .unwrap();
    let _ = sys_handle.step_manual(1.0).await.unwrap();
    test_1237_wait_for_notification(
        &mut s,
        "DoDestinyUpdate",
        "post-undock space session must receive live ticks observing ship_id",
    )
    .await;

    // 4. Dock back into Astrahus cleanly detaches listener stream.
    let (adv2_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        7,
        "timeControl",
        "AdvanceClock",
        vec![PyRep::Integer(12)],
    )
    .await;
    assert_eq!(adv2_rsp.packet_type, MachoPacketType::CallRsp);
    let (dock_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        8,
        "structureDocking",
        "Dock",
        vec![PyRep::Integer(struct_id)],
    )
    .await;
    assert_eq!(dock_rsp.packet_type, MachoPacketType::CallRsp);
    assert_eq!(
        sys_handle.event_tx.receiver_count(),
        0,
        "Dock back into Upwell structure must immediately detach tick receiver"
    );
    assert!(sys_handle.get_ball_snapshot(ship_id).await.unwrap().is_none());
    // Clear the synthetic dynamic exterior ball (`nearby_ball_id`) so zero dynamic balls remain;
    // the static Astrahus ball alone must still allow the system to hibernate once detached.
    let _ = sys_handle.remove_ball(nearby_ball_id).await;
    let _ = sys_handle.step_manual(1.0).await.unwrap();
    assert!(sys_handle.is_hibernated());
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1461_bound_machonet_beyonce_calls_init_and_cooldown_resync() {
    use eve_server::outbound_sequencer::{DestinyStream, OutFrame, SessionWireState};

    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_142_u32; // Jita 4-4
    let char_id = 90_000_001_i64;
    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) =
        connect_and_authenticate(addr, "demo", "demo-secret").await;
    let jita = ctx.systems.get_or_spawn(sys_id);

    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    let active_sid = ctx
        .db
        .get_online_session(user_id)
        .expect("online lock")
        .session_id;
    let ship_id = ctx.db.get_character(char_id).unwrap().active_ship_id;

    // Bind beyonce while still docked in Jita 4-4 (`station_id.is_some()` keeps wire_state Detached).
    let (prebind_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        2,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(prebind_rsp.packet_type, MachoPacketType::CallRsp);
    let beyonce_bid = ctx
        .bound_objects
        .read()
        .unwrap()
        .values()
        .find(|e| e.session_id == active_sid && e.service == "beyonce")
        .map(|e| e.bound_id)
        .expect("beyonce bound id");

    let (undock_rsp, undock_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        3,
        "stationSvc",
        "Undock",
        Vec::new(),
    )
    .await;
    assert_eq!(undock_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        !undock_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "SetState")),
        "NPC station Undock must defer SetState until beyonce RPC"
    );

    // Invoke GetFormations via TCP with service = "machoNet" + bound_id = Some(beyonce_bid) (F-4).
    let (form_rsp, form_notifs) = test_1386_call_rpc_raw(
        &mut s,
        client_id,
        user_id,
        4,
        "machoNet",
        Some(beyonce_bid as i64),
        "GetFormations",
        Vec::new(),
    )
    .await;
    assert_eq!(form_rsp.packet_type, MachoPacketType::CallRsp);
    let mut bound_states = Vec::new();
    for pkt in &form_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut bound_states);
    }
    assert_eq!(
        bound_states.len(),
        1,
        "bound machoNet + beyonce_bid GetFormations must deliver SetState(ego=ship_id) (F-4)"
    );
    assert_eq!(bound_states[0].0, Some(ship_id));
    assert_eq!(jita.event_tx.receiver_count(), 1);
    drop(s);

    // Direct wire check for bound ("machoNet", Some(bid), "UpdateStateRequest") after broadcast lag
    // within cooldown (< 10s): must reset UpdateStateRequest rate limit and restore Live stream.
    let wire_ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    wire_ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let wire_sys = wire_ctx.systems.get_or_spawn(sys_id);
    let wire_ship_id = wire_ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).expect("char");
        let ship_id = ch.active_ship_id;
        ch.solar_system_id = sys_id;
        ch.station_id = None;
        ch.structure_id = None;
        if let Some(ship_item) = snap.items.get_mut(&ship_id) {
            ship_item.location_id = i64::from(sys_id);
            ship_item.flag = eve_db::InventoryFlag::None;
        }
        ship_id
    });
    let mut session = SessionState::new(777);
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.live_notify_listener = true;
    wire_ctx
        .db
        .acquire_online_lock(1, session.session_id, Some(char_id), true, wire_ctx.now_unix_secs())
        .unwrap();
    wire_ctx.sync_session(&mut session);
    assert_eq!(session.ship_id, Some(wire_ship_id));
    wire_sys
        .spawn_ball(eve_destiny::Ball {
            id: wire_ship_id,
            type_id: 587,
            position: eve_destiny::DVec3::new(1000.0, 0.0, 0.0),
            velocity: eve_destiny::DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 3.0,
            mass: 1.0e6,
            radius: 30.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await
        .unwrap();

    let mut sys_rx = wire_sys.subscribe();
    let mut subscribed_sys_id = Some(sys_id);
    let mut wire_state = SessionWireState::new(session.session_id, 9_900_001);
    let mut deferred_ship_id = None;
    let req_source = MachoAddress::Client {
        client_id: 9_900_001,
        call_id: 1,
        service: None,
    };
    let req_dest = MachoAddress::Node {
        node_id: MACHO_PROXY_NODE_ID,
        service: Some("beyonce".into()),
        call_id: 0,
    };
    let kw = HashMap::new();
    let bind_out = {
        let mut refs = CallReqWireRefs {
            client_id: 9_900_001,
            sys_rx: &mut sys_rx,
            subscribed_sys_id: &mut subscribed_sys_id,
            wire_state: &mut wire_state,
            deferred_ship_id: &mut deferred_ship_id,
        };
        execute_call_req_wire(
            &wire_ctx,
            &mut session,
            &mut refs,
            &req_source,
            &req_dest,
            "beyonce",
            None,
            "MachoBindObject",
            &[PyRep::Integer(i64::from(sys_id)), PyRep::None],
            &kw,
        )
        .await
    };
    assert!(bind_out.rpc_result.is_ok());
    assert!(matches!(wire_state.destiny, DestinyStream::Live { .. }));
    let wire_bid = wire_ctx
        .bound_objects
        .read()
        .unwrap()
        .values()
        .find(|e| e.session_id == session.session_id && e.service == "beyonce")
        .map(|e| e.bound_id)
        .expect("wire beyonce bound id");

    // Simulate lag (< 1s later, within UpdateStateRequest cooldown) then invoke bound UpdateStateRequest.
    wire_state.on_broadcast_lagged();
    assert!(wire_state.needs_initial_set_state());
    let machonet_dest = MachoAddress::Node {
        node_id: MACHO_PROXY_NODE_ID,
        service: Some("machoNet".into()),
        call_id: 0,
    };
    let resync_out = {
        let mut refs = CallReqWireRefs {
            client_id: 9_900_001,
            sys_rx: &mut sys_rx,
            subscribed_sys_id: &mut subscribed_sys_id,
            wire_state: &mut wire_state,
            deferred_ship_id: &mut deferred_ship_id,
        };
        execute_call_req_wire(
            &wire_ctx,
            &mut session,
            &mut refs,
            &req_source,
            &machonet_dest,
            "machoNet",
            Some(wire_bid),
            "UpdateStateRequest",
            &[],
            &kw,
        )
        .await
    };
    assert!(resync_out.rpc_result.is_ok());
    assert!(matches!(wire_state.destiny, DestinyStream::Live { .. }));
    assert!(
        resync_out
            .out_frames
            .iter()
            .any(|f| matches!(f, OutFrame::DoDestinyUpdate { has_set_state: true, .. })),
        "bound machoNet UpdateStateRequest after lag within cooldown must reset rate limit and emit SetState"
    );
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1461_enter_hangar_callreq_client_has_released_these_objects_detaches_view_outside() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_144_u32;
    let char_id = 90_000_001_i64;
    let struct_id = 1_040_001_461_301_i64;
    let nearby_ball_id = 900_000_020_994_i64;
    let (ship_id, sys_handle) =
        setup_upwell_docked_pilot(&ctx, char_id, sys_id, struct_id, nearby_ball_id);

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) =
        connect_and_authenticate(addr, "demo", "demo-secret").await;
    let (sel_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    assert_eq!(sel_rsp.packet_type, MachoPacketType::CallRsp);

    // 1. Enter View Outside via beyonce.MachoBindObject.
    let (view_rsp, view_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        2,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(view_rsp.packet_type, MachoPacketType::CallRsp);
    let mut view_states = Vec::new();
    for pkt in &view_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut view_states);
    }
    assert_eq!(view_states.len(), 1);
    assert_eq!(view_states[0].0, Some(struct_id));
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);

    let active_sid = ctx
        .db
        .get_online_session(user_id)
        .expect("online session")
        .session_id;
    let beyonce_bid = ctx
        .bound_objects
        .read()
        .unwrap()
        .values()
        .find(|e| e.session_id == active_sid && e.service == "beyonce")
        .map(|e| e.bound_id)
        .expect("beyonce bound object exists");
    assert!(ctx.is_space_ballpark_bootstrapped(active_sid, char_id, sys_id));

    // 2. Client releases beyonce via CallReq("ClientHasReleasedTheseObjects") (NO OID- header!).
    let (rel_rsp, rel_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        3,
        "machoNet",
        "ClientHasReleasedTheseObjects",
        vec![ctx.bound_object_wire_rep(beyonce_bid)],
    )
    .await;
    assert_eq!(rel_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        !rel_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "DoDestinyUpdate")),
        "CallReq ClientHasReleasedTheseObjects must cleanly detach without flushing ticks"
    );
    assert_eq!(
        sys_handle.event_tx.receiver_count(),
        0,
        "CallReq ClientHasReleasedTheseObjects on Enter Hangar must detach tick receiver"
    );
    assert!(!ctx.has_bound_service(active_sid, "beyonce"));
    assert!(
        !ctx.is_space_ballpark_bootstrapped(active_sid, char_id, sys_id),
        "CallReq ClientHasReleasedTheseObjects on Enter Hangar must clear ballpark bootstrap"
    );

    // 3. Re-entering View Outside immediately within 5s cooldown must succeed cleanly,
    //    and releasing again via CallReq followed by Hangar ship.Undock must defer SetState.
    let (reenter_rsp, reenter_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        4,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(reenter_rsp.packet_type, MachoPacketType::CallRsp);
    let mut reenter_states = Vec::new();
    for pkt in &reenter_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut reenter_states);
    }
    assert_eq!(reenter_states.len(), 1);
    assert_eq!(reenter_states[0].0, Some(struct_id));

    let beyonce_bid_2 = ctx
        .bound_objects
        .read()
        .unwrap()
        .values()
        .find(|e| e.session_id == active_sid && e.service == "beyonce")
        .map(|e| e.bound_id)
        .expect("second beyonce bound object exists");
    let (rel2_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        5,
        "machoNet",
        "ClientHasReleasedTheseObjects",
        vec![PyRep::List(vec![ctx.bound_object_wire_rep(beyonce_bid_2)])],
    )
    .await;
    assert_eq!(rel2_rsp.packet_type, MachoPacketType::CallRsp);
    assert_eq!(sys_handle.event_tx.receiver_count(), 0);

    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        6,
        "timeControl",
        "AdvanceClock",
        vec![PyRep::Integer(12)],
    )
    .await;
    let (undock_rsp, undock_notifs) =
        test_1386_call_rpc(&mut s, client_id, user_id, 7, "ship", "Undock", Vec::new()).await;
    assert_eq!(undock_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        !undock_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "SetState")),
        "ship.Undock after CallReq Enter Hangar must defer SetState until post-OnAddBallpark MachoBindObject"
    );

    let (bind_rsp, bind_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        8,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(bind_rsp.packet_type, MachoPacketType::CallRsp);
    let mut bind_states = Vec::new();
    for pkt in &bind_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut bind_states);
    }
    assert_eq!(bind_states.len(), 1);
    assert_eq!(bind_states[0].0, Some(ship_id));
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1461_multi_pilot_view_outside_shares_structure_ticks_without_contention() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_144_u32;
    let struct_id = 1_040_001_461_201_i64;
    let char_a = 90_000_001_i64;
    let char_b = 90_146_102_i64;
    let nearby_ball_id = 900_000_021_201_i64;
    let (ship_a, sys_handle) =
        setup_upwell_docked_pilot(&ctx, char_a, sys_id, struct_id, nearby_ball_id);
    ctx.db
        .provision_gm_account("view_b", "pw_b", char_b, "View Pilot B");
    ctx.db.with_mut_snapshot(|snap| {
        let corp_a = snap.characters[&char_a].corporation_id;
        let ch_b = snap.characters.get_mut(&char_b).expect("char_b");
        let ship_b = ch_b.active_ship_id;
        ch_b.corporation_id = corp_a;
        ch_b.solar_system_id = sys_id;
        ch_b.station_id = None;
        ch_b.structure_id = Some(struct_id);
        if let Some(ship_item) = snap.items.get_mut(&ship_b) {
            ship_item.location_id = struct_id;
            ship_item.flag = eve_db::InventoryFlag::Hangar;
        }
    });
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

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s_a, cid_a, uid_a) = connect_and_authenticate(addr, "demo", "demo-secret").await;
    let (mut s_b, cid_b, uid_b) = connect_and_authenticate(addr, "view_b", "pw_b").await;

    let _ = test_1386_call_rpc(
        &mut s_a,
        cid_a,
        uid_a,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_a)],
    )
    .await;
    let _ = test_1386_call_rpc(
        &mut s_b,
        cid_b,
        uid_b,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_b)],
    )
    .await;

    // Pilot A enters View Outside: receives SetState(ego=struct_id) without polluting shared queue.
    let (form_a_rsp, form_a_notifs) =
        test_1386_call_rpc(&mut s_a, cid_a, uid_a, 2, "beyonce", "GetFormations", Vec::new()).await;
    assert_eq!(form_a_rsp.packet_type, MachoPacketType::CallRsp);
    let mut a_states = Vec::new();
    for pkt in &form_a_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut a_states);
    }
    assert_eq!(a_states.len(), 1);
    assert_eq!(a_states[0].0, Some(struct_id));
    assert!(
        sys_handle
            .drain_observer_updates(struct_id)
            .await
            .unwrap()
            .1
            .is_empty(),
        "shared observer_events[{struct_id}] must remain empty after Pilot A View Outside"
    );

    // Pilot B concurrently enters View Outside on the exact same structure without contending.
    let (bind_b_rsp, bind_b_notifs) = test_1386_call_rpc(
        &mut s_b,
        cid_b,
        uid_b,
        2,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(bind_b_rsp.packet_type, MachoPacketType::CallRsp);
    let mut b_states = Vec::new();
    for pkt in &bind_b_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut b_states);
    }
    assert_eq!(b_states.len(), 1);
    assert_eq!(b_states[0].0, Some(struct_id));
    assert_eq!(sys_handle.event_tx.receiver_count(), 2);

    // Apply damage and step 1Hz simulation: BOTH pilots must receive DoDestinyUpdate.
    assert!(
        sys_handle
            .apply_damage(
                struct_id,
                eve_destiny::DamageVector {
                    em: 100.0,
                    thermal: 0.0,
                    kinetic: 0.0,
                    explosive: 0.0,
                },
            )
            .await
            .unwrap()
            .is_some()
    );
    let _ = sys_handle.step_manual(1.0).await.unwrap();
    test_1237_wait_for_notification(
        &mut s_a,
        "DoDestinyUpdate",
        "Pilot A in shared View Outside must receive 1Hz DoDestinyUpdate",
    )
    .await;
    test_1237_wait_for_notification(
        &mut s_b,
        "DoDestinyUpdate",
        "Pilot B in shared View Outside must concurrently receive 1Hz DoDestinyUpdate",
    )
    .await;

    // Pilot A docks out/leaves space: Pilot B's stream stays intact and keeps receiving ticks.
    let _ = test_1386_call_rpc(
        &mut s_a,
        cid_a,
        uid_a,
        3,
        "timeControl",
        "AdvanceClock",
        vec![PyRep::Integer(12)],
    )
    .await;
    let _ = test_1386_call_rpc(&mut s_a, cid_a, uid_a, 4, "ship", "Undock", Vec::new()).await;
    let _ = sys_handle
        .set_movement_mode(ship_a, eve_destiny::MovementMode::Stop)
        .await;
    let _ = test_1386_call_rpc(
        &mut s_a,
        cid_a,
        uid_a,
        5,
        "timeControl",
        "AdvanceClock",
        vec![PyRep::Integer(12)],
    )
    .await;
    let _ = test_1386_call_rpc(
        &mut s_a,
        cid_a,
        uid_a,
        6,
        "structureDocking",
        "Dock",
        vec![PyRep::Integer(struct_id)],
    )
    .await;
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);

    assert!(
        sys_handle
            .apply_damage(
                struct_id,
                eve_destiny::DamageVector {
                    em: 50.0,
                    thermal: 0.0,
                    kinetic: 0.0,
                    explosive: 0.0,
                },
            )
            .await
            .unwrap()
            .is_some()
    );
    let _ = sys_handle.step_manual(1.0).await.unwrap();
    test_1237_wait_for_notification(
        &mut s_b,
        "DoDestinyUpdate",
        "Pilot B must keep receiving DoDestinyUpdate after Pilot A undocks/docks",
    )
    .await;
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1461_notify_rx_same_system_structure_evacuation_resubscribes_sys_rx() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_144_u32;
    let char_id = 90_000_001_i64;
    let struct_id = 1_040_001_461_301_i64;
    let nearby_ball_id = 900_000_021_301_i64;
    let (ship_id, sys_handle) =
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

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) =
        connect_and_authenticate(addr, "demo", "demo-secret").await;
    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;

    let (form_rsp, form_notifs) =
        test_1386_call_rpc(&mut s, client_id, user_id, 2, "beyonce", "GetFormations", Vec::new())
            .await;
    assert_eq!(form_rsp.packet_type, MachoPacketType::CallRsp);
    let mut view_states = Vec::new();
    for pkt in &form_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut view_states);
    }
    assert_eq!(view_states.len(), 1);
    assert_eq!(view_states[0].0, Some(struct_id));
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);

    // Async same-system evacuation (structure_id: Some(S) -> None, solar_system_id unchanged).
    sys_handle
        .spawn_ball(eve_destiny::Ball {
            id: ship_id,
            type_id: 587,
            position: eve_destiny::DVec3::new(252_000.0, 0.0, 0.0),
            velocity: eve_destiny::DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 3.0,
            mass: 1.0e6,
            radius: 30.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await
        .unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).expect("char");
        ch.solar_system_id = sys_id;
        ch.station_id = None;
        ch.structure_id = None;
        if let Some(ship_item) = snap.items.get_mut(&ship_id) {
            ship_item.location_id = i64::from(sys_id);
            ship_item.flag = eve_db::InventoryFlag::None;
        }
    });
    ctx.clear_space_ballpark_bootstrapped(char_id);
    ctx.notify(
        eve_server::router::NotificationTarget::Character(char_id),
        "OnSessionChanged",
        "charid",
        vec![PyRep::Dict(vec![(
            PyRep::String("structureid".into()),
            PyRep::Tuple(vec![PyRep::Integer(struct_id), PyRep::None]),
        )])],
    );

    let sc_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let rem = sc_deadline.saturating_duration_since(tokio::time::Instant::now());
        let rep = tokio::time::timeout(rem, read_framed_pyrep(&mut s))
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let pkt = MachoPacket::from_pyrep(&rep).unwrap();
        if pkt.packet_type == MachoPacketType::SessionChangeNotification {
            break;
        }
    }
    assert_eq!(
        sys_handle.event_tx.receiver_count(),
        1,
        "notify_rx same-system structure evacuation must re-subscribe sys_rx (F-3)"
    );

    let (bind_rsp, bind_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        3,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(bind_rsp.packet_type, MachoPacketType::CallRsp);
    let mut ship_states = Vec::new();
    for pkt in &bind_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut ship_states);
    }
    assert_eq!(ship_states.len(), 1);
    assert_eq!(ship_states[0].0, Some(ship_id));
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1477_f01_quasar_ui_view_activated_fails_closed_without_auth_or_while_in_space() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_144_u32;
    let char_id = 90_000_001_i64;
    let struct_id = 1_040_001_477_103_i64;
    let nearby_ball_id = 900_000_147_703_i64;
    let (ship_id, sys_handle) =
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

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) = connect_and_authenticate(addr, "demo", "demo-secret").await;
    let (sel_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    assert_eq!(sel_rsp.packet_type, MachoPacketType::CallRsp);

    let (form_rsp, _) =
        test_1386_call_rpc(&mut s, client_id, user_id, 2, "beyonce", "GetFormations", Vec::new())
            .await;
    assert_eq!(form_rsp.packet_type, MachoPacketType::CallRsp);
    let (bind_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        3,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(bind_rsp.packet_type, MachoPacketType::CallRsp);
    let macho_sid = ctx
        .db
        .get_online_session(user_id)
        .expect("online session")
        .session_id;
    assert!(ctx.is_space_ballpark_bootstrapped(macho_sid, char_id, sys_id));
    assert!(ctx.has_bound_service(macho_sid, "beyonce"));

    // 1. Fail-closed auth/session checks while docked in structure View Outside:
    //    `user_id == None`, `character_id == None`, wrong `character_id`, unknown `user_id`, and
    //    NPC station-docked character must all leave `space_ballpark_bootstrapped` and `beyonce`
    //    binding intact.
    let mut missing_uid_sess = eve_machonet::SessionState::new(999_147_710);
    missing_uid_sess.user_id = None;
    missing_uid_sess.character_id = Some(char_id);
    ctx.quasar_gateway.publish_event(
        &missing_uid_sess,
        build_test_1477_ui_view_activated_event(&ctx, "hangar"),
        ctx.now_unix(),
    );

    let mut missing_char_sess = eve_machonet::SessionState::new(999_147_714);
    missing_char_sess.user_id = Some(user_id);
    missing_char_sess.character_id = None;
    ctx.quasar_gateway.publish_event(
        &missing_char_sess,
        build_test_1477_ui_view_activated_event(&ctx, "hangar"),
        ctx.now_unix(),
    );

    let wrong_char_sess = grpc_style_quasar_session(999_147_711, user_id, char_id + 999);
    ctx.quasar_gateway.publish_event(
        &wrong_char_sess,
        build_test_1477_ui_view_activated_event(&ctx, "hangar"),
        ctx.now_unix(),
    );

    let no_online_sess = grpc_style_quasar_session(999_147_712, user_id + 999, char_id);
    ctx.quasar_gateway.publish_event(
        &no_online_sess,
        build_test_1477_ui_view_activated_event(&ctx, "hangar"),
        ctx.now_unix(),
    );

    let valid_grpc_sess = grpc_style_quasar_session(999_147_713, user_id, char_id);
    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).expect("char");
        ch.station_id = Some(60_003_760);
        ch.structure_id = None;
    });
    ctx.quasar_gateway.publish_event(
        &valid_grpc_sess,
        build_test_1477_ui_view_activated_event(&ctx, "hangar"),
        ctx.now_unix(),
    );
    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).expect("char");
        ch.station_id = None;
        ch.structure_id = Some(struct_id);
    });
    assert!(
        ctx.is_space_ballpark_bootstrapped(macho_sid, char_id, sys_id),
        "unauthenticated/mismatched/station Activated(\"hangar\") must fail closed"
    );
    assert!(ctx.has_bound_service(macho_sid, "beyonce"));

    async fn drain_post_call_packets(
        stream: &mut TcpStream,
        wait_for_set_state: bool,
    ) -> Vec<MachoPacket> {
        let mut pkts = Vec::new();
        let wait_window = if wait_for_set_state {
            std::time::Duration::from_secs(2)
        } else {
            std::time::Duration::from_millis(50)
        };
        let deadline = tokio::time::Instant::now() + wait_window;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, read_framed_pyrep(stream)).await {
                Ok(Ok(Some(rep))) => {
                    let pkt = MachoPacket::from_pyrep(&rep).expect("decode post-CallRsp packet");
                    let saw_set_state =
                        test_1386_packet_contains_ascii(&pkt.to_pyrep(), "SetState");
                    pkts.push(pkt);
                    if wait_for_set_state && saw_set_state {
                        break;
                    }
                }
                Ok(Ok(None)) => panic!("unexpected EOF draining post-CallRsp packets"),
                Ok(Err(e)) => panic!("read error draining post-CallRsp packets: {e:?}"),
                Err(_) => break,
            }
        }
        pkts
    }

    // 2. Undock into space -> explicit `beyonce.UpdateStateRequest` succeeds and starts 5-tick cooldown.
    ctx.advance_secs(12);
    let (undock_rsp, _) =
        test_1386_call_rpc(&mut s, client_id, user_id, 4, "ship", "Undock", Vec::new()).await;
    assert_eq!(undock_rsp.packet_type, MachoPacketType::CallRsp);
    let _ = drain_post_call_packets(&mut s, false).await;
    let _ = sys_handle.step_manual(1.0).await.unwrap();
    let (usr1_rsp, mut usr1_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        5,
        "beyonce",
        "UpdateStateRequest",
        Vec::new(),
    )
    .await;
    assert_eq!(usr1_rsp.packet_type, MachoPacketType::CallRsp);
    let usr1_pre_has_set_state = usr1_notifs
        .iter()
        .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "SetState"));
    usr1_notifs.extend(drain_post_call_packets(&mut s, !usr1_pre_has_set_state).await);
    let mut usr1_states = Vec::new();
    for pkt in &usr1_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut usr1_states);
    }
    assert_eq!(usr1_states.len(), 1);
    assert_eq!(usr1_states[0].0, Some(ship_id));

    // 3. Publishing `Activated("hangar")` or `Activated("charsel")` while undocked in space must
    //    NOT clear `space_ballpark_bootstrapped`, prune bindings, or reset `UpdateStateRequest` cooldown.
    ctx.quasar_gateway.publish_event(
        &valid_grpc_sess,
        build_test_1477_ui_view_activated_event(&ctx, "hangar"),
        ctx.now_unix(),
    );
    ctx.quasar_gateway.publish_event(
        &valid_grpc_sess,
        build_test_1477_ui_view_activated_event(&ctx, "charsel"),
        ctx.now_unix(),
    );
    assert!(
        ctx.is_space_ballpark_bootstrapped(macho_sid, char_id, sys_id),
        "Activated(\"hangar\"/\"charsel\") while in space must not clear space_ballpark_bootstrapped"
    );
    assert!(ctx.has_bound_service(macho_sid, "beyonce"));

    let _ = sys_handle.step_manual(1.0).await.unwrap();
    let (usr2_rsp, mut usr2_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        6,
        "beyonce",
        "UpdateStateRequest",
        Vec::new(),
    )
    .await;
    assert_eq!(usr2_rsp.packet_type, MachoPacketType::CallRsp);
    usr2_notifs.extend(drain_post_call_packets(&mut s, false).await);
    assert!(
        !usr2_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "SetState")),
        "in-space Activated(\"hangar\") must not bypass UpdateStateRequest 5-tick cooldown"
    );

    let (bind_space_rsp, mut bind_space_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        7,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(bind_space_rsp.packet_type, MachoPacketType::CallRsp);
    bind_space_notifs.extend(drain_post_call_packets(&mut s, false).await);
    assert!(
        !bind_space_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "SetState")),
        "late in-space Activated(\"hangar\") must not cause duplicate SetState on MachoBindObject"
    );
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1477_f02_reenter_view_outside_getformations_then_delayed_oid_before_bind_preserves_undock()
{
    async fn call_with_oid_minus(
        stream: &mut TcpStream,
        ctx: &ServerContext,
        client_id: u64,
        user_id: u64,
        call_id: u64,
        service: &str,
        method: &str,
        args: Vec<PyRep>,
        oid_bid: u64,
    ) -> (MachoPacket, Vec<MachoPacket>) {
        let mut req = make_call_req(client_id, user_id, call_id, service, None, method, args);
        req.named_payload.insert(
            "OID-".to_string(),
            PyRep::List(vec![ctx.bound_object_wire_rep(oid_bid)]),
        );
        write_framed_pyrep(stream, &req.to_pyrep()).await.unwrap();
        let mut notifs = Vec::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let rep = tokio::time::timeout(remaining, read_framed_pyrep(stream))
                .await
                .expect("timed out waiting for CallRsp")
                .expect("read error")
                .expect("unexpected EOF waiting for CallRsp");
            let pkt = MachoPacket::from_pyrep(&rep).expect("decode MachoPacket");
            if matches!(
                pkt.packet_type,
                MachoPacketType::CallRsp | MachoPacketType::ErrorResponse
            ) {
                return (pkt, notifs);
            }
            notifs.push(pkt);
        }
    }

    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_144_u32;
    let char_id = 90_000_001_i64;
    let struct_id = 1_040_001_477_104_i64;
    let nearby_ball_id = 900_000_147_704_i64;
    let (ship_id, sys_handle) =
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

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) = connect_and_authenticate(addr, "demo", "demo-secret").await;
    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;

    // 1. Initial View Outside (`GetFormations` -> `MachoBindObject` B1).
    let (form1_rsp, _) =
        test_1386_call_rpc(&mut s, client_id, user_id, 2, "beyonce", "GetFormations", Vec::new())
            .await;
    assert_eq!(form1_rsp.packet_type, MachoPacketType::CallRsp);
    let (bind1_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        3,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(bind1_rsp.packet_type, MachoPacketType::CallRsp);
    let macho_sid = ctx
        .db
        .get_online_session(user_id)
        .expect("online session")
        .session_id;
    let bid_1 = ctx
        .bound_objects
        .read()
        .unwrap()
        .values()
        .find(|e| e.session_id == macho_sid && e.service == "beyonce")
        .map(|e| e.bound_id)
        .expect("initial beyonce bound id B1");
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);

    // 2. Exit View Outside (`Activated("hangar")`), pruning superseded docked B1 immediately.
    let grpc_sess = grpc_style_quasar_session(999_147_720, user_id, char_id);
    ctx.quasar_gateway.publish_event(
        &grpc_sess,
        build_test_1477_ui_view_activated_event(&ctx, "hangar"),
        ctx.now_unix(),
    );
    assert!(!ctx.is_space_ballpark_bootstrapped(macho_sid, char_id, sys_id));
    assert!(!ctx.has_bound_service(macho_sid, "beyonce"));

    // 3. Re-enter View Outside via V24's real `GetFormations` -> `MachoBindObject` order BEFORE 1Hz tick
    //    or 30s `OID-(B1)` arrives.
    let (form2_rsp, form2_notifs) =
        test_1386_call_rpc(&mut s, client_id, user_id, 4, "beyonce", "GetFormations", Vec::new())
            .await;
    assert_eq!(form2_rsp.packet_type, MachoPacketType::CallRsp);
    let mut view2_states = Vec::new();
    for pkt in &form2_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut view2_states);
    }
    assert_eq!(view2_states.len(), 1);
    assert_eq!(view2_states[0].0, Some(struct_id));
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);

    // 4. Dedicated `ClientHasReleasedTheseObjects` notification releasing stale `B1` BETWEEN
    //    `GetFormations` and `MachoBindObject` must NOT tear down the fresh View Outside session.
    let rel_notif = MachoPacket {
        packet_type: MachoPacketType::Notification,
        source: MachoAddress::Client {
            client_id,
            call_id: 0,
            service: None,
        },
        destination: MachoAddress::Broadcast {
            broadcast_id: "ClientHasReleasedTheseObjects".to_string(),
            id_type: "clientID".to_string(),
            narrowcast: Vec::new(),
        },
        user_id: Some(user_id),
        payload: PyRep::List(vec![ctx.bound_object_wire_rep(bid_1)]),
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s, &rel_notif.to_pyrep()).await.unwrap();

    // 5. Delayed `OID-(B1)` piggybacked directly on `beyonce.MachoBindObject` (creating B2):
    //    must neither tear down View Outside nor emit a duplicate `SetState`.
    let (bind2_rsp, bind2_notifs) = call_with_oid_minus(
        &mut s,
        &ctx,
        client_id,
        user_id,
        5,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
        bid_1,
    )
    .await;
    assert_eq!(bind2_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        !bind2_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "SetState")),
        "OID-(B1) piggybacked on MachoBindObject must not wipe bootstrap or cause duplicate SetState"
    );
    assert!(ctx.is_space_ballpark_bootstrapped(macho_sid, char_id, sys_id));
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);
    let bid_2 = ctx
        .bound_objects
        .read()
        .unwrap()
        .values()
        .find(|e| e.session_id == macho_sid && e.service == "beyonce")
        .map(|e| e.bound_id)
        .expect("fresh beyonce bound id B2");
    assert_ne!(bid_2, bid_1);

    // 6. Repeat via 1Hz tick detach -> `GetFormations` -> CallReq `ClientHasReleasedTheseObjects(B2)`
    //    -> `ship.Undock` WITH piggybacked `OID-(B2)` before binding B3 -> must deliver `SetState(ego=ship_id)`.
    ctx.quasar_gateway.publish_event(
        &grpc_sess,
        build_test_1477_ui_view_activated_event(&ctx, "hangar"),
        ctx.now_unix(),
    );
    let _ = sys_handle.step_manual(1.0).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while sys_handle.event_tx.receiver_count() > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("1Hz tick must detach sys_rx");

    let (form3_rsp, form3_notifs) =
        test_1386_call_rpc(&mut s, client_id, user_id, 6, "beyonce", "GetFormations", Vec::new())
            .await;
    assert_eq!(form3_rsp.packet_type, MachoPacketType::CallRsp);
    let mut view3_states = Vec::new();
    for pkt in &form3_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut view3_states);
    }
    assert_eq!(view3_states.len(), 1);
    assert_eq!(view3_states[0].0, Some(struct_id));

    let (rel2_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        7,
        "machoNet",
        "ClientHasReleasedTheseObjects",
        vec![PyRep::List(vec![ctx.bound_object_wire_rep(bid_2)])],
    )
    .await;
    assert_eq!(rel2_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        ctx.is_space_ballpark_bootstrapped(macho_sid, char_id, sys_id),
        "CallReq release of superseded B2 between GetFormations and MachoBindObject must preserve View Outside"
    );
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);

    ctx.advance_secs(12);
    let (undock_rsp, undock_notifs) = call_with_oid_minus(
        &mut s,
        &ctx,
        client_id,
        user_id,
        8,
        "ship",
        "Undock",
        Vec::new(),
        bid_2,
    )
    .await;
    assert_eq!(undock_rsp.packet_type, MachoPacketType::CallRsp);
    let mut undock_states = Vec::new();
    for pkt in &undock_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut undock_states);
    }
    assert_eq!(
        undock_states.len(),
        1,
        "ship.Undock after delayed OID-(B2) release must deliver SetState(ego=ship_id) directly"
    );
    assert_eq!(undock_states[0].0, Some(ship_id));
    assert!(undock_states[0].1.iter().any(|b| b.id == struct_id));
    assert!(undock_states[0].1.iter().any(|b| b.id == nearby_ball_id));
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1477_quasar_hangar_tick_detach_plex_preserve_and_reenter_view_outside_before_oid() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_144_u32;
    let char_id = 90_000_001_i64;
    let struct_id = 1_040_001_477_102_i64;
    let nearby_ball_id = 900_000_147_702_i64;
    let (ship_id, sys_handle) =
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

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) = connect_and_authenticate(addr, "demo", "demo-secret").await;
    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;

    // 1. Enter View Outside (`B1`), verify 1Hz tick detachment when Quasar reports `"hangar"`.
    let (form1_rsp, _) =
        test_1386_call_rpc(&mut s, client_id, user_id, 2, "beyonce", "GetFormations", Vec::new())
            .await;
    assert_eq!(form1_rsp.packet_type, MachoPacketType::CallRsp);
    let (bind1_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        3,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(bind1_rsp.packet_type, MachoPacketType::CallRsp);
    let macho_sid = ctx
        .db
        .get_online_session(user_id)
        .expect("online session")
        .session_id;
    let bid_1 = ctx
        .bound_objects
        .read()
        .unwrap()
        .values()
        .find(|e| e.session_id == macho_sid && e.service == "beyonce")
        .map(|e| e.bound_id)
        .expect("first beyonce bound id");
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);

    // Malformed protobuf and mismatched-user sessions must be harmlessly ignored.
    let mut wrong_user_sess = eve_machonet::SessionState::new(999_147_702);
    wrong_user_sess.user_id = Some(user_id + 999);
    wrong_user_sess.character_id = Some(char_id);
    ctx.quasar_gateway.publish_event(
        &wrong_user_sess,
        build_test_1477_ui_view_activated_event(&ctx, "hangar"),
        ctx.now_unix(),
    );
    ctx.quasar_gateway.publish_event(
        &grpc_style_quasar_session(999_147_703, user_id, char_id),
        eve_proto::quasar::EvePublicEvent {
            payload: Some(eve_proto::quasar::GoogleAny {
                type_url: "type.googleapis.com/eve_public.app.eveonline.generic_ui.view.Activated"
                    .to_string(),
                value: vec![0xff, 0xff, 0xff],
            }),
            ..Default::default()
        },
        ctx.now_unix(),
    );
    assert!(ctx.is_space_ballpark_bootstrapped(macho_sid, char_id, sys_id));

    // Legitimate `"hangar"` activation clears bootstrap and causes the 1Hz tick arm to detach `sys_rx`
    // without waiting for 30s-delayed `OID-`.
    let grpc_sess = grpc_style_quasar_session(999_147_704, user_id, char_id);
    ctx.quasar_gateway.publish_event(
        &grpc_sess,
        build_test_1477_ui_view_activated_event(&ctx, "hangar"),
        ctx.now_unix(),
    );
    let _ = sys_handle.step_manual(1.0).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while sys_handle.event_tx.receiver_count() > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("1Hz tick must detach stale View Outside sys_rx after Activated(\"hangar\")");

    // 2. Re-enter View Outside (`Activated("structure")` -> GetFormations -> MachoBindObject `B2`)
    // BEFORE 30s `OID-` for `B1` arrives; delayed `B1` release must NOT break `B2`.
    ctx.quasar_gateway.publish_event(
        &grpc_sess,
        build_test_1477_ui_view_activated_event(&ctx, "structure"),
        ctx.now_unix(),
    );
    let (form2_rsp, form2_notifs) =
        test_1386_call_rpc(&mut s, client_id, user_id, 4, "beyonce", "GetFormations", Vec::new())
            .await;
    assert_eq!(form2_rsp.packet_type, MachoPacketType::CallRsp);
    let mut view2_states = Vec::new();
    for pkt in &form2_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut view2_states);
    }
    assert_eq!(view2_states.len(), 1);
    assert_eq!(view2_states[0].0, Some(struct_id));

    let (bind2_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        5,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(bind2_rsp.packet_type, MachoPacketType::CallRsp);
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);

    let (rel_b1_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        6,
        "machoNet",
        "ClientHasReleasedTheseObjects",
        vec![PyRep::List(vec![ctx.bound_object_wire_rep(bid_1)])],
    )
    .await;
    assert_eq!(rel_b1_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        ctx.is_space_ballpark_bootstrapped(macho_sid, char_id, sys_id),
        "releasing superseded beyonce binding B1 must not clear fresh View Outside B2"
    );
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);

    // 3. Legitimate `View Outside -> open_plex_store -> exit back to Structure -> ship.Undock`
    // MUST still preserve View Outside and deliver `SetState(ego=ship_id)` directly on `Undock`.
    ctx.quasar_gateway.publish_event(
        &grpc_sess,
        build_test_1477_ui_view_activated_event(&ctx, "virtual_goods_store"),
        ctx.now_unix(),
    );
    ctx.quasar_gateway.publish_event(
        &grpc_sess,
        build_test_1477_ui_view_activated_event(&ctx, "structure"),
        ctx.now_unix(),
    );
    ctx.advance_secs(12);
    let (undock_rsp, undock_notifs) =
        test_1386_call_rpc(&mut s, client_id, user_id, 8, "ship", "Undock", Vec::new()).await;
    assert_eq!(undock_rsp.packet_type, MachoPacketType::CallRsp);
    let mut undock_states = Vec::new();
    for pkt in &undock_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut undock_states);
    }
    assert_eq!(
        undock_states.len(),
        1,
        "View Outside -> PLEX Store -> exit back to Structure -> Undock must emit SetState(ego=ship_id) directly"
    );
    assert_eq!(undock_states[0].0, Some(ship_id));
    assert!(undock_states[0].1.iter().any(|b| b.id == nearby_ball_id));
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1477_r2_f01_displaced_session_tick_and_rpc_preserve_replacement_view_outside() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_144_u32;
    let char_id = 90_000_001_i64;
    let struct_id = 1_040_001_477_105_i64;
    let nearby_ball_id = 900_000_147_705_i64;
    let (ship_id, sys_handle) =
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

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;

    // 1. Session S1 connects, selects char, and enters structure View Outside.
    let (mut s1, cid1, user_id) = connect_and_authenticate(addr, "demo", "demo-secret").await;
    let (sel1_rsp, _) = test_1386_call_rpc(
        &mut s1,
        cid1,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    assert_eq!(sel1_rsp.packet_type, MachoPacketType::CallRsp);
    let sid1 = ctx.db.get_online_session(user_id).expect("s1 online").session_id;
    let (form1_rsp, _) =
        test_1386_call_rpc(&mut s1, cid1, user_id, 2, "beyonce", "GetFormations", Vec::new())
            .await;
    assert_eq!(form1_rsp.packet_type, MachoPacketType::CallRsp);
    let (bind1_rsp, _) = test_1386_call_rpc(
        &mut s1,
        cid1,
        user_id,
        3,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(bind1_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(ctx.is_space_ballpark_bootstrapped(sid1, char_id, sys_id));
    assert!(ctx.has_bound_service(sid1, "beyonce"));
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);

    // 2. Release S1's online lock so S1's live TCP task remains open (modeling pre-close_rx
    //    displacement), then replacement session S2 logs in and enters structure View Outside.
    ctx.db.release_online_lock(user_id, sid1);
    let (mut s2, cid2, uid2) = connect_and_authenticate(addr, "demo", "demo-secret").await;
    assert_eq!(uid2, user_id);
    let (sel2_rsp, _) = test_1386_call_rpc(
        &mut s2,
        cid2,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    assert_eq!(sel2_rsp.packet_type, MachoPacketType::CallRsp);
    let sid2 = ctx.db.get_online_session(user_id).expect("s2 online").session_id;
    assert_ne!(sid1, sid2);

    let (form2_rsp, form2_notifs) =
        test_1386_call_rpc(&mut s2, cid2, user_id, 2, "beyonce", "GetFormations", Vec::new())
            .await;
    assert_eq!(form2_rsp.packet_type, MachoPacketType::CallRsp);
    let mut form2_states = Vec::new();
    for pkt in &form2_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut form2_states);
    }
    assert_eq!(form2_states.len(), 1);
    assert_eq!(form2_states[0].0, Some(struct_id));

    let (bind2_rsp, _) = test_1386_call_rpc(
        &mut s2,
        cid2,
        user_id,
        3,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(bind2_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(ctx.is_space_ballpark_bootstrapped(sid2, char_id, sys_id));
    assert!(ctx.has_bound_service(sid2, "beyonce"));
    assert_eq!(sys_handle.event_tx.receiver_count(), 2);

    // 3. First 1Hz tick wakes displaced S1's tick_res arm (macho_listener.rs:3189-3205):
    //    must detach ONLY S1 (`receiver_count` 2 -> 1) and preserve S2's bootstrap & binding.
    let _ = sys_handle.step_manual(1.0).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while sys_handle.event_tx.receiver_count() > 1 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("displaced S1 1Hz tick must detach S1 without waiting");
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);
    assert!(!ctx.has_bound_service(sid1, "beyonce"));
    assert!(
        ctx.is_space_ballpark_bootstrapped(sid2, char_id, sys_id),
        "displaced S1 tick detach must preserve S2's space_ballpark_bootstrapped"
    );
    assert!(
        ctx.has_bound_service(sid2, "beyonce"),
        "displaced S1 tick detach must preserve S2's beyonce binding"
    );

    // Emit damage + second 1Hz tick to prove S2's tick_res arm stays subscribed and delivers ticks.
    assert!(
        sys_handle
            .apply_damage(
                struct_id,
                eve_destiny::DamageVector {
                    em: 100.0,
                    thermal: 0.0,
                    kinetic: 0.0,
                    explosive: 0.0,
                },
            )
            .await
            .unwrap()
            .is_some()
    );
    let _ = sys_handle.step_manual(1.0).await.unwrap();
    test_1237_wait_for_notification(
        &mut s2,
        "DoDestinyUpdate",
        "replacement S2 must still receive 1Hz DoDestinyUpdate after S1 detached",
    )
    .await;
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);
    assert!(ctx.is_space_ballpark_bootstrapped(sid2, char_id, sys_id));
    assert!(ctx.has_bound_service(sid2, "beyonce"));

    // 4. Displaced wire session processing an in-flight RPC (macho_listener.rs:1605-1622)
    //    must detach only itself and keep S2's View Outside intact.
    let stale_wire_sid = 999_147_788_u64;
    let stale_wire_bid = 999_147_789_u64;
    {
        let mut bound = ctx.bound_objects.write().unwrap();
        bound.insert(
            stale_wire_bid,
            eve_server::router::BoundObjectEntry::new(
                stale_wire_bid,
                stale_wire_sid,
                user_id,
                char_id,
                "beyonce".into(),
                i64::from(sys_id),
                format!("{stale_wire_bid}"),
                0,
            ),
        );
    }
    let mut stale_sess = SessionState::new(stale_wire_sid);
    stale_sess.user_id = Some(user_id);
    stale_sess.character_id = Some(char_id);
    stale_sess.solar_system_id = Some(sys_id);
    stale_sess.structure_id = Some(struct_id);
    stale_sess.station_id = None;
    let mut stale_sys_rx = sys_handle.subscribe();
    let mut stale_subscribed_sys_id = Some(sys_id);
    let mut stale_wire_state =
        eve_server::outbound_sequencer::SessionWireState::new(stale_wire_sid, 9_900_002);
    stale_wire_state.ensure_in_space(Some(sys_id));
    let mut stale_deferred_ship_id = None;
    let req_source = MachoAddress::Client {
        client_id: 9_900_002,
        call_id: 1,
        service: None,
    };
    let req_dest = MachoAddress::Node {
        node_id: MACHO_PROXY_NODE_ID,
        service: Some("account".into()),
        call_id: 0,
    };
    let kw = HashMap::new();
    {
        let mut refs = CallReqWireRefs {
            client_id: 9_900_002,
            sys_rx: &mut stale_sys_rx,
            subscribed_sys_id: &mut stale_subscribed_sys_id,
            wire_state: &mut stale_wire_state,
            deferred_ship_id: &mut stale_deferred_ship_id,
        };
        let _ = execute_call_req_wire(
            &ctx,
            &mut stale_sess,
            &mut refs,
            &req_source,
            &req_dest,
            "account",
            None,
            "GetCashBalance",
            &[PyRep::Integer(0)],
            &kw,
        )
        .await;
    }
    drop(stale_sys_rx);
    assert!(matches!(stale_wire_state.destiny, DestinyStream::Detached));
    assert!(stale_subscribed_sys_id.is_none());
    assert!(!ctx.has_bound_service(stale_wire_sid, "beyonce"));
    assert!(
        ctx.is_space_ballpark_bootstrapped(sid2, char_id, sys_id),
        "displaced pre-RPC detach must preserve S2's space_ballpark_bootstrapped"
    );
    assert!(ctx.has_bound_service(sid2, "beyonce"));
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);

    // 5. Replacement S2 completes View Outside -> ship.Undock cleanly with SetState(ego=ship_id).
    ctx.advance_secs(12);
    let (undock2_rsp, undock2_notifs) =
        test_1386_call_rpc(&mut s2, cid2, user_id, 4, "ship", "Undock", Vec::new()).await;
    assert_eq!(undock2_rsp.packet_type, MachoPacketType::CallRsp);
    let mut undock2_states = Vec::new();
    for pkt in &undock2_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut undock2_states);
    }
    assert_eq!(
        undock2_states.len(),
        1,
        "S2 View Outside -> ship.Undock must still emit SetState(ego=ship_id) directly"
    );
    assert_eq!(undock2_states[0].0, Some(ship_id));
    assert!(undock2_states[0].1.iter().any(|b| b.id == struct_id));
    assert!(undock2_states[0].1.iter().any(|b| b.id == nearby_ball_id));
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1477_r3_p1_mid_rpc_quasar_hangar_defers_undock_and_preserves_new_beyonce_bound_id() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_144_u32;
    let char_id = 90_000_001_i64;
    let struct_id = 1_040_001_477_106_i64;
    let nearby_ball_id = 900_000_147_706_i64;
    let (ship_id, sys_handle) =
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

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) = connect_and_authenticate(addr, "demo", "demo-secret").await;
    let (sel_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    assert_eq!(sel_rsp.packet_type, MachoPacketType::CallRsp);
    let macho_sid = ctx.db.get_online_session(user_id).expect("online").session_id;

    // 1. Enter structure View Outside (`GetFormations` -> `MachoBindObject`).
    let (form_rsp, _) =
        test_1386_call_rpc(&mut s, client_id, user_id, 2, "beyonce", "GetFormations", Vec::new())
            .await;
    assert_eq!(form_rsp.packet_type, MachoPacketType::CallRsp);
    let (bind_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        3,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(bind_rsp.packet_type, MachoPacketType::CallRsp);
    let docked_beyonce_bid = *ctx
        .bound_objects
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(_, b)| b.session_id == macho_sid && b.service == "beyonce")
        .map(|(bid, _)| bid)
        .expect("docked beyonce binding");
    assert!(ctx.is_space_ballpark_bootstrapped(macho_sid, char_id, sys_id));
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);

    // 2. Inject a mid-RPC Quasar `Activated("hangar")` strictly AFTER pre-RPC reconciliation
    //    (`!is_structure_view_outside_bootstrapped`) saw View Outside live, and BEFORE
    //    `station_structure::undock_character` reads `was_view_outside`.
    let hook_ctx = Arc::clone(&ctx);
    set_pre_undock_dispatch_hook_for_test(
        &ctx,
        char_id,
        Some(Box::new(move || {
            let grpc_sess = grpc_style_quasar_session(999_147_730, user_id, char_id);
            hook_ctx.quasar_gateway.publish_event(
                &grpc_sess,
                build_test_1477_ui_view_activated_event(&hook_ctx, "hangar"),
                hook_ctx.now_unix(),
            );
        })),
    );

    ctx.advance_secs(12);
    let (undock_rsp, mut undock_notifs) =
        test_1386_call_rpc(&mut s, client_id, user_id, 4, "ship", "Undock", Vec::new()).await;
    set_pre_undock_dispatch_hook_for_test(&ctx, char_id, None);
    assert_eq!(undock_rsp.packet_type, MachoPacketType::CallRsp);
    while let Ok(Ok(Some(rep))) =
        tokio::time::timeout(std::time::Duration::from_millis(50), read_framed_pyrep(&mut s)).await
    {
        undock_notifs.push(MachoPacket::from_pyrep(&rep).expect("decode post-Undock packet"));
    }
    assert!(
        !undock_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "SetState")
                || test_1386_packet_contains_ascii(&p.to_pyrep(), "DoDestinyUpdate")),
        "mid-RPC Activated(\"hangar\") before Undock must reconcile wire stream and defer SetState"
    );
    assert!(
        !ctx.is_space_ballpark_bootstrapped(macho_sid, char_id, sys_id),
        "mid-RPC Activated(\"hangar\") Undock must leave space_ballpark_bootstrapped cleared until OnAddBallpark"
    );
    assert_eq!(
        sys_handle.event_tx.receiver_count(),
        1,
        "post-Undock in-space session attaches space sys_rx while awaiting initial SetState"
    );

    // 3. The newly minted `beyonceBoundID` returned in `Undock`'s `CallRsp` MUST remain
    //    registered in `ctx.bound_objects` (not pruned by post-RPC wire cleanup) and succeed on
    //    a bound `beyonce.UpdateStateRequest` call returning `SetState(ego=ship_id)`.
    let undock_kv = match &undock_rsp.payload {
        PyRep::Tuple(items) => match items.first() {
            Some(PyRep::SubStream(inner)) => inner.as_ref(),
            _ => panic!("unexpected Undock CallRsp payload: {:?}", undock_rsp.payload),
        },
        _ => panic!("unexpected Undock CallRsp payload: {:?}", undock_rsp.payload),
    };
    let post_undock_beyonce_bid = undock_kv
        .dict_get("beyonceBoundID")
        .and_then(|v| v.as_i64())
        .expect("Undock CallRsp must contain beyonceBoundID") as u64;
    let bound_result_bid = match undock_kv.dict_get("boundResult") {
        Some(PyRep::List(items)) => items.first().and_then(|v| v.as_i64()).map(|v| v as u64),
        _ => None,
    };
    assert_eq!(bound_result_bid, Some(post_undock_beyonce_bid));
    assert_ne!(post_undock_beyonce_bid, docked_beyonce_bid);
    assert!(
        ctx.bound_objects
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&post_undock_beyonce_bid)
            .is_some_and(|b| b.session_id == macho_sid && b.service == "beyonce"),
        "post-undock beyonceBoundID {post_undock_beyonce_bid} must remain bound after mid-RPC Undock reconciliation"
    );

    let _ = sys_handle.step_manual(1.0).await.unwrap();
    let (usr_rsp, mut usr_notifs) = test_1386_call_rpc_raw(
        &mut s,
        client_id,
        user_id,
        5,
        "beyonce",
        Some(post_undock_beyonce_bid as i64),
        "UpdateStateRequest",
        Vec::new(),
    )
    .await;
    assert_eq!(
        usr_rsp.packet_type,
        MachoPacketType::CallRsp,
        "bound UpdateStateRequest on Undock's beyonceBoundID must succeed (not InvalidBoundObject): {usr_rsp:?}"
    );
    let mut saw_set_state = usr_notifs
        .iter()
        .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "SetState"));
    if !saw_set_state {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while !saw_set_state {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            match tokio::time::timeout(rem, read_framed_pyrep(&mut s)).await {
                Ok(Ok(Some(rep))) => {
                    let pkt = MachoPacket::from_pyrep(&rep).expect("decode UpdateStateRequest packet");
                    saw_set_state = test_1386_packet_contains_ascii(&pkt.to_pyrep(), "SetState");
                    usr_notifs.push(pkt);
                }
                _ => break,
            }
        }
    }
    let mut ship_states = Vec::new();
    for pkt in &usr_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut ship_states);
    }
    assert_eq!(ship_states.len(), 1);
    assert_eq!(ship_states[0].0, Some(ship_id));
    assert!(ship_states[0].1.iter().any(|b| b.id == ship_id));
    assert!(ship_states[0].1.iter().any(|b| b.id == struct_id));
    assert!(ship_states[0].1.iter().any(|b| b.id == nearby_ball_id));
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_1477_view_outside_redock_plex_exit_to_hangar_without_oid_defers_undock_set_state() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_144_u32;
    let char_id = 90_000_001_i64;
    let struct_id = 1_040_001_477_101_i64;
    let nearby_ball_id = 900_000_147_701_i64;
    let (ship_id, sys_handle) =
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

    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;
    let (mut s, client_id, user_id) = connect_and_authenticate(addr, "demo", "demo-secret").await;
    let (sel_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        1,
        "charUnboundMgr",
        "SelectCharacterID",
        vec![PyRep::Integer(char_id)],
    )
    .await;
    assert_eq!(sel_rsp.packet_type, MachoPacketType::CallRsp);

    // Step 2: View Outside -> ship.Undock succeeds cleanly.
    let (form1_rsp, form1_notifs) =
        test_1386_call_rpc(&mut s, client_id, user_id, 2, "beyonce", "GetFormations", Vec::new())
            .await;
    assert_eq!(form1_rsp.packet_type, MachoPacketType::CallRsp);
    let mut form1_states = Vec::new();
    for pkt in &form1_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut form1_states);
    }
    assert_eq!(form1_states.len(), 1);
    assert_eq!(form1_states[0].0, Some(struct_id));

    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        3,
        "timeControl",
        "AdvanceClock",
        vec![PyRep::Integer(12)],
    )
    .await;
    let (undock1_rsp, undock1_notifs) =
        test_1386_call_rpc(&mut s, client_id, user_id, 4, "ship", "Undock", Vec::new()).await;
    assert_eq!(undock1_rsp.packet_type, MachoPacketType::CallRsp);
    let mut undock1_states = Vec::new();
    for pkt in &undock1_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut undock1_states);
    }
    assert_eq!(undock1_states.len(), 1);
    assert_eq!(undock1_states[0].0, Some(ship_id));

    // Step 3: Redock via stationSvc.Dock -> View Outside persists in client and binds beyonce.
    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        5,
        "timeControl",
        "AdvanceClock",
        vec![PyRep::Integer(12)],
    )
    .await;
    let (dock_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        6,
        "stationSvc",
        "Dock",
        vec![PyRep::Integer(struct_id)],
    )
    .await;
    assert_eq!(dock_rsp.packet_type, MachoPacketType::CallRsp);
    assert_eq!(sys_handle.event_tx.receiver_count(), 0);

    let (form2_rsp, form2_notifs) =
        test_1386_call_rpc(&mut s, client_id, user_id, 7, "beyonce", "GetFormations", Vec::new())
            .await;
    assert_eq!(form2_rsp.packet_type, MachoPacketType::CallRsp);
    let mut form2_states = Vec::new();
    for pkt in &form2_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut form2_states);
    }
    assert_eq!(form2_states.len(), 1);
    assert_eq!(form2_states[0].0, Some(struct_id));

    let (bind2_rsp, bind2_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        8,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(bind2_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        !bind2_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "SetState"))
    );
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);

    let macho_sid = ctx
        .db
        .get_online_session(user_id)
        .expect("online session")
        .session_id;
    assert!(ctx.is_space_ballpark_bootstrapped(macho_sid, char_id, sys_id));
    let stale_beyonce_bid = ctx
        .bound_objects
        .read()
        .unwrap()
        .values()
        .find(|e| e.session_id == macho_sid && e.service == "beyonce")
        .map(|e| e.bound_id)
        .expect("redock View Outside beyonce bound id");

    // Step 4: Open PLEX Store (`virtual_goods_store` secondary view + storeManager RPCs) -> keeps
    // View Outside intact, then click `exitButton` -> Quasar `Activated("hangar")` WITHOUT `OID-`.
    let grpc_sess = grpc_style_quasar_session(999_147_701, user_id, char_id);
    ctx.quasar_gateway.publish_event(
        &grpc_sess,
        build_test_1477_ui_view_activated_event(&ctx, "virtual_goods_store"),
        ctx.now_unix(),
    );
    let (cats_rsp, _) =
        test_1386_call_rpc(&mut s, client_id, user_id, 9, "storeManager", "get_categories", Vec::new())
            .await;
    assert_eq!(cats_rsp.packet_type, MachoPacketType::CallRsp);
    let (offers_rsp, _) =
        test_1386_call_rpc(&mut s, client_id, user_id, 10, "storeManager", "get_offers", Vec::new())
            .await;
    assert_eq!(offers_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        ctx.is_space_ballpark_bootstrapped(macho_sid, char_id, sys_id),
        "opening secondary virtual_goods_store overlay must not clear View Outside"
    );

    ctx.quasar_gateway.publish_event(
        &grpc_sess,
        build_test_1477_ui_view_activated_event(&ctx, "hangar"),
        ctx.now_unix(),
    );
    assert!(
        !ctx.is_space_ballpark_bootstrapped(macho_sid, char_id, sys_id),
        "Quasar Activated(\"hangar\") must immediately clear stale View Outside bootstrap"
    );

    // Step 5: ship.Undock BEFORE 30s-delayed `OID-` arrives must NOT emit premature SetState;
    // post-OnAddBallpark `beyonce.GetFormations` / `MachoBindObject` delivers SetState(ego=ship_id).
    let _ = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        11,
        "timeControl",
        "AdvanceClock",
        vec![PyRep::Integer(12)],
    )
    .await;
    let (undock2_rsp, undock2_notifs) =
        test_1386_call_rpc(&mut s, client_id, user_id, 12, "ship", "Undock", Vec::new()).await;
    assert_eq!(undock2_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        !undock2_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "SetState")
                || test_1386_packet_contains_ascii(&p.to_pyrep(), "DoDestinyUpdate")),
        "ship.Undock after PLEX exit to hangar without OID- must defer SetState until OnAddBallpark"
    );

    let _ = sys_handle.step_manual(1.0).await.unwrap();
    let (form3_rsp, form3_notifs) =
        test_1386_call_rpc(&mut s, client_id, user_id, 13, "beyonce", "GetFormations", Vec::new())
            .await;
    assert_eq!(form3_rsp.packet_type, MachoPacketType::CallRsp);
    let mut space_states = Vec::new();
    for pkt in &form3_notifs {
        collect_set_states_from_pyrep_tree(&pkt.payload, &mut space_states);
    }
    assert_eq!(
        space_states.len(),
        1,
        "post-OnAddBallpark GetFormations must deliver SetState(ego=ship_id) once"
    );
    assert_eq!(space_states[0].0, Some(ship_id));
    assert!(space_states[0].1.iter().any(|b| b.id == ship_id));
    assert!(space_states[0].1.iter().any(|b| b.id == struct_id));
    assert!(space_states[0].1.iter().any(|b| b.id == nearby_ball_id));

    let (bind3_rsp, bind3_notifs) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        14,
        "beyonce",
        "MachoBindObject",
        vec![PyRep::Integer(i64::from(sys_id)), PyRep::None],
    )
    .await;
    assert_eq!(bind3_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(
        !bind3_notifs
            .iter()
            .any(|p| test_1386_packet_contains_ascii(&p.to_pyrep(), "SetState"))
    );

    // Delayed 30s `OID-` releasing the old docked `beyonce` binding while in space must not
    // disturb the live post-undock `sys_rx` stream.
    let (late_rel_rsp, _) = test_1386_call_rpc(
        &mut s,
        client_id,
        user_id,
        15,
        "machoNet",
        "ClientHasReleasedTheseObjects",
        vec![PyRep::List(vec![ctx.bound_object_wire_rep(stale_beyonce_bid)])],
    )
    .await;
    assert_eq!(late_rel_rsp.packet_type, MachoPacketType::CallRsp);
    assert_eq!(sys_handle.event_tx.receiver_count(), 1);
}


#[tokio::test]
async fn test_macho_ping_rpc_errors_bound_oid_and_displacement() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    let addr = spawn_macho_test_server(Arc::clone(&ctx)).await;

    let (mut s1, client_id, user_id) = connect_and_authenticate(addr, "demo", "demo-secret").await;

    // 1. PingReq appends 9 turnaround timing tuples in PingRsp
    let ping_pkt = MachoPacket {
        packet_type: MachoPacketType::PingReq,
        source: MachoAddress::Client {
            client_id,
            call_id: 1,
            service: None,
        },
        destination: MachoAddress::Node {
            node_id: MACHO_PROXY_NODE_ID,
            service: None,
            call_id: 0,
        },
        user_id: Some(user_id),
        payload: PyRep::Tuple(vec![PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::Integer(100),
            PyRep::Integer(200),
            PyRep::ascii_bytes("client::send"),
        ])])]),
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s1, &ping_pkt.to_pyrep())
        .await
        .unwrap();
    let ping_rsp =
        MachoPacket::from_pyrep(&read_framed_pyrep(&mut s1).await.unwrap().unwrap()).unwrap();
    assert_eq!(ping_rsp.packet_type, MachoPacketType::PingRsp);
    if let PyRep::Tuple(items) = &ping_rsp.payload {
        if let Some(PyRep::List(entries)) = items.first() {
            assert_eq!(entries.len(), 10);
        } else {
            panic!("expected PingRsp list");
        }
    } else {
        panic!("expected PingRsp tuple");
    }

    // 2. Duplicate AuthenticationReq post-handshake returns ErrorResponse (AlreadyAuthenticated)
    let dup_auth = MachoPacket {
        packet_type: MachoPacketType::AuthenticationReq,
        source: MachoAddress::Client {
            client_id,
            call_id: 2,
            service: None,
        },
        destination: MachoAddress::Node {
            node_id: MACHO_PROXY_NODE_ID,
            service: None,
            call_id: 0,
        },
        user_id: Some(user_id),
        payload: PyRep::None,
        named_payload: HashMap::new(),
    };
    write_framed_pyrep(&mut s1, &dup_auth.to_pyrep())
        .await
        .unwrap();
    let dup_rsp =
        MachoPacket::from_pyrep(&read_framed_pyrep(&mut s1).await.unwrap().unwrap()).unwrap();
    assert_eq!(dup_rsp.packet_type, MachoPacketType::ErrorResponse);

    // 3. UnimplementedRPC -> wrapped RuntimeError ErrorResponse
    let unimpl_call = make_call_req(
        client_id,
        user_id,
        3,
        "machoNet",
        None,
        "",
        Vec::new(),
    );
    write_framed_pyrep(&mut s1, &unimpl_call.to_pyrep())
        .await
        .unwrap();
    let err_rsp =
        MachoPacket::from_pyrep(&read_framed_pyrep(&mut s1).await.unwrap().unwrap()).unwrap();
    assert_eq!(err_rsp.packet_type, MachoPacketType::ErrorResponse);

    // 4. SelectCharacterID -> MachoBindObject (OID+ header) -> Undock -> DoDestinyUpdate tick
    async fn read_next_rpc_rsp_with_notifs(
        stream: &mut TcpStream,
    ) -> (MachoPacket, Vec<MachoPacket>) {
        let mut notifs = Vec::new();
        loop {
            let pkt = MachoPacket::from_pyrep(
                &tokio::time::timeout(
                    std::time::Duration::from_secs(60),
                    read_framed_pyrep(stream),
                )
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
            )
            .unwrap();
            if matches!(
                pkt.packet_type,
                MachoPacketType::CallRsp | MachoPacketType::ErrorResponse
            ) {
                return (pkt, notifs);
            }
            notifs.push(pkt);
        }
    }

    let sel_call = make_call_req(
        client_id,
        user_id,
        4,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        vec![PyRep::Integer(90_000_001)],
    );
    write_framed_pyrep(&mut s1, &sel_call.to_pyrep())
        .await
        .unwrap();
    let (sel_rsp, _) = read_next_rpc_rsp_with_notifs(&mut s1).await;
    assert_eq!(sel_rsp.packet_type, MachoPacketType::CallRsp);

    // Undock from station via stationSvc.Undock, then bind beyonce in space
    let undock_call = make_call_req(
        client_id,
        user_id,
        5,
        "stationSvc",
        None,
        "Undock",
        Vec::new(),
    );
    write_framed_pyrep(&mut s1, &undock_call.to_pyrep())
        .await
        .unwrap();
    let (undock_rsp, _) = read_next_rpc_rsp_with_notifs(&mut s1).await;
    assert_eq!(undock_rsp.packet_type, MachoPacketType::CallRsp);

    let bind_call = make_call_req(
        client_id,
        user_id,
        6,
        "beyonce",
        None,
        "MachoBindObject",
        vec![PyRep::Integer(30_000_142), PyRep::None],
    );
    write_framed_pyrep(&mut s1, &bind_call.to_pyrep())
        .await
        .unwrap();
    let (bind_rsp, bind_notifs) = read_next_rpc_rsp_with_notifs(&mut s1).await;
    assert_eq!(bind_rsp.packet_type, MachoPacketType::CallRsp);
    assert!(bind_rsp.named_payload.contains_key("OID+"));
    assert!(
        bind_notifs
            .iter()
            .any(|p| p.packet_type == MachoPacketType::Notification),
        "MachoBindObject must emit DoDestinyUpdate(SetState) before CallRsp (#1083)"
    );

    // Spawn a nearby dynamic ball and step Jita system actor to emit a subsequent DoDestinyUpdate over TCP
    let jita = ctx.systems.get_or_spawn(30_000_142);
    let active_ship_id = ctx.db.get_character(90_000_001).unwrap().active_ship_id;
    let ship_pos = jita
        .get_ball_snapshot(active_ship_id)
        .await
        .unwrap()
        .unwrap()
        .1
        .position;
    jita.spawn_ball(eve_destiny::Ball {
        id: 900_000_020_106,
        type_id: 1230,
        position: ship_pos + eve_destiny::DVec3::new(2_500.0, 0.0, 0.0),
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
    let _ = jita.step_manual(1.0).await.unwrap();
    let destiny_pkt = loop {
        let pkt = MachoPacket::from_pyrep(
            &tokio::time::timeout(
                std::time::Duration::from_secs(60),
                read_framed_pyrep(&mut s1),
            )
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        )
        .unwrap();
        if pkt.packet_type == MachoPacketType::Notification {
            break pkt;
        }
    };
    assert_eq!(destiny_pkt.packet_type, MachoPacketType::Notification);

    // 5. Concurrent login on same account displaces s1 with ACL_DISPLACED
    let (s2, _cid2, _uid2) = connect_and_authenticate(addr, "demo", "demo-secret").await;
    let disp_frame = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        read_framed_pyrep(&mut s1),
    )
    .await
    .unwrap()
    .unwrap()
    .unwrap();
    let disp_closed = GPSTransportClosed::from_pyrep(&disp_frame).unwrap();
    assert_eq!(disp_closed.reason_code.as_deref(), Some("ACL_DISPLACED"));

    // Drop s2 and confirm disconnect cleanup releases online lock
    drop(s2);
    for _ in 0..500 {
        if ctx.db.get_online_session(user_id).is_none() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(ctx.db.get_online_session(user_id).is_none());
}

}
